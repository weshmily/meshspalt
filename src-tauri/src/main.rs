#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engines;
mod glb;
mod material;
mod model;
mod panorama;
mod pipeline;
mod planner;
mod preview;
mod project;
mod runner;
mod settings;

use engines::{EngineStatus, Engines};
use material::Scan;
use model::{
    Mode, Quality, ReshootCondition, ReshootInfo, ReshootReconstruction, StageStatus, Task,
    TaskOptions, TaskStatus, TrainOverrides, Trainer,
};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize)]
struct AppInfo {
    name: String,
    version: String,
    os: String,
    arch: String,
    #[serde(rename = "inTauri")]
    in_tauri: bool,
    /// 工程根目录，界面上"打开工程目录"要用
    projects_root: String,
}

#[derive(Default)]
pub struct AppState {
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanInfo {
    stats: model::Stats,
    mode: String,
    sample: Vec<String>,
    /// 单段 2:1 MP4 才返回：给新建任务弹窗展示全景判定和「普通 / 全景」选择
    #[serde(skip_serializing_if = "Option::is_none")]
    panorama: Option<ScanPanorama>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ScanPanorama {
    file_name: String,
    eligible: bool,
    confirmed_erp: bool,
    requires_choice: bool,
    unsupported: bool,
    reason: String,
}

#[tauri::command]
fn app_info(app: AppHandle) -> AppInfo {
    let root = project::projects_root(&app)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    AppInfo {
        name: "MeshSplat".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        in_tauri: true,
        projects_root: root,
    }
}

#[tauri::command]
fn probe_engines(app: AppHandle, force: Option<bool>) -> Vec<EngineStatus> {
    if force.unwrap_or(false) {
        engines::probe_fresh(&app)
    } else {
        engines::probe(&app)
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a).ok(), fs::canonicalize(b).ok()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// 任务目录解析：优先当前工程根下的 `<id>`，其次「打开工程」登记过的外部工程。
/// 任务 id 仍等于工程目录名（project::load 会按磁盘目录名校正），所以外部工程
/// 不需要复制或搬动，原地读写即可。
fn resolve_task_dir(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    let root = project::projects_root(app)?;
    let direct = root.join(id);
    if project::project_file(&direct).is_file() {
        return Ok(direct);
    }
    let settings = settings::load(app);
    for path in settings.opened_projects {
        let dir = PathBuf::from(path);
        if dir.file_name().and_then(|s| s.to_str()) == Some(id)
            && project::project_file(&dir).is_file()
        {
            return Ok(dir);
        }
    }
    Ok(direct)
}

fn unregister_opened(app: &AppHandle, dir: &Path) {
    let mut settings = settings::load(app);
    let before = settings.opened_projects.len();
    settings
        .opened_projects
        .retain(|p| !same_path(Path::new(p), dir));
    if settings.opened_projects.len() != before {
        let _ = settings::save(app, &settings);
    }
}

#[tauri::command]
fn list_tasks(app: AppHandle) -> Result<Vec<Task>, String> {
    let root = project::projects_root(&app)?;
    let mut tasks = project::list(&root);
    let settings = settings::load(&app);
    let mut missing = Vec::new();
    for path in settings.opened_projects {
        let dir = PathBuf::from(&path);
        if !project::project_file(&dir).is_file() {
            missing.push(path);
            continue;
        }
        if root.join(
            dir.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default(),
        ).is_dir()
            && !same_path(&root.join(dir.file_name().unwrap_or_default()), &dir)
        {
            continue;
        }
        if let Some(task) = project::load(&dir) {
            if !tasks.iter().any(|t| t.id == task.id) {
                tasks.push(task);
            }
        }
    }
    if !missing.is_empty() {
        let mut s = settings::load(&app);
        s.opened_projects.retain(|p| !missing.contains(p));
        let _ = settings::save(&app, &s);
    }
    tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(tasks)
}

/// 打开磁盘上已有工程（完成的或跑到一半的都能打开）。
/// `path` 可以是工程目录本身、工程根（批量导入其中的任务），或直接的 project.json。
/// 外部工程原地打开，不复制目录；不修改已有产物，只把上次异常中断的运行态复位成可继续。
#[tauri::command]
fn open_project(app: AppHandle, path: String) -> Result<Vec<Task>, String> {
    let root = project::projects_root(&app)?;
    let root_canon = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let picked = PathBuf::from(path.trim());
    if !picked.exists() {
        return Err(format!("路径不存在：{}", picked.display()));
    }
    let dirs: Vec<PathBuf> = if picked.is_file() {
        if picked.file_name().and_then(|s| s.to_str()) == Some("project.json") {
            vec![picked
                .parent()
                .ok_or_else(|| "project.json 没有上级目录".to_string())?
                .to_path_buf()]
        } else {
            return Err("请选择工程目录（里面要有 project.json）".into());
        }
    } else if project::project_file(&picked).is_file() {
        vec![picked]
    } else {
        let mut found: Vec<PathBuf> = fs::read_dir(&picked)
            .map_err(|e| format!("读取目录失败：{e}"))?
            .flatten()
            .map(|e| e.path())
            .filter(|d| d.is_dir() && project::project_file(d).is_file())
            .collect();
        found.sort();
        found
    };
    if dirs.is_empty() {
        return Err("这个文件夹里没有 MeshSplat 工程（找不到 project.json）".into());
    }

    let mut config = settings::load(&app);
    let mut opened: Vec<Task> = Vec::new();
    for dir in dirs {
        let canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        let Some(mut task) = project::load(&dir) else {
            return Err(format!(
                "工程配置 project.json 解析失败：{}",
                project::project_file(&dir).display()
            ));
        };
        let id = task.id.clone();
        let inside_root = canon.parent() == Some(root_canon.as_path());
        // 同名目录冲突检查：当前工程根里的任务 + 已打开的外部任务
        if !inside_root {
            if project::project_file(&root.join(&id)).is_file()
                && !same_path(&root.join(&id), &dir)
            {
                return Err(format!(
                    "工程目录名「{id}」与当前工程根里的任务重名，请先把目录改个名字再打开"
                ));
            }
            for other in &config.opened_projects {
                let other_dir = PathBuf::from(other);
                if other_dir.file_name().and_then(|s| s.to_str()) == Some(id.as_str())
                    && !same_path(&other_dir, &dir)
                {
                    return Err(format!(
                        "已打开过另一个同名工程「{id}」，请先把目录改个名字再打开"
                    ));
                }
            }
        }
        let mut changed = false;
        if task.hidden {
            task.hidden = false;
            changed = true;
        }
        // 上次程序退出/崩溃时留下的运行态：复位成可继续，不重跑已完成阶段
        if task.status == TaskStatus::Running {
            task.status = TaskStatus::Paused;
            changed = true;
        }
        for st in &mut task.stages {
            if st.status == StageStatus::Running {
                st.status = StageStatus::Pending;
                st.progress = None;
                st.detail = Some("上次运行中断，可继续".into());
                st.started_at = None;
                changed = true;
            }
        }
        if changed {
            task.updated_at = model::now_ms();
            project::save(&task)?;
        }
        if !inside_root
            && !config
                .opened_projects
                .iter()
                .any(|p| same_path(Path::new(p), &dir))
        {
            config.opened_projects.push(dir.display().to_string());
        }
        opened.push(task);
    }
    settings::save(&app, &config)?;
    opened.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(opened)
}

/// 扫描阶段顺带做全景元数据探测：只在「单段 2:1 MP4、无图片/点云」时返回，
/// 避免普通视频每次都弹无关提示。
fn scan_panorama(app: &AppHandle, scan: &Scan) -> Option<ScanPanorama> {
    if !scan.images.is_empty() || !scan.clouds.is_empty() {
        return None;
    }
    if scan.videos.len() != 1 {
        return None;
    }
    let video = &scan.videos[0];
    let engines = Engines::detect(app).ok()?;
    let mut cmd = std::process::Command::new(&engines.ffprobe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW，避免扫描时闪控制台
    }
    let out = cmd
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(video)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let stream = value["streams"]
        .as_array()?
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("video"))?;
    let width = stream["width"].as_u64().unwrap_or(0) as u32;
    let height = stream["height"].as_u64().unwrap_or(0) as u32;
    if width < 64 || width != height.saturating_mul(2) {
        return None;
    }
    let d = panorama::detect_ffprobe_json(&value, video);
    Some(ScanPanorama {
        file_name: video
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        eligible: d.supported_erp,
        confirmed_erp: d.confirmed_erp,
        requires_choice: d.requires_choice,
        unsupported: d.unsupported,
        reason: d.reason,
    })
}

#[tauri::command]
fn scan_dir(app: AppHandle, path: String) -> Result<ScanInfo, String> {
    let scan: Scan = material::scan(&PathBuf::from(&path))?;
    let mode = if scan.clouds.is_empty() {
        "image"
    } else {
        "fused"
    };
    let mut sample: Vec<String> = scan
        .images
        .iter()
        .take(3)
        .chain(scan.videos.iter().take(2))
        .chain(scan.clouds.iter().take(2))
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    sample.truncate(5);
    let panorama = scan_panorama(&app, &scan);
    Ok(ScanInfo {
        stats: scan.stats,
        mode: mode.to_string(),
        sample,
        panorama,
    })
}

#[tauri::command]
fn create_task(
    app: AppHandle,
    name: String,
    source_dir: String,
    quality: Quality,
    options: Option<TaskOptions>,
    overrides: Option<TrainOverrides>,
    projection: Option<panorama::VideoProjection>,
) -> Result<Task, String> {
    let src = PathBuf::from(&source_dir);
    let scan = material::scan(&src)?;
    if scan.usable_frames() == 0 && scan.clouds.is_empty() {
        return Err("这个目录里没有照片、视频或点云".into());
    }
    let root = project::projects_root(&app)?;
    let id = project::make_id(&root, &name);
    let dir = root.join(&id);
    project::ensure_dirs(&dir)?;

    let mode = if scan.clouds.is_empty() {
        Mode::Image
    } else {
        Mode::Fused
    };
    let mut task = Task::new(
        id,
        name.trim().to_string(),
        src.display().to_string(),
        dir.display().to_string(),
        mode,
        quality,
        options.unwrap_or_default(),
    );
    task.stats = scan.stats.clone();
    task.overrides = overrides.unwrap_or_default();
    task.video_projection = projection.unwrap_or_default();
    if task.video_projection == panorama::VideoProjection::Equirectangular
        && (scan.videos.len() != 1 || !scan.images.is_empty() || !scan.clouds.is_empty())
    {
        return Err(
            "全景模式目前只支持单个全景视频文件（素材目录不能再混入图片、点云或多段视频）".into(),
        );
    }
    // 训练器是手选的就要当场把矛盾说出来：OOOBrush 没有法向场，出不了网格
    if let Some(t) = task.overrides.trainer {
        if task.options.mesh && !t.makes_mesh() {
            return Err(format!(
                "{} 出不了网格（它的高斯是各向异性椭球，没有可靠法向）。要么勾掉「出网格」，要么把训练器换成 2DGS。",
                t.label()
            ));
        }
    }
    project::save(&task)?;
    Ok(task)
}

/// 源工程里有没有可供增量补拍复用的 COLMAP 快照（原模型 / 数据库 / 预处理图）。
fn incremental_snapshot_ready(project_dir: &Path) -> bool {
    let colmap = project_dir.join("work").join("colmap");
    if !colmap.join("database.db").is_file() {
        return false;
    }
    let has_images = fs::read_dir(colmap.join("images"))
        .map(|it| it.flatten().any(|e| e.path().is_file()))
        .unwrap_or(false);
    if !has_images {
        return false;
    }
    let has_model = fs::read_dir(colmap.join("sparse"))
        .map(|it| {
            it.flatten().any(|e| {
                let d = e.path();
                d.is_dir() && d.join("cameras.bin").is_file() && d.join("images.bin").is_file()
            })
        })
        .unwrap_or(false);
    if !has_model {
        return false;
    }
    let frames = project_dir.join("work").join("frames");
    fs::read_dir(frames)
        .map(|it| {
            it.flatten()
                .filter(|e| e.path().is_file())
                .filter(|e| {
                    let ext = e
                        .path()
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "tif" | "tiff")
                })
                .count()
                >= 3
        })
        .unwrap_or(false)
}

/// 创建补拍派生任务：原任务和产物完全不动，新任务继承档位/训练器/产物选项，
/// 在抽帧阶段把旧帧与 COLMAP 快照复制（或硬链接）进来，再叠加新素材。
fn create_reshoot_project(
    root: &Path,
    source_dir: &Path,
    supplement_dir: &str,
    condition: ReshootCondition,
    camera_same: bool,
) -> Result<Task, String> {
    let source = project::load(source_dir).ok_or_else(|| "原任务不存在".to_string())?;
    if source.hidden {
        return Err("原任务已被删除（隐藏），先恢复再补拍".into());
    }
    if source.panorama.is_some()
        || source.video_projection == panorama::VideoProjection::Equirectangular
    {
        return Err("全景视频任务暂不支持补拍；请新建一个全景任务".into());
    }
    if source.status != model::TaskStatus::Done {
        return Err("原任务还没跑完，等完成后再补拍".into());
    }
    let supp_path = PathBuf::from(supplement_dir);
    if !supp_path.is_dir() {
        return Err(format!("补拍素材目录不存在：{}", supp_path.display()));
    }
    let scan = material::scan(&supp_path)?;
    if scan.usable_frames() == 0 {
        return Err("补拍目录里没有照片或视频".into());
    }

    // 原任务实际跑过的训练器优先；补拍继承它，避免原本用 OOOBrush 却因为
    // 原 options.mesh 残留而被改成 2DGS。
    let actual_trainer = source
        .metrics
        .trainer
        .as_deref()
        .and_then(Trainer::from_key)
        .or(source.overrides.trainer);
    let mut options = source.options;
    if let Some(t) = actual_trainer {
        if !t.makes_mesh() {
            options.mesh = false;
        }
    }
    let mut overrides = source.overrides.clone();
    if let Some(t) = actual_trainer {
        overrides.trainer = Some(t);
    }

    let mut reconstruction = if condition == ReshootCondition::Geometry {
        ReshootReconstruction::Full
    } else {
        ReshootReconstruction::Incremental
    };
    let splat_exists = source
        .outputs
        .splat
        .as_ref()
        .map(|p| Path::new(p).is_file())
        .unwrap_or(false);
    let mut warm_start = condition == ReshootCondition::Good
        && actual_trainer != Some(Trainer::S2d)
        && splat_exists;
    let source_project = source_dir;
    if !incremental_snapshot_ready(source_project) {
        // 老工程没有保留原相机数据库/模型时不能假装增量，直接退全量。
        reconstruction = ReshootReconstruction::Full;
        warm_start = false;
    }

    let name = format!("{}-补拍", source.name);
    let id = project::make_id(root, &name);
    let dir = root.join(&id);
    project::ensure_dirs(&dir)?;
    let mut task = Task::new(
        id,
        name,
        source.source_dir.clone(),
        dir.display().to_string(),
        Mode::Image,
        source.quality,
        options,
    );
    task.stats.images = source.stats.images.saturating_add(scan.stats.images);
    task.stats.videos = source.stats.videos.saturating_add(scan.stats.videos);
    task.stats.clouds = 0;
    task.stats.total_bytes = source.stats.total_bytes.saturating_add(scan.stats.total_bytes);
    task.overrides = overrides;
    task.reshoot = Some(ReshootInfo {
        source_task_id: source.id.clone(),
        source_name: source.name.clone(),
        source_project_dir: source.project_dir.clone(),
        supplement_dir: supp_path.display().to_string(),
        condition,
        reconstruction,
        warm_start,
        camera_same,
        frames_imported: false,
        fallback_full: false,
    });
    project::save(&task)?;
    Ok(task)
}

#[tauri::command]
fn create_reshoot_task(
    app: AppHandle,
    source_task_id: String,
    supplement_dir: String,
    condition: Option<String>,
    camera_same: Option<bool>,
) -> Result<Task, String> {
    let root = project::projects_root(&app)?;
    let condition = condition
        .as_deref()
        .map(ReshootCondition::parse)
        .transpose()?
        .unwrap_or_default();
    create_reshoot_project(
        &root,
        &resolve_task_dir(&app, source_task_id.trim())?,
        &supplement_dir,
        condition,
        camera_same.unwrap_or(false),
    )
}

/// 换工程根（新建任务时选的那个目录）
#[tauri::command]
fn set_projects_root(app: AppHandle, path: Option<String>) -> Result<String, String> {
    let mut s = settings::load(&app);
    s.projects_root = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    settings::save(&app, &s)?;
    let root = settings::projects_root(&app)?;
    Ok(root.display().to_string())
}

#[tauri::command]
fn get_settings(app: AppHandle) -> Result<serde_json::Value, String> {
    let current = settings::projects_root(&app)?;
    let default = settings::default_root(&app)?;
    Ok(serde_json::json!({
        "projectsRoot": current.display().to_string(),
        "defaultRoot": default.display().to_string(),
        "isDefault": current == default,
    }))
}

/// 改某任务的产物选项。之前跳过、现在勾上的阶段要放回待办，
/// 否则点"继续"会因为 skipped 算完成而永远不再跑。
#[tauri::command]
fn set_task_options(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    options: TaskOptions,
) -> Result<Task, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    if state
        .running
        .lock()
        .map(|m| m.contains_key(&id))
        .unwrap_or(false)
    {
        return Err("任务正在跑，先取消再改".into());
    }
    if options.mesh {
        let non_mesh = task
            .overrides
            .trainer
            .filter(|t| !t.makes_mesh())
            .or_else(|| {
                task.metrics
                    .trainer
                    .as_deref()
                    .and_then(Trainer::from_key)
                    .filter(|t| !t.makes_mesh())
            });
        if let Some(t) = non_mesh {
            return Err(format!("{} 只能出泼溅，不能勾选「出网格」", t.label()));
        }
    }
    let before = task.options;
    task.options = options;
    for (key, was, now) in [
        ("mesh", before.mesh, options.mesh),
        ("tiles", before.tiles, options.tiles),
    ] {
        if !was && now {
            if let Some(i) = task.stage_index(key) {
                if task.stages[i].status == model::StageStatus::Skipped {
                    task.stages[i].status = model::StageStatus::Pending;
                    task.stages[i].detail = None;
                    task.stages[i].finished_at = None;
                }
            }
        }
    }
    project::save(&task)?;
    let _ = app.emit("task://update", &task);
    Ok(task)
}

