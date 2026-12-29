//! 引擎探测与路径拼装。
//!
//! 打包后看 `resource_dir/engines`，开发期看仓库根 `engines/`（从
//! `CARGO_MANIFEST_DIR` 往上三层）。路径一律绝对路径拼，不靠模块解析。

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use tauri::Manager;

use crate::model::{Task, Trainer};

#[derive(Serialize, Clone, Debug)]
pub struct EngineStatus {
    pub id: String,
    pub label: String,
    pub found: bool,
    pub version: Option<String>,
    /// 真正要调的可执行文件 / 入口脚本
    pub path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Engines {
    pub root: PathBuf,
    pub ffmpeg: PathBuf,
    /// 读视频元数据（分辨率 / 帧率 / 时长 / 像素格式），抽帧前决定采样率
    pub ffprobe: PathBuf,
    /// 直接调 bin\colmap.exe，不走 COLMAP.bat：bat 经 cmd 传参时中文路径会按
    /// ANSI 编码，容易变成乱码；exe 同目录的 DLL 由 Windows 自己找，一样能跑。
    pub colmap_exe: PathBuf,
    pub colmap_dir: PathBuf,
    pub python: PathBuf,
    /// 2DGS（surfel，出网格用这台）
    pub gauss_app: PathBuf,
    /// OOOBrush headless CLI（不出网格时用；替代原版 3DGS / FastGS）
    pub brush_app: PathBuf,
    pub tiler: PathBuf,
}

/// 引擎目录候选，按优先级：
/// 1. 环境变量 `MESHSPLAT_ENGINES`（客户把引擎放到别的盘时用）
/// 2. `resource_dir/engines`（Tauri GUI 资源，正式安装）
/// 3. exe 同目录 `resources/engines/`（安装后的命令行模式）
/// 4. exe 同目录 `engines/`（便携包：把 exe 和 engines 摆一起就能跑）
/// 5. 仓库根 `engines/`（开发期，从 `CARGO_MANIFEST_DIR` 往上三层）
pub fn engines_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    let resource = app.path().resource_dir().ok();
    engines_dir_from(resource.as_deref())
}

/// 同上，但资源目录由调用方给（命令行体检没有 AppHandle 时传 `None`）
pub fn engines_dir_from(resource: Option<&Path>) -> Option<PathBuf> {
    if let Some(env) = std::env::var_os("MESHSPLAT_ENGINES") {
        let p = PathBuf::from(env);
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Some(resource) = resource {
        let p = resource.join("engines");
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let installed = dir.join("resources/engines");
            if installed.is_dir() {
                return Some(installed);
            }
            let p = dir.join("engines");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engines");
    if dev.is_dir() {
        return Some(dev);
    }
    None
}

impl Engines {
    pub fn detect(app: &tauri::AppHandle) -> Result<Self, String> {
        let root = engines_dir(app).ok_or_else(|| "没找到 engines 目录".to_string())?;
        Ok(Self::from_root(root))
    }

    pub(crate) fn from_root(root: PathBuf) -> Self {
        let colmap_dir = root.join("colmap");
        // 安装包是普通独立 Python；开发目录仍是 uv venv。
        let standalone_python = root.join("gauss/env/python.exe");
        let python = if standalone_python.is_file() {
            standalone_python
        } else {
            root.join("gauss/env/Scripts/python.exe")
        };
        Self {
            ffmpeg: root.join("ffmpeg/bin/ffmpeg.exe"),
            ffprobe: root.join("ffmpeg/bin/ffprobe.exe"),
            colmap_exe: colmap_dir.join("bin/colmap.exe"),
            colmap_dir,
            python,
            gauss_app: root.join("gauss/2d-gaussian-splatting"),
            brush_app: root.join("brush/brush-cli.exe"),
            tiler: root.join("tiler/tiler.exe"),
            root,
        }
    }

    /// 某个训练器的入口：2DGS 是源码目录，OOOBrush 是 CLI 可执行文件
    pub fn trainer_app(&self, t: Trainer) -> &Path {
        match t {
            Trainer::S2d => &self.gauss_app,
            Trainer::Brush => &self.brush_app,
        }
    }

    /// 这个训练器装没装（2DGS 要 python + train.py；OOOBrush 要 brush-cli.exe）
    pub fn trainer_ready(&self, t: Trainer) -> bool {
        match t {
            Trainer::S2d => self.python.is_file() && self.gauss_app.join("train.py").is_file(),
            Trainer::Brush => self.brush_app.is_file(),
        }
    }

    /// 实际要跑哪个训练器：
    /// - 用户手选了就照手选（缺引擎会在 require_trainer 里报，不偷偷换）；
    /// - 没手选：**要出网格 → 2DGS**（OOOBrush 输出的是 3DGS 椭球，没有可靠法向，
    ///   TSDF 融合出来是一坨壳），**不出网格 → OOOBrush**，没装就退 2DGS（能出泼溅）。
    pub fn pick_trainer(&self, task: &Task) -> Trainer {
        if let Some(t) = task.overrides.trainer {
            return t;
        }
        if task.options.mesh {
            return Trainer::S2d;
        }
        if self.trainer_ready(Trainer::Brush) {
            Trainer::Brush
        } else {
            Trainer::S2d
        }
    }

    /// 体检：ffmpeg / COLMAP / 便携 Python / 切片器。训练器单独用 require_trainer 查
    pub fn require(&self) -> Result<(), String> {
        let mut missing: Vec<&str> = Vec::new();
        if !self.ffmpeg.is_file() {
            missing.push("ffmpeg");
        }
        if !self.ffprobe.is_file() {
            missing.push("ffprobe");
        }
        if !self.colmap_exe.is_file() {
            missing.push("COLMAP");
        }
        if !self.python.is_file() {
            missing.push("高斯运行时（便携 Python）");
        }
        if !self.tiler.is_file() {
            missing.push("切片器");
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("缺少引擎：{}", missing.join("、")))
        }
    }

    /// 训练前查这一台在不在
    pub fn require_trainer(&self, t: Trainer) -> Result<(), String> {
        if self.trainer_ready(t) {
            return Ok(());
        }
        match t {
            Trainer::S2d => {
                if !self.python.is_file() {
                    return Err(format!(
                        "缺少引擎：高斯运行时（便携 Python），{} 也跑不起来",
                        t.label()
                    ));
                }
                Err(format!(
                    "缺少引擎：{} 源码（{} 里没有 train.py）",
                    t.label(),
                    self.gauss_app.display()
                ))
            }
            Trainer::Brush => Err(format!(
                "缺少引擎：{}（找不到 {}）",
                t.label(),
                self.brush_app.display()
            )),
        }
    }
}

fn first_line(output: &[u8]) -> Option<String> {
    // 少数 Windows 命令行工具会输出 UTF-16LE；先按 BOM/零字节特征识别，避免解成乱码。
    let decoded = if output.starts_with(&[0xff, 0xfe]) {
        let units: Vec<u16> = output[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if output.len() >= 4 && output.iter().take(64).filter(|&&b| b == 0).count() > output.len().min(64) / 4 {
        let units: Vec<u16> = output
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    let text = decoded.trim_matches('\u{feff}');
    text.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .map(|l| l.to_string())
}

fn version_of(mut cmd: Command) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.output().ok()?;
    first_line(&out.stdout).or_else(|| first_line(&out.stderr))
}

fn probe_once(app: &tauri::AppHandle) -> Vec<EngineStatus> {
    let engines = Engines::detect(app);
    let mut list: Vec<EngineStatus> = Vec::new();

    let (ffmpeg, _ffprobe, colmap, python, tiler) = match &engines {
        Ok(e) => (
            e.ffmpeg.clone(),
            e.ffprobe.clone(),
            e.colmap_exe.clone(),
            e.python.clone(),
            e.tiler.clone(),
        ),
        Err(_) => {
            return ["ffmpeg", "colmap", "gauss", "brush", "tiler"]
                .iter()
                .map(|id| EngineStatus {
                    id: (*id).to_string(),
                    label: match *id {
                        "ffmpeg" => "ffmpeg",
                        "colmap" => "COLMAP",
                        "gauss" => "2DGS",
                        "brush" => "OOOBrush",
                        _ => "切片器",
                    }
                    .to_string(),
                    found: false,
                    version: None,
                    path: None,
                })
                .collect()
        }
    };

    // ffmpeg
    let found = ffmpeg.is_file();
    list.push(EngineStatus {
        id: "ffmpeg".into(),
        label: "ffmpeg".into(),
        found,
        version: if found {
            let mut c = Command::new(&ffmpeg);
            c.arg("-version");
            version_of(c).map(|v| {
                v.replace("ffmpeg version ", "")
                    .split('-')
                    .next()
                    .unwrap_or("")
                    .to_string()
            })
        } else {
            None
        },
        path: found.then(|| ffmpeg.display().to_string()),
    });

    // COLMAP：直接调 bin\colmap.exe，不再经过 cmd /C。
    // 安装目录（如 Program Files）带空格时 cmd /C 会吞引号执行失败，返回 GBK 错误文本，
    // 被 UTF-8 解码后就是界面上看到的乱码；直接跑 exe 由 Windows 处理引号和 DLL 搜索。
    let found = colmap.is_file();
    list.push(EngineStatus {
        id: "colmap".into(),
        label: "COLMAP".into(),
        found,
        version: if found {
            let mut c = Command::new(&colmap);
            c.arg("--version");
            version_of(c)
                .map(|v| v.split(']').last().unwrap_or(&v).trim().to_string())
                .map(|v| {
                    // "COLMAP 4.2.1 (Commit ... with CUDA, ...)" → 只留版本号与 CUDA 标记
                    let v = v.trim_start_matches("COLMAP ").trim().to_string();
                    if let Some(idx) = v.find("(Commit") {
                        let head = v[..idx].trim().to_string();
                        let cuda = if v.contains("with CUDA") {
                            "CUDA"
                        } else {
                            "CPU"
                        };
                        format!("{head} · {cuda}")
                    } else {
                        v
                    }
                })
        } else {
            None
        },
        path: found.then(|| colmap.display().to_string()),
    });

    // 2DGS：便携 Python + 源码
    let app_ok = engines
        .as_ref()
        .map(|e| e.gauss_app.join("train.py").is_file())
        .unwrap_or(false);
    let found = python.is_file() && app_ok;
    list.push(EngineStatus {
        id: "gauss".into(),
        label: "2DGS".into(),
        found,
        version: if python.is_file() {
            let mut c = Command::new(&python);
            c.arg("--version");
            version_of(c).map(|v| {
                let cleaned = v.replace("Python ", "");
                if app_ok {
                    format!("py{cleaned}")
                } else {
                    format!("py{cleaned} · 源码缺失")
                }
            })
        } else {
            None
        },
        path: found.then(|| python.display().to_string()),
    });

    // OOOBrush：headless CLI，不出网格时的唯一训练器（替代 3DGS / FastGS）
    let brush = engines.as_ref().ok().map(|e| e.brush_app.clone());
    let brush_ok = brush.as_ref().map(|p| p.is_file()).unwrap_or(false);
    list.push(EngineStatus {
        id: "brush".into(),
        label: "OOOBrush".into(),
        found: brush_ok,
        version: if brush_ok {
            let mut c = Command::new(brush.as_ref().unwrap());
            c.arg("--version");
            version_of(c)
        } else {
            None
        },
        path: brush_ok.then(|| brush.as_ref().unwrap().display().to_string()),
    });

    // 切片器
    let found = tiler.is_file();
    list.push(EngineStatus {
        id: "tiler".into(),
        label: "切片器".into(),
        found,
        version: if found {
            let mut c = Command::new(&tiler);
            c.arg("version");
            // 版本行形如 "3.2.0-ae9df3875bbd..."，只留语义版本号
            version_of(c).map(|v| {
                let head = v.trim().split(['-', ' ', '+']).next().unwrap_or("").trim();
                if head.is_empty() {
                    v.trim().to_string()
                } else {
                    head.to_string()
                }
            })
        } else {
            None
        },
        path: found.then(|| tiler.display().to_string()),
    });

    list
}

/// 引擎体检。跑子进程拿版本，第一次会慢一两秒，之后走缓存。
pub fn probe(app: &tauri::AppHandle) -> Vec<EngineStatus> {
    static CACHE: OnceLock<Vec<EngineStatus>> = OnceLock::new();
    // 缓存 key 其实是"进程内一次"，重扫走 probe_engines(force)
    CACHE.get_or_init(|| probe_once(app)).clone()
}

pub fn probe_fresh(app: &tauri::AppHandle) -> Vec<EngineStatus> {
    probe_once(app)
}