fn safe_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if "<>:\"/\\|?*".contains(ch) || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let t = out.trim().trim_matches('.').to_string();
    if t.is_empty() {
        "meshsplat".into()
    } else {
        t
    }
}

fn copy_dir(src: &Path, dst: &Path) -> Result<u64, String> {
    fs::create_dir_all(dst).map_err(|e| format!("建目录 {} 失败：{e}", dst.display()))?;
    let mut total = 0u64;
    for entry in fs::read_dir(src).map_err(|e| format!("读 {} 失败：{e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            total += copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| format!("复制 {} 失败：{e}", from.display()))?;
            total += fs::metadata(&to).map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(total)
}

/// 把前端百分号编码的请求头还原成 UTF-8 字符串（用于原始字节上传命令携带中文路径）
fn pct_decode(value: &str) -> Result<String, String> {
    let raw = value.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == b'%' {
            if i + 2 >= raw.len() {
                return Err("请求头编码不完整".into());
            }
            let hex = std::str::from_utf8(&raw[i + 1..i + 3]).map_err(|e| e.to_string())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|e| format!("请求头编码错误：{e}"))?);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|e| format!("请求头不是合法文本：{e}"))
}

/// 开始流式导出 SuperSplat 编辑后的高斯：创建/清空目标文件，之后逐块追加。
/// 不把整份高斯攒成一个超大 Uint8Array 再走 IPC，避免大模型把 WebView 撑爆卡死。
#[tauri::command]
fn begin_edited_splat_export(app: AppHandle, id: String, dest_path: String) -> Result<String, String> {
    let dir = resolve_task_dir(&app, &id)?;
    if project::load(&dir).is_none() {
        return Err("任务不存在".to_string());
    }
    let to = PathBuf::from(&dest_path);
    if let Some(parent) = to.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("建导出目录失败：{e}"))?;
        }
    }
    fs::File::create(&to).map_err(|e| format!("创建导出文件失败：{e}"))?;
    Ok(to.display().to_string())
}

/// 追加一块高斯 PLY 字节（原始字节走 IPC body，目标文件路径走请求头）。
/// 返回当前已写入的总字节数。
#[tauri::command]
fn append_edited_splat_chunk(request: tauri::ipc::Request<'_>) -> Result<u64, String> {
    let value = request
        .headers()
        .get("x-meshsplat-path")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "缺少请求头：x-meshsplat-path".to_string())?;
    let dest_path = pct_decode(value)?;
    let bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(data) => data.as_slice(),
        _ => return Err("编辑后的高斯数据不是原始字节".into()),
    };
    if bytes.is_empty() {
        return Err("收到空的导出数据块".into());
    }
    let to = PathBuf::from(&dest_path);
    let existing = fs::metadata(&to).map(|m| m.len()).unwrap_or(0);
    if existing == 0 && (bytes.len() < 4 || !bytes.starts_with(b"ply")) {
        return Err("编辑后的高斯文件不是有效的 PLY".into());
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&to)
        .map_err(|e| format!("打开导出文件失败：{e}"))?;
    file.write_all(bytes)
        .map_err(|e| format!("写导出文件失败：{e}"))?;
    Ok(existing + bytes.len() as u64)
}

/// 导出中途失败时删掉写了一半的文件，避免留下坏文件。
#[tauri::command]
fn cancel_edited_splat_export(dest_path: String) -> Result<(), String> {
    let to = PathBuf::from(&dest_path);
    if to.exists() {
        fs::remove_file(&to).map_err(|e| format!("清理半成品失败：{e}"))?;
    }
    Ok(())
}

/// 导出单个文件到用户选定的完整路径（高斯 ply 兜底拷贝 / 网格 ply / 网格 glb）。
#[tauri::command]
fn export_file(
    app: AppHandle,
    id: String,
    kind: String,
    dest_path: String,
) -> Result<String, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    if matches!(kind.as_str(), "mesh_ply" | "mesh_glb") && !task.options.mesh {
        return Err("当前任务没勾选出网格，不能导出网格相关产物".into());
    }
    let need = |p: &Option<String>, what: &str| -> Result<PathBuf, String> {
        p.as_ref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .ok_or_else(|| format!("还没生成{what}，先跑一遍流水线"))
    };
    let src = match kind.as_str() {
        "splat" => need(&task.outputs.splat, "高斯 ply")?,
        "mesh_ply" | "mesh_glb" => need(&task.outputs.mesh, "网格 ply")?,
        other => return Err(format!("不认识的导出类型：{other}")),
    };
    let to = PathBuf::from(&dest_path);
    if let Some(parent) = to.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("建导出目录失败：{e}"))?;
        }
    }
    match kind.as_str() {
        "mesh_glb" => {
            let (vc, tc, size, _) = glb::ply_to_glb(&src, &to)?;
            println!("导出 glb：{vc} 顶点 / {tc} 三角 / {} MB", size / 1_048_576);
        }
        _ => {
            fs::copy(&src, &to).map_err(|e| format!("复制失败：{e}"))?;
        }
    }
    Ok(to.display().to_string())
}

/// 单独导出某个产物到用户指定目录。
/// kind：splat（高斯 ply）/ mesh_ply / mesh_glb / tiles（只高斯）/ tiles_merged（高斯+网格）
#[tauri::command]
fn export_artifact(
    app: AppHandle,
    id: String,
    kind: String,
    dest_dir: String,
) -> Result<String, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    if matches!(kind.as_str(), "mesh_ply" | "mesh_glb" | "tiles_merged") && !task.options.mesh {
        return Err("当前任务没勾选出网格，不能导出网格相关产物".into());
    }
    let dest = PathBuf::from(&dest_dir);
    fs::create_dir_all(&dest).map_err(|e| format!("建导出目录失败：{e}"))?;
    let base = safe_name(&task.name);

    let need = |p: &Option<String>, what: &str| -> Result<PathBuf, String> {
        p.as_ref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .ok_or_else(|| format!("还没生成{what}，先跑一遍流水线"))
    };

    match kind.as_str() {
        "splat" => {
            let src = need(&task.outputs.splat, "高斯 ply")?;
            let to = dest.join(format!("{base}-splat.ply"));
            fs::copy(&src, &to).map_err(|e| format!("复制失败：{e}"))?;
            Ok(to.display().to_string())
        }
        "mesh_ply" => {
            let src = need(&task.outputs.mesh, "网格 ply")?;
            let to = dest.join(format!("{base}-mesh.ply"));
            fs::copy(&src, &to).map_err(|e| format!("复制失败：{e}"))?;
            Ok(to.display().to_string())
        }
        "mesh_glb" => {
            let src = need(&task.outputs.mesh, "网格 ply")?;
            let to = dest.join(format!("{base}-mesh.glb"));
            // 单独拿出去的 glb 用纯 COLMAP→Y-up 坐标，不带切片器的偏移，方便直接进 Blender
            let (vc, tc, size, _) = glb::ply_to_glb(&src, &to)?;
            println!("导出 glb：{vc} 顶点 / {tc} 三角 / {} MB", size / 1_048_576);
            Ok(to.display().to_string())
        }
        "tiles" => {
            let src = need(&task.outputs.tiles, "高斯 tileset")?;
            let from = src
                .parent()
                .ok_or_else(|| "tileset 路径不对".to_string())?
                .to_path_buf();
            let to = dest.join(format!("{base}-tiles"));
            copy_dir(&from, &to)?;
            Ok(to.join("tileset.json").display().to_string())
        }
        "tiles_merged" => {
            let merged =
                task.outputs.merged_tiles.clone().ok_or_else(|| {
                    "还没生成合并 tileset（切片阶段要勾上「出网格」）".to_string()
                })?;
            if !Path::new(&merged).is_file() {
                return Err("合并 tileset 文件不见了，重跑切片".into());
            }
            // 合并 tileset 里是 ../splat 和 ./mesh.glb，必须把整个 tiles 目录端走
            let from = PathBuf::from(&merged)
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.to_path_buf())
                .ok_or_else(|| "合并 tileset 路径不对".to_string())?;
            let to = dest.join(format!("{base}-tiles-merged"));
            copy_dir(&from, &to)?;
            // 给的是可以直接丢进 Cesium 的那个入口，不是外面一层壳
            Ok(to.join("merged").join("tileset.json").display().to_string())
        }
        other => Err(format!("不认识的导出类型：{other}")),
    }
}

/// 删除任务。`delete_files` 决定要不要连工程目录一起删：
/// - false（默认）：只把任务从列表里藏起来（project.json 的 hidden=true），work / out 全留着，随时能恢复；
/// - true：连 `<projects>/<id>` 整个目录一起删掉（work / out / 日志 / 产物全部不可恢复）。
/// 两种情况都**不碰**素材目录（task.source_dir 是用户自己的原始素材）。
///
/// 正在跑的任务也能删：先立取消标志让当前引擎（python / colmap / ffmpeg）被 kill_tree 收尸，
/// 等流水线线程退出后再动文件 —— 不等就会出现"线程还在写 project.json，目录已经被删掉"的幽灵目录。
#[tauri::command]
fn delete_task(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    delete_files: Option<bool>,
) -> Result<(), String> {
    // 在跑就先停：取消标志立起来 → 引擎被 kill_tree → 流水线线程自己退出 → 才敢动目录
    stop_before_delete(&state.running, &id, std::time::Duration::from_secs(60))?;
    let dir = resolve_task_dir(&app, &id)?;

    if delete_files.unwrap_or(false) {
        let res = match project::load(&dir) {
            Some(task) => project::delete(&task),
            // project.json 读不出来（手工改坏 / 半截目录）也要能删，别卡住用户
            None => std::fs::remove_dir_all(&dir).map_err(|e| format!("删除工程目录失败：{e}")),
        };
        if res.is_ok() {
            unregister_opened(&app, &dir);
        }
        return res;
    }

    let mut task =
        project::load(&dir).ok_or_else(|| "找不到这个任务（project.json 读不出来）".to_string())?;
    task.hidden = true;
    task.updated_at = model::now_ms();
    project::save(&task)
}

/// 删除前先把在跑的任务停干净。返回 true 表示它原本在跑（已经替用户按了取消）。
///
/// 为什么要等：`runner::run` 每 120 ms 查一次取消标志，查到就 `kill_tree`（python / colmap / ffmpeg
/// 连同子进程一起收尸），流水线随即按"已取消"收尾、写一遍 project.json，线程最后一件事才是把自己
/// 从 `running` 表里摘掉。**摘掉之前删目录**就会出现前台已经没了任务、后台线程又把 project.json
/// 写回来的幽灵目录。所以这里盯的是"表里消失"，不是"标志置位"。
fn stop_before_delete(
    running: &Mutex<HashMap<String, Arc<AtomicBool>>>,
    id: &str,
    timeout: std::time::Duration,
) -> Result<bool, String> {
    let flag = running.lock().map_err(|e| e.to_string())?.get(id).cloned();
    let Some(flag) = flag else {
        return Ok(false);
    };
    flag.store(true, Ordering::SeqCst);

    let deadline = Instant::now() + timeout;
    loop {
        let still = running.lock().map(|m| m.contains_key(id)).unwrap_or(false);
        if !still {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Err("任务还在收尾，过几秒再删一次".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
}

/// 把藏起来的任务放回列表。文件和产物一直都在，只是 hidden 标记
#[tauri::command]
fn restore_task(app: AppHandle, id: String) -> Result<Task, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "找不到这个任务".to_string())?;
    task.hidden = false;
    task.updated_at = model::now_ms();
    project::save(&task)?;
    Ok(task)
}

fn spawn_pipeline(
    app: AppHandle,
    state: &State<'_, AppState>,
    id: String,
    mut task: Task,
) -> Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    state
        .running
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id.clone(), cancel.clone());

    let app_handle = app.clone();
    let task_id = id;
    std::thread::spawn(move || {
        let started = Engines::detect(&app_handle);
        match started {
            Err(e) => {
                task.status = model::TaskStatus::Failed;
                task.error = Some(e.clone());
                let _ = project::save(&task);
                let _ = app_handle.emit("task://update", &task);
            }
            Ok(eng) => {
                if let Err(e) = eng.require() {
                    task.status = model::TaskStatus::Failed;
                    task.error = Some(e.clone());
                    let _ = project::save(&task);
                    let _ = app_handle.emit("task://update", &task);
                } else {
                    let ctx = pipeline::Ctx::new(app_handle.clone(), eng, cancel.clone());
                    pipeline::run_pipeline(&ctx, &mut task);
                }
            }
        }
        if let Some(st) = app_handle.try_state::<AppState>() {
            if let Ok(mut map) = st.running.lock() {
                map.remove(&task_id);
            }
        }
    });
    Ok(())
}

/// 清空派生产物与阶段状态，让重新生成真正从抽帧开始重跑。
fn reset_for_regenerate(app: &AppHandle, task: &mut Task) -> Result<(), String> {
    pipeline::clear_for_regenerate(task)?;
    project::rewind(task, 0);
    task.outputs = model::Outputs::default();
    task.metrics = model::Metrics::default();
    task.error = None;
    task.status = model::TaskStatus::Draft;
    task.updated_at = model::now_ms();
    project::save(task)?;
    let _ = app.emit("task://update", &*task);
    Ok(())
}

#[tauri::command]
fn start_task(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;

    {
        let running = state.running.lock().map_err(|e| e.to_string())?;
        if running.contains_key(&id) {
            return Err("这个任务已经在跑了".into());
        }
    }

    // 全部阶段都做完了直接调用 start（没走重新生成弹窗）也按重新生成处理
    if task.next_stage().is_none() {
        reset_for_regenerate(&app, &mut task)?;
    }

    spawn_pipeline(app, &state, id, task)
}

/// 带参数重新生成：先按用户在弹窗里选的质量档位/训练器/出网格选项覆盖任务设置，
/// 再清空旧产物从头跑。
#[tauri::command]
fn regenerate_task(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    quality: Quality,
    options: TaskOptions,
    overrides: Option<TrainOverrides>,
) -> Result<(), String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    {
        let running = state.running.lock().map_err(|e| e.to_string())?;
        if running.contains_key(&id) {
            return Err("先取消当前运行".into());
        }
    }
    let overrides = overrides.unwrap_or_default();
    if options.mesh {
        if let Some(t) = overrides.trainer.filter(|t| !t.makes_mesh()) {
            return Err(format!(
                "{} 出不了网格（没有可靠法向）。要么取消勾选「出网格」，要么把训练器换成 2DGS。",
                t.label()
            ));
        }
    }
    task.quality = quality;
    task.options = options;
    task.overrides = overrides;
    reset_for_regenerate(&app, &mut task)?;
    spawn_pipeline(app, &state, id, task)
}

/// 导出前按需切片：后台线程跑 tiles 阶段，期间持续推 task://update 给进度条用。
#[tauri::command]
async fn slice_task(app: AppHandle, id: String) -> Result<Task, String> {
    let app_handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || slice_task_sync(app_handle, id))
        .await
        .map_err(|e| format!("切片线程异常：{e}"))?
}

fn slice_task_sync(app: AppHandle, id: String) -> Result<Task, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    let cancel = {
        let st = app
            .try_state::<AppState>()
            .ok_or_else(|| "应用状态异常".to_string())?;
        let mut running = st.running.lock().map_err(|e| e.to_string())?;
        if running.contains_key(&id) {
            return Err("这个任务正在运行，等它跑完再导出切片".into());
        }
        let flag = Arc::new(AtomicBool::new(false));
        running.insert(id.clone(), flag.clone());
        flag
    };

    let result = (|| -> Result<(), String> {
        let eng = Engines::detect(&app)?;
        if !eng.python.is_file() {
            return Err("缺少高斯运行时（便携 Python），不能切片".into());
        }
        if !eng.tiler.is_file() {
            return Err("缺少切片器，不能切片".into());
        }
        let ctx = pipeline::Ctx::new(app.clone(), eng, cancel);
        pipeline::run_slice(&ctx, &mut task)
    })();

    if let Some(st) = app.try_state::<AppState>() {
        if let Ok(mut map) = st.running.lock() {
            map.remove(&id);
        }
    }
    result?;
    Ok(task)
}

#[tauri::command]
fn cancel_task(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let map = state.running.lock().map_err(|e| e.to_string())?;
    if let Some(flag) = map.get(&id) {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    } else {
        Err("这个任务没在跑".into())
    }
}

/// 从某个阶段开始重跑（改档位、补拍之后用）
#[tauri::command]
fn retry_from(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    stage: String,
) -> Result<(), String> {
    let dir = resolve_task_dir(&app, &id)?;
    let mut task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    let idx = task
        .stage_index(&stage)
        .ok_or_else(|| format!("没有这个阶段：{stage}"))?;
    {
        let running = state.running.lock().map_err(|e| e.to_string())?;
        if running.contains_key(&id) {
            return Err("先取消当前运行".into());
        }
    }
    project::rewind(&mut task, idx);
    task.status = model::TaskStatus::Draft;
    task.error = None;
    project::save(&task)?;
    drop(task);
    start_task(app, state, id)
}

#[tauri::command]
fn read_log(
    app: AppHandle,
    id: String,
    stage: String,
    tail: Option<usize>,
) -> Result<Vec<String>, String> {
    let dir = resolve_task_dir(&app, &id)?;
    Ok(project::read_log(&dir, &stage, tail.unwrap_or(200)))
}

#[tauri::command]
fn read_report(app: AppHandle, id: String) -> Result<String, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    let path = task
        .outputs
        .report
        .ok_or_else(|| "还没有生成报告".to_string())?;
    std::fs::read_to_string(&path).map_err(|e| format!("读取报告失败：{e}"))
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    let target = if p.is_file() {
        p.parent().map(|d| d.to_path_buf()).unwrap_or(p.clone())
    } else {
        p
    };
    if !target.exists() {
        return Err(format!("路径不存在：{}", target.display()));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(target.display().to_string())
            .spawn()
            .map_err(|e| format!("打开资源管理器失败：{e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn scan_source(app: AppHandle, path: String) -> Result<ScanInfo, String> {
    scan_dir(app, path)
}

/// 取某个产物在视口里画的数据：`which` = splat（高斯）/ mesh（网格）。
/// 返回的是原始二进制（不是 JSON）：头 32 字节 + xyz f32 + rgb u8，
/// 前端一个 ArrayBuffer 直接塞进 BufferGeometry。
#[tauri::command]
fn preview_points(
    app: AppHandle,
    id: String,
    which: String,
    request_id: Option<String>,
) -> Result<tauri::ipc::Response, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    let src = match which.as_str() {
        "splat" => task.outputs.splat.clone(),
        "mesh" => task.outputs.mesh.clone(),
        other => return Err(format!("不认识的预览源：{other}")),
    }
    .filter(|p| Path::new(p).is_file())
    .ok_or_else(|| {
        if which == "mesh" {
            "还没生成网格（新建时没勾「出网格」就重跑一遍）".to_string()
        } else {
            "还没生成高斯模型".to_string()
        }
    })?;
    let request_id = request_id.unwrap_or_default();
    let emit = |progress: f64, label: &str| {
        let _ = app.emit(
            "preview://progress",
            serde_json::json!({
                "taskId": id,
                "which": which,
                "requestId": request_id,
                "progress": progress,
                "label": label,
            }),
        );
    };
    emit(0.01, "准备加载");
    let bytes = preview::build_preview_with_progress(Path::new(&src), &mut |p, label| {
        emit(p, label);
    })?;
    emit(1.0, "完成");
    Ok(tauri::ipc::Response::new(bytes))
}

/// 视口里删完点，把「删了哪些下标」带回来落盘。
/// 顶点按原始记录搬运，2DGS 的高斯属性一点不丢。
#[tauri::command]
fn save_point_edit(
    app: AppHandle,
    id: String,
    which: String,
    removed: Vec<u32>,
    name: Option<String>,
) -> Result<serde_json::Value, String> {
    let dir = resolve_task_dir(&app, &id)?;
    let task = project::load(&dir).ok_or_else(|| "任务不存在".to_string())?;
    let src = match which.as_str() {
        "splat" => task.outputs.splat.clone(),
        "mesh" => task.outputs.mesh.clone(),
        other => return Err(format!("不认识的预览源：{other}")),
    }
    .filter(|p| Path::new(p).is_file())
    .ok_or_else(|| "还没生成这个产物".to_string())?;
    if removed.is_empty() {
        return Err("还没有删任何点".into());
    }

    let stem = name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(safe_name)
        .unwrap_or_else(|| {
            let tag = if which == "mesh" { "mesh" } else { "splat" };
            format!("{}-{tag}-edited", safe_name(&task.name))
        });
    let dst = dir.join("out").join("edited").join(format!("{stem}.ply"));
    let (verts, faces, dropped) = preview::filter_ply(Path::new(&src), &dst, &removed)?;
    Ok(serde_json::json!({
        "path": dst.display().to_string(),
        "verts": verts,
        "faces": faces,
        "removed": dropped,
    }))
}

/// `mesh-splat.exe --ply2glb a.ply b.glb`
fn ply2glb_args() -> Option<(PathBuf, PathBuf)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let i = args.iter().position(|a| a == "--ply2glb")?;
    let src = args.get(i + 1).map(PathBuf::from)?;
    let dst = args.get(i + 2).map(PathBuf::from)?;
    Some((src, dst))
}

/// `mesh-splat.exe --mspts a.ply out.bin`：把视口预览二进制导出来，
/// 不开界面也能核对坐标轴、点数、颜色是不是对的
fn mspts_args() -> Option<(PathBuf, PathBuf)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let i = args.iter().position(|a| a == "--mspts")?;
    let src = args.get(i + 1).map(PathBuf::from)?;
    let dst = args.get(i + 2).map(PathBuf::from)?;
    Some((src, dst))
}

fn main() {
    // 体检口子：装完 / 拷完引擎先核一遍路径，不用开界面
    if std::env::args().skip(1).any(|a| a == "--probe-engines") {
        let Some(root) = engines::engines_dir_from(None) else {
            eprintln!("✗ 没找到 engines 目录（试过 MESHSPLAT_ENGINES / 安装目录 / 仓库根）");
            std::process::exit(1);
        };
        let e = Engines::from_root(root.clone());
        let items = [
            ("ffmpeg", e.ffmpeg.clone()),
            ("ffprobe", e.ffprobe.clone()),
            ("COLMAP", e.colmap_exe.clone()),
            ("Python", e.python.clone()),
            ("2DGS", e.gauss_app.join("train.py")),
            ("OOOBrush", e.brush_app.clone()),
            ("tiler", e.tiler.clone()),
        ];
        println!("engines  {}", root.display());
        let mut ok = 0;
        let total = items.len();
        for (name, path) in items {
            let hit = path.is_file();
            ok += hit as usize;
            println!(
                "{:<8}  {}  {}",
                name,
                if hit { "ok  " } else { "缺失" },
                path.display()
            );
        }
        println!("{ok} / {total} 就绪");
        std::process::exit(if ok == total { 0 } else { 1 });
    }

    // 顺手给个 ply → 视口二进制的口子，方便脱离界面核对数据
    if let Some((src, dst)) = mspts_args() {
        match preview::build_preview(&src) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&dst, &bytes) {
                    eprintln!("✗ 写 {} 失败：{e}", dst.display());
                    std::process::exit(1);
                }
                let count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
                println!(
                    "ok  {count} 点 / {:.1} MB\n     {}",
                    bytes.len() as f64 / 1_048_576.0,
                    dst.display()
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("✗ {e}");
                std::process::exit(1);
            }
        }
    }

    // 顺手给个 ply → glb 的纯命令行口子，批处理时不用起界面
    if let Some((src, dst)) = ply2glb_args() {
        match glb::ply_to_glb(&src, &dst) {
            Ok((v, t, size, aabb)) => {
                println!(
                    "ok  {v} 顶点 / {t} 三角 / {:.1} MB\n     {}\n     aabb {:?}",
                    size as f64 / 1_048_576.0,
                    dst.display(),
                    aabb
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("✗ {e}");
                std::process::exit(1);
            }
        }
    }

    let headless = HeadlessArgs::parse();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(move |app| {
            if let Some(args) = headless.clone() {
                let handle = app.handle().clone();
                // 命令行模式不需要界面，藏起来免得占屏
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
                std::thread::spawn(move || run_headless(handle, args));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            probe_engines,
            list_tasks,
            open_project,
            scan_dir,
            scan_source,
            create_task,
            create_reshoot_task,
            delete_task,
            restore_task,
            start_task,
            regenerate_task,
            slice_task,
            cancel_task,
            retry_from,
            read_log,
            read_report,
            open_path,
            get_settings,
            set_projects_root,
            set_task_options,
            export_artifact,
            begin_edited_splat_export,
            append_edited_splat_chunk,
            cancel_edited_splat_export,
            export_file,
            preview_points,
            save_point_edit
        ])
        .build(tauri::generate_context!())
        .expect("error while running MeshSplat")
        .run(|_, event| {
            // 关窗也要把还在跑的引擎子进程带走：否则 python 会带着几十 GB 内存留在后台，
            // 下次开 app 直接撞内存不足（真实踩过）
            if let tauri::RunEvent::Exit = event {
                runner::kill_all_live();
            }
        });
}

// ---------------------------------------------------------------------------
// 命令行模式：mesh-splat.exe --run <素材目录> [--quality fast|balanced|fine] [--name 名字]
// 跑完整个流水线就退出，给批处理 / 无人值守 / CI 用，也方便自测。
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct HeadlessArgs {
    source: Option<PathBuf>,
    /// 复用已有任务（只跑还没完成的阶段）
    task_id: Option<String>,
    quality: Quality,
    name: String,
    options: TaskOptions,
    trainer: Option<Trainer>,
    iterations: Option<u32>,
    long_side: Option<u32>,
    /// 补拍：源任务 id；配合 `--run <补拍素材目录>` 使用
    reshoot: Option<String>,
    condition: ReshootCondition,
    camera_same: bool,
    projection: panorama::VideoProjection,
    root_override: Option<PathBuf>,
}

impl HeadlessArgs {
    fn parse() -> Option<Self> {
        let mut args = std::env::args().skip(1);
        let mut source: Option<PathBuf> = None;
        let mut task_id: Option<String> = None;
        let mut quality = Quality::Fast;
        let mut name = "headless".to_string();
        let mut options = TaskOptions::default();
        let mut trainer = None;
        let mut iterations = None;
        let mut long_side = None;
        let mut reshoot: Option<String> = None;
        let mut condition = ReshootCondition::Good;
        let mut camera_same = false;
        let mut projection = panorama::VideoProjection::Auto;
        let mut root_override = None;
        while let Some(a) = args.next() {
            match a.as_str() {
                "--run" => source = args.next().map(PathBuf::from),
                "--task" => task_id = args.next(),
                "--projection" => {
                    projection =
                        panorama::VideoProjection::parse(&args.next().unwrap_or_default());
                }
                "--no-mesh" => options.mesh = false,
                "--no-tiles" => options.tiles = false,
                "--quality" => {
                    quality = match args.next().unwrap_or_default().as_str() {
                        "balanced" | "均衡" => Quality::Balanced,
                        "fine" | "精细" => Quality::Fine,
                        _ => Quality::Fast,
                    }
                }
                "--name" => name = args.next().unwrap_or(name),
                "--trainer" => {
                    trainer = Trainer::from_key(&args.next().unwrap_or_default());
                }
                "--iterations" => {
                    iterations = args.next().and_then(|v| v.parse().ok());
                }
                "--long-side" => {
                    long_side = args.next().and_then(|v| v.parse().ok());
                }
                "--reshoot" => reshoot = args.next(),
                "--condition" => {
                    condition = ReshootCondition::parse(&args.next().unwrap_or_default())
                        .unwrap_or_default();
                }
                "--camera-same" => camera_same = true,
                "--root" => root_override = args.next().map(PathBuf::from),
                _ => {}
            }
        }
        if source.is_none() && task_id.is_none() && reshoot.is_none() {
            return None;
        }
        Some(HeadlessArgs {
            source,
            task_id,
            quality,
            name,
            options,
            trainer,
            iterations,
            long_side,
            reshoot,
            condition,
            camera_same,
            projection,
            root_override,
        })
    }
}

fn run_headless(app: AppHandle, args: HeadlessArgs) {
    let fail = |msg: String| -> ! {
        eprintln!("✗ {msg}");
        std::process::exit(1);
    };

    let root = if let Some(r) = args.root_override.clone() {
        r
    } else {
        match project::projects_root(&app) {
            Ok(r) => r,
            Err(e) => fail(e),
        }
    };
    if let Err(e) = fs::create_dir_all(&root) {
        fail(format!("建工程根失败：{e}"));
    }

    let (dir, mut task) = if let Some(source_id) = &args.reshoot {
        let supp = args.source.clone().unwrap_or_default();
        let t = match create_reshoot_project(
            &root,
            &root.join(source_id.trim()),
            &supp.display().to_string(),
            args.condition,
            args.camera_same,
        ) {
            Ok(t) => t,
            Err(e) => fail(e),
        };
        let dir = PathBuf::from(&t.project_dir);
        println!("补拍任务 {}：{}", t.id, t.name);
        (dir, t)
    } else if let Some(id) = &args.task_id {
        let dir = root.join(id);
        match project::load(&dir) {
            Some(t) => {
                println!("复用任务 {}：{}", t.id, t.name);
                (dir, t)
            }
            None => fail(format!("找不到任务：{}", dir.display())),
        }
    } else {
        let source = args.source.clone().unwrap_or_default();
        let scan = match material::scan(&source) {
            Ok(s) => s,
            Err(e) => fail(e),
        };
        if scan.usable_frames() == 0 && scan.clouds.is_empty() {
            fail("目录里没有照片 / 视频 / 点云".into());
        }
        let mode = if scan.clouds.is_empty() {
            Mode::Image
        } else {
            Mode::Fused
        };
        let id = project::make_id(&root, &args.name);
        let dir = root.join(&id);
        if let Err(e) = project::ensure_dirs(&dir) {
            fail(e);
        }
        let mut task = Task::new(
            id.clone(),
            args.name.trim().to_string(),
            source.display().to_string(),
            dir.display().to_string(),
            mode,
            args.quality,
            args.options,
        );
        task.stats = scan.stats.clone();
        task.video_projection = args.projection;
        if let Err(e) = project::save(&task) {
            fail(e);
        }
        (dir, task)
    };
    if args.trainer.is_some() || args.iterations.is_some() || args.long_side.is_some() {
        if let Some(t) = args.trainer {
            task.overrides.trainer = Some(t);
        }
        if let Some(v) = args.iterations {
            task.overrides.iterations = Some(v);
        }
        if let Some(v) = args.long_side {
            task.overrides.long_side = Some(v);
        }
        if let Err(e) = project::save(&task) {
            fail(e);
        }
    }
    println!("工程目录：{}", dir.display());

    let eng = match Engines::detect(&app) {
        Ok(e) => e,
        Err(e) => fail(e),
    };
    if let Err(e) = eng.require() {
        fail(e);
    }

    // 监听进度：每 1.5 秒读一次 project.json，把阶段变化打到 stdout
    let watch_dir = dir.clone();
    std::thread::spawn(move || {
        let mut last = String::new();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let Some(t) = project::load(&watch_dir) else {
                continue;
            };
            let snap: Vec<String> = t
                .stages
                .iter()
                .map(|s| format!("{}:{:?}", s.key, s.status))
                .collect();
            let line = format!(
                "{:?} {}",
                t.status,
                t.stages
                    .iter()
                    .find(|s| matches!(s.status, model::StageStatus::Running))
                    .map(|s| format!("[{}] {}", s.label, s.detail.clone().unwrap_or_default()))
                    .unwrap_or_default()
            );
            let key = format!("{line}|{}", snap.join(","));
            if key != last {
                last = key;
                println!("  {line}");
            }
        }
    });

    let cancel = Arc::new(AtomicBool::new(false));
    let ctx = pipeline::Ctx::new(app.clone(), eng, cancel);
    pipeline::run_pipeline(&ctx, &mut task);

    let final_task = project::load(&dir).unwrap_or(task);
    println!(
        "\n结束：{:?}  产物：splat={:?} mesh={:?} tiles={:?}",
        final_task.status,
        final_task.outputs.splat,
        final_task.outputs.mesh,
        final_task.outputs.tiles
    );
    if let Some(e) = final_task.error {
        eprintln!("错误：{e}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn map_with(id: &str) -> (Mutex<HashMap<String, Arc<AtomicBool>>>, Arc<AtomicBool>) {
        let flag = Arc::new(AtomicBool::new(false));
        let mut m = HashMap::new();
        m.insert(id.to_string(), flag.clone());
        (Mutex::new(m), flag)
    }

    #[test]
    fn not_running_deletes_immediately() {
        let (running, _) = map_with("other");
        let now = Instant::now();
        let was = stop_before_delete(&running, "abc", Duration::from_secs(5)).unwrap();
        assert!(!was);
        assert!(now.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn running_task_gets_cancelled_then_waited_out() {
        // 模拟流水线线程：收到取消标志后 150 ms 把自己从表里摘掉
        let (running, flag) = map_with("abc");
        let running = Arc::new(running);
        {
            let running = running.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                running.lock().unwrap().remove("abc");
            });
        }
        let was = stop_before_delete(&running, "abc", Duration::from_secs(5)).unwrap();
        assert!(was, "原本在跑，应该返回 true");
        assert!(flag.load(Ordering::SeqCst), "取消标志必须已置位");
        assert!(!running.lock().unwrap().contains_key("abc"));
    }

    #[test]
    fn wait_times_out_instead_of_deleting_under_the_thread() {
        let (running, flag) = map_with("abc");
        let t0 = Instant::now();
        let err = stop_before_delete(&running, "abc", Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("收尾"), "错误文案要告诉用户再试一次：{err}");
        assert!(t0.elapsed() >= Duration::from_millis(300));
        assert!(flag.load(Ordering::SeqCst));
        // 超时不能动文件，这里靠"仍然留在表里"体现：调用方删之前会拿到 Err 直接返回
        assert!(running.lock().unwrap().contains_key("abc"));
    }
}
