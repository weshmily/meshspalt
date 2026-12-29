//! 七阶段流水线：素材分析 → 抽帧 → 位姿解算 → 训练 → 出网格 → 切片 → 报告。
//!
//! 设计要点（对应手册第 11 节）：
//! - 单任务串行，阶段状态写进 project.json，断点续跑只跑没 done 的阶段；
//! - 每个引擎都是一次子进程，stdout 只当日志，进度来自对输出行的解析；
//! - 取消要杀进程树，否则显存被占住，下一次直接 OOM；
//! - 产物先写临时名再改名，中途断电不会留下"看着有其实是半截"的文件。

use crate::engines::Engines;
use crate::material::{self, human_size};
use crate::model::{now_ms, LogEvent, Mode, StageStatus, Task, TaskStatus, Trainer};
use crate::planner::{self, Plan};
use crate::project;
use crate::runner::{self, Spec};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub enum StageErr {
    Cancel,
    Fail(String),
}

impl From<String> for StageErr {
    fn from(s: String) -> Self {
        StageErr::Fail(s)
    }
}

type StageResult = Result<(), StageErr>;

pub struct Ctx {
    pub app: AppHandle,
    pub engines: Engines,
    pub cancel: Arc<AtomicBool>,
}

impl Ctx {
    pub fn new(app: AppHandle, engines: Engines, cancel: Arc<AtomicBool>) -> Self {
        Self {
            app,
            engines,
            cancel,
        }
    }

    fn emit_task(&self, task: &Task) {
        let _ = self.app.emit("task://update", task);
    }

    fn log(&self, task: &Task, stage: &str, line: &str) {
        project::append_log(Path::new(&task.project_dir), stage, line);
        let _ = self.app.emit(
            "task://log",
            LogEvent {
                task_id: task.id.clone(),
                stage: stage.to_string(),
                line: line.to_string(),
            },
        );
    }

    fn persist(&self, task: &mut Task) {
        task.updated_at = now_ms();
        let _ = project::save(task);
        self.emit_task(task);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// 更新某阶段进度并落盘推送
    fn set_stage(
        &self,
        task: &mut Task,
        idx: usize,
        progress: Option<f64>,
        detail: Option<String>,
    ) {
        {
            let s = &mut task.stages[idx];
            if progress.is_some() {
                s.progress = progress;
            }
            if let Some(d) = detail {
                s.detail = Some(d);
            }
        }
        self.persist(task);
    }
}

fn work(task: &Task) -> PathBuf {
    PathBuf::from(&task.project_dir).join("work")
}

/// 子进程挂了：把最后几十行输出写进日志，再给一句人话。
/// 少了这个，失败时用户只能看到"训练失败"，根本不知道是 OOM 还是路径错。
/// 从输出尾部吸出真正的异常行（Python traceback 最后一行等）
fn last_error_line(tail: &[String]) -> Option<String> {
    let mut found = None;
    for raw in tail {
        let l = raw.trim();
        let lower = l.to_ascii_lowercase();
        let hit = lower.contains("out of memory")
            || l.starts_with("ValueError:")
            || l.starts_with("RuntimeError:")
            || l.starts_with("AssertionError")
            || l.starts_with("ImportError:")
            || l.starts_with("ModuleNotFoundError:")
            || l.starts_with("FileNotFoundError:")
            || l.starts_with("TypeError:")
            || l.starts_with("KeyError:")
            || l.starts_with("AttributeError:")
            || l.starts_with("IndexError:")
            || l.starts_with("OSError:")
            || l.starts_with("CUDA error")
            || l.starts_with("torch.");
        if hit {
            let mut s: String = l.chars().take(180).collect();
            if l.chars().count() > 180 {
                s.push('…');
            }
            found = Some(s);
        }
    }
    found
}

fn died(ctx: &Ctx, task: &Task, stage: &str, msg: &str, o: &runner::Outcome) -> StageErr {
    ctx.log(
        task,
        stage,
        &format!("—— 失败（退出码 {}）：{msg} ——", o.code),
    );
    for line in &o.tail {
        ctx.log(task, stage, line);
    }
    StageErr::Fail(msg.to_string())
}

fn out(task: &Task) -> PathBuf {
    PathBuf::from(&task.project_dir).join("out")
}

/// 「重新生成」前清掉所有派生缓存：不清这些目录的话，各阶段看到旧帧/旧位姿/旧模型/旧网格
/// 就直接"复用已有"秒过，点重新生成等于什么都没重跑。
pub fn clear_for_regenerate(task: &mut Task) -> Result<(), String> {
    let work_dir = work(task);
    for sub in ["frames", "colmap", "panorama-training", "train", "logs"] {
        let p = work_dir.join(sub);
        if p.exists() {
            fs::remove_dir_all(&p)
                .map_err(|e| format!("清理旧缓存失败（{}）：{e}", p.display()))?;
        }
    }
    task.panorama = None;
    let out_dir = out(task);
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)
            .map_err(|e| format!("清理旧产物失败（{}）：{e}", out_dir.display()))?;
    }
    // 补拍任务需要重新冻结原任务的帧 / 位姿 / 热启动高斯
    if let Some(r) = task.reshoot.as_mut() {
        r.frames_imported = false;
    }
    Ok(())
}

fn frames_dir(task: &Task) -> PathBuf {
    work(task).join("frames")
}

fn undist_dir(task: &Task) -> PathBuf {
    work(task).join("colmap").join("undistorted")
}

fn panorama_training_dir(task: &Task) -> PathBuf {
    work(task).join("panorama-training")
}

/// 训练/出网格真正读取的数据集：全景任务是 ERP 展开后的 6 面针孔缓存，普通任务是去畸变目录。
fn training_dataset_dir(task: &Task) -> PathBuf {
    if task.panorama.is_some() {
        panorama_training_dir(task)
    } else {
        undist_dir(task)
    }
}

fn count_images_recursive(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            n += count_images_recursive(&p);
        } else if p.is_file() && is_image_ext(&p) {
            n += 1;
        }
    }
    n
}

/// 补拍快照目录：原帧 / 原 COLMAP 模型 / 原预处理图 / 原高斯初始种子的冻结副本。
fn reshoot_dir(task: &Task) -> PathBuf {
    work(task).join("reshoot")
}

/// 优先硬链接（同盘秒完成、不额外占空间），跨盘或文件系统不支持时退回复制。
fn link_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
    }
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => fs::copy(src, dst)
            .map(|_| ())
            .map_err(|e| format!("复制 {} 失败：{e}", src.display())),
    }
}

/// 递归链接/复制目录（补拍快照用）。只搬普通文件，忽略空目录。
fn link_or_copy_tree(src: &Path, dst: &Path) -> Result<u32, String> {
    if !src.is_dir() {
        return Err(format!("目录不存在：{}", src.display()));
    }
    fs::create_dir_all(dst).map_err(|e| format!("建目录 {} 失败：{e}", dst.display()))?;
    let mut n = 0u32;
    for ent in fs::read_dir(src).map_err(|e| format!("读 {} 失败：{e}", src.display()))? {
        let ent = ent.map_err(|e| e.to_string())?;
        let from = ent.path();
        let to = dst.join(ent.file_name());
        if from.is_dir() {
            n += link_or_copy_tree(&from, &to)?;
        } else if from.is_file() {
            link_or_copy(&from, &to)?;
            n += 1;
        }
    }
    Ok(n)
}

fn dir_has_image(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|it| it.flatten().any(|e| e.path().is_file() && is_image_ext(&e.path())))
        .unwrap_or(false)
}

fn frames_have_alpha(frames: &Path) -> bool {
    fs::read_dir(frames)
        .map(|it| {
            it.flatten()
                .any(|e| is_image_ext(&e.path()) && has_alpha_channel(&e.path()))
        })
        .unwrap_or(false)
}

/// PLY 头里的顶点数（OOOBrush init.ply / 旧 splat 的点数），用于把
/// 动态 Splat 预算抬到不低于初始化点数。
fn ply_vertex_count(path: &Path) -> Option<u32> {
    let bytes = read_head(path, 8192);
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("element vertex") {
            return rest.trim().split_whitespace().next()?.parse::<u32>().ok();
        }
        if line == "end_header" {
            break;
        }
    }
    None
}

/// 原模型只有一个相机时返回它的 camera_id（补拍「拍摄设置相同」复用该内参）。
fn single_camera_id(model: &Path) -> Option<u32> {
    let bytes = fs::read(model.join("cameras.bin")).ok()?;
    let mut pos = 0usize;
    let count = read_u64_at(&bytes, &mut pos)?;
    if count != 1 {
        return None;
    }
    read_u32_at(&bytes, &mut pos)
}

fn write_lines(path: &Path, lines: &[String]) -> Result<(), StageErr> {
    fs::write(path, lines.join("\n"))
        .map_err(|e| StageErr::Fail(format!("写 {} 失败：{e}", path.display())))
}

/// 已注册图像张数：TSDF 的 tqdm 进度是按"第几张图"走的，用它换算百分比
fn count_depth_frames(task: &Task) -> usize {
    count_images_recursive(&training_dataset_dir(task).join("images"))
}

/// `TSDF integration progress: 60it [04:51, 10.77s/it]` → 0.67
fn tsdf_progress(line: &str, frames: usize) -> Option<f64> {
    if frames == 0 || !line.starts_with("TSDF integration progress") {
        return None;
    }
    let rest = line.split(':').nth(1)?.trim_start();
    let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let done: f64 = num.parse().ok()?;
    Some((done / frames as f64).clamp(0.0, 1.0))
}

/// 出网格的体素：按高斯点云对角线折算，再叠档位系数，并且不低于档位底线。
///
/// 依据是实测：90 张图 / 165 万高斯、场景半径 8 m 时，5 mm 体素在第 60 帧就吃到
/// 44 GB（64 GB 机器直接见底），8 mm 到 100% 也要 60 GB 上下。按对角线折算到
/// 1.5 cm 量级，内存能落到 10 GB 以内，杆塔这种细长构件也还看得清。
fn adaptive_voxel(task: &Task, plan: &Plan) -> f64 {
    // 每 3000 m 对角线给 1 m 体素 ≈ 场景半对角线 / 1500：杆塔这种 40 多米对角线的场景
    // 落在 1.5 cm 上下，实测能跑完（约 20 GB 内存、180 MB 网格），再细就要看机器脸色了
    let (div, cap) = match task.quality {
        crate::model::Quality::Fast => (1800.0, 0.04),
        crate::model::Quality::Balanced => (3000.0, 0.02),
        crate::model::Quality::Fine => (4200.0, 0.012),
    };
    let adaptive = task
        .outputs
        .splat
        .as_ref()
        .map(PathBuf::from)
        .and_then(|p| crate::preview::splat_diag(&p))
        .map(|diag| diag / div);
    match adaptive {
        Some(v) => v.clamp(plan.voxel_size, cap),
        None => plan.voxel_size,
    }
}

fn model_dir(task: &Task) -> PathBuf {
    work(task).join("train")
}

/// 数一个目录里的图片帧
fn count_frames(dir: &Path) -> u32 {
    let mut n = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "tif" | "tiff") {
                n += 1;
            }
        }
    }
    n
}

/// 找最新的 `point_cloud/iteration_<n>`，返回 (n, ply 路径)
fn latest_point_cloud(model: &Path) -> Option<(u32, PathBuf)> {
    let pc = model.join("point_cloud");
    let mut best: Option<(u32, PathBuf)> = None;
    for e in fs::read_dir(pc).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let iter: u32 = match name.strip_prefix("iteration_").and_then(|s| s.parse().ok()) {
            Some(v) => v,
            None => continue,
        };
        let ply = e.path().join("point_cloud.ply");
        if ply.is_file() {
            if best.as_ref().map(|(b, _)| iter > *b).unwrap_or(true) {
                best = Some((iter, ply));
            }
        }
    }
    best
}

fn checkpoint_iteration(name: &str) -> Option<u32> {
    name.strip_prefix("chkpnt")?
        .strip_suffix(".pth")?
        .parse()
        .ok()
}

/// 只认已经原子改名完成的检查点；取消时留下的 .pth.tmp 不会被拿来续训。
fn latest_checkpoint(model: &Path) -> Option<(u32, PathBuf)> {
    let mut best: Option<(u32, PathBuf)> = None;
    for e in fs::read_dir(model).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(iter) = checkpoint_iteration(&name) else {
            continue;
        };
        let path = e.path();
        if path.is_file() && best.as_ref().map(|(b, _)| iter > *b).unwrap_or(true) {
            best = Some((iter, path));
        }
    }
    best
}

/// fused 模式下挑一个点云文件：优先 ply/pcd/xyz（open3d 能直接读）
fn pick_cloud(source: &Path) -> Option<PathBuf> {
    let scan = material::scan(source).ok()?;
    let mut clouds = scan.clouds;
    clouds.sort_by_key(|p| {
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "ply" => 0,
            "pcd" | "xyz" => 1,
            _ => 2,
        }
    });
    clouds.into_iter().next()
}

/// COLMAP 的 images.bin 头 8 字节就是注册图像数
fn count_registered(images_bin: &Path) -> Option<u32> {
    let bytes = fs::read(images_bin).ok()?;
    if bytes.len() < 8 {
        return None;
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&bytes[0..8]);
    Some(u64::from_le_bytes(arr) as u32)
}

fn read_head(path: &Path, n: usize) -> Vec<u8> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    let Ok(mut f) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut done = 0;
    while done < n {
        match f.read(&mut buf[done..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => done += k,
        }
    }
    buf.truncate(done);
    buf
}

/// 是否带 alpha（透明像素下的 RGB 经常是成像/抠图留下的脏数据）
fn has_alpha_channel(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => {
            let b = read_head(path, 33);
            b.len() > 25 && &b[0..8] == b"\x89PNG\r\n\x1a\n" && matches!(b[25], 4 | 6)
        }
        "webp" => {
            let b = read_head(path, 32);
            b.len() >= 25
                && &b[0..4] == b"RIFF"
                && &b[8..12] == b"WEBP"
                && ((&b[12..16] == b"VP8X" && (b[20] & 0x10) != 0)
                    || (&b[12..16] == b"VP8L" && (b[24] & 0x10) != 0))
        }
        _ => false,
    }
}

/// 视频元数据。和 OOOSplat 一样先由 FFprobe 读参数，再决定采样帧率与工作分辨率。
#[derive(Debug, Clone)]
struct VideoInfo {
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    total_frames: u64,
    has_alpha: bool,
    /// FFprobe 球面元数据 + 画幅/旋转判断（全景视频输入）
    projection: crate::panorama::ProjectionDetection,
}

fn parse_rational(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let a: f64 = a.trim().parse().ok()?;
    let b: f64 = b.trim().parse().ok()?;
    if b == 0.0 || !a.is_finite() || !b.is_finite() {
        return None;
    }
    let v = a / b;
    (v > 0.0).then_some(v)
}

fn probe_video(ctx: &Ctx, path: &Path) -> Result<VideoInfo, StageErr> {
    let out = std::process::Command::new(&ctx.engines.ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg(path)
        .output()
        .map_err(|e| StageErr::Fail(format!("调用 ffprobe 失败：{e}")))?;
    if !out.status.success() {
        return Err(StageErr::Fail(format!(
            "FFprobe 读取视频失败（{}）：{}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| StageErr::Fail(format!("FFprobe 输出解析失败：{e}")))?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let vs = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("video"))
        .ok_or_else(|| StageErr::Fail("视频里没有视频流".into()))?;
    let width = vs["width"].as_u64().unwrap_or(0) as u32;
    let height = vs["height"].as_u64().unwrap_or(0) as u32;
    let fps = ["avg_frame_rate", "r_frame_rate"]
        .iter()
        .filter_map(|k| vs[*k].as_str())
        .find_map(parse_rational)
        .unwrap_or(0.0);
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| vs["duration"].as_str().and_then(|s| s.parse::<f64>().ok()))
        .unwrap_or(0.0);
    let total_frames = vs["nb_frames"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| (duration * fps).round() as u64);
    let pix_fmt = vs["pix_fmt"].as_str().unwrap_or("").to_ascii_lowercase();
    let has_alpha = pix_fmt.starts_with("yuva")
        || pix_fmt.contains("rgba")
        || pix_fmt.contains("bgra")
        || pix_fmt.contains("argb")
        || pix_fmt.contains("abgr")
        || pix_fmt.starts_with("ya8")
        || pix_fmt.starts_with("ya16")
        || pix_fmt.starts_with("graya");
    let projection = crate::panorama::detect_ffprobe_json(&v, path);
    Ok(VideoInfo {
        width,
        height,
        fps,
        duration,
        total_frames,
        has_alpha,
        projection,
    })
}

/// OOOSplat 在规划前会读实际帧数（不拿 avg fps 推）。这里用 FFprobe 数视频包，
/// 比逐帧解码快，且对 mov/mp4 的 nb_frames 缺失或不准更稳。
fn probe_actual_frame_count(ctx: &Ctx, path: &Path) -> Option<u64> {
    let out = std::process::Command::new(&ctx.engines.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let n = text.trim().lines().next()?.trim().parse::<u64>().ok()?;
    (n > 0).then_some(n)
}

/// OOOSplat `balanced_selection_expression`：把升序源帧索引编成 balanced 的
/// `if(eq(n,pivot),1,if(lt(n,pivot),left,right))` 表达式，交给 FFmpeg select 精确取帧。
fn selection_expression(indices: &[u64]) -> String {
    if indices.is_empty() {
        return "0".into();
    }
    if indices.len() == 1 {
        return format!("eq(n,{})", indices[0]);
    }
    fn build(indices: &[u64], lo: usize, hi: usize) -> String {
        if lo > hi {
            return "0".into();
        }
        if lo == hi {
            return format!("eq(n,{})", indices[lo]);
        }
        let mid = lo + (hi - lo) / 2;
        format!(
            "if(eq(n,{}),1,if(lt(n,{}),{},{}))",
            indices[mid],
            indices[mid],
            build(indices, lo, mid.saturating_sub(1)),
            build(indices, mid + 1, hi)
        )
    }
    let lo = 0;
    let hi = indices.len() - 1;
    let mid = lo + (hi - lo) / 2;
    format!(
        "if(eq(n,{}),1,if(lt(n,{}),{},{}))",
        indices[mid],
        indices[mid],
        build(indices, lo, mid.saturating_sub(1)),
        build(indices, mid + 1, hi)
    )
}

fn is_image_ext(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" | "bmp"
    )
}
struct ColmapPrep {
    images: PathBuf,
    masks: Option<PathBuf>,
    has_alpha: bool,
}

fn run_ffmpeg(ctx: &Ctx, args: &[String], what: &str) -> Result<(), StageErr> {
    let mut spec = Spec::new(&ctx.engines.ffmpeg);
    for a in args {
        spec = spec.arg(a);
    }
    match runner::run(&spec, &ctx.cancel, |_| {}) {
        Ok(o) if o.cancelled => Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => Err(StageErr::Fail(format!(
            "{what}失败：{}",
            o.tail.join(" | ")
        ))),
        Ok(_) => Ok(()),
        Err(e) => Err(StageErr::Fail(e)),
    }
}

/// 顺序匹配闭环检测用的 COLMAP 词袋树。OOOSplat 发行包内置
/// `lib/colmap/vocab_tree_faiss_flickr100K_words256K.bin`；这里同样优先找该位置，
/// 找不到就关闭闭环检测（顺序匹配 overlap 10 仍照常工作）。
fn find_vocab_tree(ctx: &Ctx) -> Option<PathBuf> {
    const NAME: &str = "vocab_tree_faiss_flickr100K_words256K.bin";
    let candidates = [
        ctx.engines.colmap_dir.join("lib").join("colmap").join(NAME),
        ctx.engines.colmap_dir.join(NAME),
        ctx.engines.colmap_dir.join("lib").join("colmap").join("vocab_tree.bin"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn scale_expr(plan: &Plan, pano: Option<&crate::panorama::PanoramaConfig>) -> String {
    if let Some(p) = pano {
        // 全景帧已按 SfM 分辨率抽出，这里只统一色彩/编码，必须保持严格 2:1 与相机参数一致。
        format!("scale={}:{}:flags=lanczos", p.sfm_width, p.sfm_height)
    } else if plan.long_side > 0 {
        format!("scale='min({},iw)':-2", plan.long_side)
    } else {
        "scale='trunc(iw/2)*2':'trunc(ih/2)*2'".to_string()
    }
}

/// 准备 COLMAP 特征输入：
/// - 有透明素材：按 OOOSplat 的做法，COLMAP 用「黑底预乘 RGB + 二值 mask」，
///   不再把透明图合成白底（白底会混进 SIFT 特征，也会导致训练背景失配）；
/// - 不透明素材：只做长边缩放存 JPEG。
/// 训练图像不在这里生成，去畸变后再从原始 RGBA + mask 合成。
fn prepare_colmap_images(
    ctx: &Ctx,
    task: &mut Task,
    plan: &Plan,
    frames: &Path,
    base: &Path,
    idx: usize,
    pano: Option<&crate::panorama::PanoramaConfig>,
) -> Result<ColmapPrep, StageErr> {
    let dir = base.join("images");
    let masks_dir = base.join("masks");
    let mut src_frames: Vec<PathBuf> = fs::read_dir(frames)
        .map_err(|e| StageErr::Fail(format!("读 frames 目录失败：{e}")))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_image_ext(&p))
        .collect();
    src_frames.sort();
    if src_frames.is_empty() {
        return Err(StageErr::Fail("没有可用的图片帧".into()));
    }
    // 透明判断只看带 alpha 像素的文件；输入统一转 PNG 后目录里可能全是 png，
    // 这时按 PNG 头里的颜色类型判断。
    let alpha_flags: Vec<bool> = src_frames.iter().map(|p| has_alpha_channel(p)).collect();
    let has_alpha = alpha_flags.iter().any(|&v| v);
    let existing_imgs = fs::read_dir(&dir)
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0);
    let existing_masks = fs::read_dir(&masks_dir)
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0);
    let panorama_size_ok = pano.is_none_or(|p| {
        fs::read_dir(&dir)
            .ok()
            .and_then(|it| {
                it.flatten()
                    .find(|e| is_image_ext(&e.path()))
                    .and_then(|e| image_dimensions(&e.path()))
            })
            .is_some_and(|(w, h)| w == p.sfm_width && h == p.sfm_height)
    });
    if existing_imgs == src_frames.len()
        && panorama_size_ok
        && (!has_alpha || existing_masks == src_frames.len())
    {
        return Ok(ColmapPrep {
            images: dir,
            masks: has_alpha.then_some(masks_dir),
            has_alpha,
        });
    }

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&masks_dir);
    fs::create_dir_all(&dir).map_err(|e| StageErr::Fail(format!("建 colmap/images 失败：{e}")))?;
    if has_alpha {
        fs::create_dir_all(&masks_dir)
            .map_err(|e| StageErr::Fail(format!("建 colmap/masks 失败：{e}")))?;
    }
    let scale = scale_expr(plan, pano);
    let premul_filter = format!(
        "color=black:s=1x1[bg];[0:v]format=rgba[fg];[bg][fg]scale2ref=w=ref_w:h=ref_h[bg2][fg2];[bg2][fg2]overlay=shortest=1:format=auto,{scale},format=rgb24[out]"
    );
    let mask_filter = format!("[0:v]alphaextract,{scale},format=gray[out]");
    // OOOSplat 视频透明通道的 mask 是 128 阈值二值图；原图 RGBA 的 RGB 不预乘、直接保留
    let video_mask_filter = format!(
        "[0:v]alphaextract,{scale},lut=y='if(gte(val,128),255,0)',format=gray[out]"
    );
    let video_rgb_filter = format!("[0:v]{scale},format=rgb24[out]");
    let white_mask_filter = format!("[0:v]{scale},format=gray,lut=y=255[out]");

    let long_txt = if let Some(p) = pano {
        format!("{}×{}（全景 ERP）", p.sfm_width, p.sfm_height)
    } else if plan.long_side == 0 {
        "原尺寸".to_string()
    } else {
        plan.long_side.to_string()
    };
    if has_alpha {
        ctx.log(
            task,
            "colmap",
            &format!("预处理图片（长边 {long_txt}，透明图：黑底预乘 RGB + Mask，不合成白底）"),
        );
    } else {
        ctx.log(task, "colmap", &format!("预处理图片（长边 {long_txt}）"));
    }

    let total = src_frames.len() as f64;
    for (i, src) in src_frames.iter().enumerate() {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("img");
        let name = format!("{stem}.png");
        let dst = dir.join(&name);
        let what = format!(
            "图片预处理（{}）",
            src.file_name().unwrap_or_default().to_string_lossy()
        );
        if has_alpha {
            let is_video_frame = stem.to_ascii_lowercase().contains("vid");
            if alpha_flags[i] {
                // 图片透明稿：OOOSplat 用黑底预乘 RGB + 灰度 alpha mask；
                // 视频透明稿：保留原 RGB（不预乘）+ 128 阈值二值 mask。
                let (rgb_filter, mask_f) = if is_video_frame {
                    (video_rgb_filter.clone(), video_mask_filter.clone())
                } else {
                    (premul_filter.clone(), mask_filter.clone())
                };
                let args = vec![
                    "-y".into(),
                    "-hide_banner".into(),
                    "-nostdin".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-i".into(),
                    src.display().to_string(),
                    "-filter_complex".into(),
                    rgb_filter,
                    "-map".into(),
                    "[out]".into(),
                    "-frames:v".into(),
                    "1".into(),
                    dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &what)?;
                let mask_dst = masks_dir.join(format!("{name}.png"));
                let args = vec![
                    "-y".into(),
                    "-hide_banner".into(),
                    "-nostdin".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-i".into(),
                    src.display().to_string(),
                    "-filter_complex".into(),
                    mask_f,
                    "-map".into(),
                    "[out]".into(),
                    "-frames:v".into(),
                    "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("{what} Mask"))?;
            } else {
                let args = vec![
                    "-y".into(),
                    "-hide_banner".into(),
                    "-nostdin".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-i".into(),
                    src.display().to_string(),
                    "-vf".into(),
                    scale.clone(),
                    "-frames:v".into(),
                    "1".into(),
                    dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &what)?;
                let mask_dst = masks_dir.join(format!("{name}.png"));
                let args = vec![
                    "-y".into(),
                    "-hide_banner".into(),
                    "-nostdin".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-i".into(),
                    src.display().to_string(),
                    "-filter_complex".into(),
                    white_mask_filter.clone(),
                    "-map".into(),
                    "[out]".into(),
                    "-frames:v".into(),
                    "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("{what} Mask"))?;
            }
        } else {
            let args = vec![
                "-y".into(),
                "-hide_banner".into(),
                "-nostdin".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                src.display().to_string(),
                "-vf".into(),
                scale.clone(),
                "-frames:v".into(),
                "1".into(),
                "-q:v".into(),
                "2".into(),
                dst.display().to_string(),
            ];
            // 不透明素材仍用 JPEG 存，COLMAP 更省磁盘
            let jpg = dir.join(format!("{stem}.jpg"));
            let args: Vec<String> = args
                .into_iter()
                .map(|a| {
                    if a == dst.display().to_string() {
                        jpg.display().to_string()
                    } else {
                        a
                    }
                })
                .collect();
            let _ = fs::remove_file(&dst);
            run_ffmpeg(ctx, &args, &what)?;
        }
        if i % 5 == 0 || i + 1 == src_frames.len() {
            let p = 0.01 + 0.03 * ((i + 1) as f64 / total);
            ctx.set_stage(
                task,
                idx,
                Some(p),
                Some(format!("图片预处理 {}/{}", i + 1, src_frames.len())),
            );
        }
    }
    Ok(ColmapPrep {
        images: dir,
        masks: has_alpha.then_some(masks_dir),
        has_alpha,
    })
}

/// 增量补拍：只预处理新帧并追加进已有的 `colmap/images` / `masks`，
/// 输出命名/滤镜与全量 `prepare_colmap_images` 完全一致（旧文件名保持原样）。
fn prepare_colmap_subset(
    ctx: &Ctx,
    _task: &Task,
    plan: &Plan,
    files: &[PathBuf],
    images_dir: &Path,
    masks_dir: &Path,
    has_alpha: bool,
) -> StageResult {
    fs::create_dir_all(images_dir).map_err(|e| StageErr::Fail(format!("建 colmap/images 失败：{e}")))?;
    if has_alpha {
        fs::create_dir_all(masks_dir).map_err(|e| StageErr::Fail(format!("建 colmap/masks 失败：{e}")))?;
    }
    let scale = scale_expr(plan, None);
    let premul_filter = format!(
        "color=black:s=1x1[bg];[0:v]format=rgba[fg];[bg][fg]scale2ref=w=ref_w:h=ref_h[bg2][fg2];[bg2][fg2]overlay=shortest=1:format=auto,{scale},format=rgb24[out]"
    );
    let mask_filter = format!("[0:v]alphaextract,{scale},format=gray[out]");
    let video_mask_filter = format!(
        "[0:v]alphaextract,{scale},lut=y='if(gte(val,128),255,0)',format=gray[out]"
    );
    let video_rgb_filter = format!("[0:v]{scale},format=rgb24[out]");
    let white_mask_filter = format!("[0:v]{scale},format=gray,lut=y=255[out]");

    for src in files {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("img");
        let what = format!(
            "补拍图片预处理（{}）",
            src.file_name().unwrap_or_default().to_string_lossy()
        );
        if has_alpha {
            let dst = images_dir.join(format!("{stem}.png"));
            let mask_dst = masks_dir.join(format!("{stem}.png.png"));
            let alpha = has_alpha_channel(src);
            if alpha {
                let is_video_frame = stem.to_ascii_lowercase().contains("vid");
                let (rgb_filter, mask_f) = if is_video_frame {
                    (video_rgb_filter.clone(), video_mask_filter.clone())
                } else {
                    (premul_filter.clone(), mask_filter.clone())
                };
                let args = vec![
                    "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                    "-loglevel".into(), "error".into(),
                    "-i".into(), src.display().to_string(),
                    "-filter_complex".into(), rgb_filter,
                    "-map".into(), "[out]".into(),
                    "-frames:v".into(), "1".into(),
                    dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &what)?;
                let args = vec![
                    "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                    "-loglevel".into(), "error".into(),
                    "-i".into(), src.display().to_string(),
                    "-filter_complex".into(), mask_f,
                    "-map".into(), "[out]".into(),
                    "-frames:v".into(), "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("{what} Mask"))?;
            } else {
                let args = vec![
                    "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                    "-loglevel".into(), "error".into(),
                    "-i".into(), src.display().to_string(),
                    "-vf".into(), scale.clone(),
                    "-frames:v".into(), "1".into(),
                    dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &what)?;
                let args = vec![
                    "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                    "-loglevel".into(), "error".into(),
                    "-i".into(), src.display().to_string(),
                    "-filter_complex".into(), white_mask_filter.clone(),
                    "-map".into(), "[out]".into(),
                    "-frames:v".into(), "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("{what} Mask"))?;
            }
        } else {
            let dst = images_dir.join(format!("{stem}.jpg"));
            let args = vec![
                "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                "-loglevel".into(), "error".into(),
                "-i".into(), src.display().to_string(),
                "-vf".into(), scale.clone(),
                "-frames:v".into(), "1".into(),
                "-q:v".into(), "2".into(),
                dst.display().to_string(),
            ];
            run_ffmpeg(ctx, &args, &what)?;
        }
    }
    Ok(())
}

/// mapper 可能输出多个模型（碎片 + 主模型），挑注册图像最多的那个
fn largest_sparse_model(sparse: &Path) -> Option<(PathBuf, u32)> {
    let mut best: Option<(PathBuf, u32)> = None;
    let mut consider = |dir: &Path| {
        if !dir.join("cameras.bin").is_file() {
            return;
        }
        let Some(n) = count_registered(&dir.join("images.bin")) else {
            return;
        };
        if best.as_ref().map(|(_, b)| n > *b).unwrap_or(true) {
            best = Some((dir.to_path_buf(), n));
        }
    };
    if sparse.join("cameras.bin").is_file() {
        consider(sparse);
    }
    if let Ok(ents) = fs::read_dir(sparse) {
        for ent in ents.flatten() {
            let path = ent.path();
            if path.is_dir() {
                consider(&path);
            }
        }
    }
    best
}

/// 从 "Processed file [12/120]" 这类行里抽 (12, 120)
fn parse_ratio(line: &str) -> Option<(f64, f64)> {
    let start = line.find('[')?;
    let end = line[start..].find(']')? + start;
    let inner = &line[start + 1..end];
    let (a, b) = inner.split_once('/')?;
    let a: f64 = a.trim().parse().ok()?;
    let b: f64 = b.trim().parse().ok()?;
    if b <= 0.0 {
        return None;
    }
    Some((a, b))
}

/// 从任意文本里找 "13500/30000" 这样的比例（tqdm 的进度就长这样）。
/// 比 parse_ratio 宽松：不要求方括号，按空白切成 token 逐个试。
fn parse_pair(line: &str) -> Option<(f64, f64)> {
    for token in line.split(|c: char| c.is_whitespace() || c == '[' || c == ']' || c == '|') {
        if let Some((a, b)) = token.split_once('/') {
            let a: f64 = a.trim().parse().ok()?;
            let b: f64 = b.trim().parse().ok()?;
            if b > 0.0 {
                return Some((a, b));
            }
        }
    }
    None
}

/// 正常训练最多 10 秒刷一次；单次迭代超过 10 秒时每步都刷，避免界面几百次不更新。
fn training_progress_due(
    current: u32,
    total: u32,
    last_reported: Option<u32>,
    elapsed: Duration,
) -> bool {
    if current == 0 || total == 0 || last_reported == Some(current) {
        return false;
    }
    last_reported.is_none() || current >= total || elapsed >= Duration::from_secs(10)
}

#[cfg(test)]
mod training_progress_tests {
    use super::*;

    #[test]
    fn only_complete_checkpoint_names_are_accepted() {
        assert_eq!(checkpoint_iteration("chkpnt1000.pth"), Some(1000));
        assert_eq!(checkpoint_iteration("chkpnt30000.pth"), Some(30000));
        assert_eq!(checkpoint_iteration("chkpnt1000.pth.tmp"), None);
        assert_eq!(checkpoint_iteration("point_cloud.ply"), None);
    }

    #[test]
    fn slow_iteration_is_not_hidden_by_percentage_throttle() {
        assert!(training_progress_due(1, 30000, None, Duration::ZERO));
        assert!(!training_progress_due(
            2711,
            30000,
            Some(2710),
            Duration::from_secs(2)
        ));
        assert!(training_progress_due(
            2793,
            30000,
            Some(2710),
            Duration::from_secs(248)
        ));
        assert!(training_progress_due(
            30000,
            30000,
            Some(29999),
            Duration::from_secs(1)
        ));
        assert!(!training_progress_due(
            30000,
            30000,
            Some(30000),
            Duration::from_secs(20)
        ));
    }

    #[test]
    fn picks_real_error_line_from_tail() {
        let tail: Vec<String> = vec![
            "Training progress: 1%|  | 280/20000 [00:01<01:44, 187.96it/s]".into(),
            "Traceback (most recent call last):".into(),
            "ValueError: empty range for randrange() (0, 0, 0)".into(),
        ];
        assert_eq!(
            last_error_line(&tail).as_deref(),
            Some("ValueError: empty range for randrange() (0, 0, 0)")
        );
    }

    #[test]
    fn dynamic_splat_budget_matches_ooosplat_formula() {
        // OOOSplat splat_budget 测试向量：364_993_345 px / 66_218 tracked / 191_175 obs。
        let b = BrushSplatBudget {
            sparse: 66_218,
            tracked: 66_218,
            observations: 191_175,
            effective_pixels: 364_993_345,
            max_edge: 1600,
        };
        // 旧公式系数 0.5 得 2,220,679；新系数 Fast=0.2 约为其 40%。
        let fast = dynamic_max_splats(&b, crate::model::Quality::Fast, 1600, None).unwrap();
        assert!((fast as i64 - 888_272).abs() <= 2, "fast={fast}");
        let balanced =
            dynamic_max_splats(&b, crate::model::Quality::Balanced, 1600, None).unwrap();
        assert!(balanced > fast);
        // 显存保护：1 GiB = 50 万。
        assert_eq!(
            dynamic_max_splats(&b, crate::model::Quality::Fast, 1600, Some(1024)).unwrap(),
            500_000
        );
        // SFM 初始点不能被 cap 掉。
        let tiny = BrushSplatBudget {
            sparse: 900_000,
            ..b
        };
        assert_eq!(
            dynamic_max_splats(&tiny, crate::model::Quality::Fast, 1600, Some(1024)).unwrap(),
            900_000
        );
    }

    #[test]
    fn ply_vertex_count_reads_init_points() {
        let p = std::env::temp_dir().join(format!("meshsplat_ply_count_{}.ply", std::process::id()));
        fs::write(
            &p,
            b"ply\nformat binary_little_endian 1.0\nelement vertex 21862\nproperty float x\nend_header\n",
        )
        .unwrap();
        assert_eq!(ply_vertex_count(&p), Some(21862));
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn reshoot_condition_parses_three_modes() {
        use crate::model::ReshootCondition;
        assert_eq!(ReshootCondition::parse("good").unwrap(), ReshootCondition::Good);
        assert_eq!(
            ReshootCondition::parse("appearance").unwrap(),
            ReshootCondition::Appearance
        );
        assert_eq!(
            ReshootCondition::parse("geometry").unwrap(),
            ReshootCondition::Geometry
        );
        assert!(ReshootCondition::parse("nope").is_err());
    }

    #[test]
    fn brush_budget_parses_colmap_tracks_and_alpha_pixels() {
        let root = std::env::temp_dir().join(format!(
            "meshsplat_budget_parse_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let model = root.join("sparse").join("0");
        let images = root.join("images");
        fs::create_dir_all(&model).unwrap();
        fs::create_dir_all(&images).unwrap();

        // images.bin：1 张图 id=1，2 个 2D 观测。
        let mut ib = Vec::new();
        ib.extend_from_slice(&1u64.to_le_bytes());
        ib.extend_from_slice(&1u32.to_le_bytes());
        ib.extend_from_slice(&[0u8; 56]);
        ib.extend_from_slice(&1u32.to_le_bytes());
        ib.extend_from_slice(b"a.png\0");
        ib.extend_from_slice(&2u64.to_le_bytes());
        ib.extend_from_slice(&[0u8; 48]);
        fs::write(model.join("images.bin"), &ib).unwrap();

        // points3D.bin：1 个点，track 里同一张图重复两次，只算 1 个有效观测。
        let mut pb = Vec::new();
        pb.extend_from_slice(&1u64.to_le_bytes());
        pb.extend_from_slice(&[0u8; 43]);
        pb.extend_from_slice(&2u64.to_le_bytes());
        pb.extend_from_slice(&1u32.to_le_bytes());
        pb.extend_from_slice(&0u32.to_le_bytes());
        pb.extend_from_slice(&1u32.to_le_bytes());
        pb.extend_from_slice(&1u32.to_le_bytes());
        fs::write(model.join("points3D.bin"), &pb).unwrap();

        // 2x2 RGBA，2 个像素 alpha > 0。
        let file = fs::File::create(images.join("a.png")).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer
            .write_image_data(&[
                10, 20, 30, 0, 10, 20, 30, 255, 10, 20, 30, 255, 10, 20, 30, 0,
            ])
            .unwrap();
        writer.finish().unwrap();

        let b = compute_brush_budget(&root).unwrap();
        assert_eq!(b.sparse, 1);
        assert_eq!(b.tracked, 1);
        assert_eq!(b.observations, 1);
        assert_eq!(b.effective_pixels, 2);
        assert_eq!(b.max_edge, 2);
        // 1 个有效像素 -> 公式仍给出 >= 1 个 splat。
        assert!(dynamic_max_splats(&b, crate::model::Quality::Fast, 2, None).unwrap() >= 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_png_alpha_channel() {
        let root =
            std::env::temp_dir().join(format!("meshsplat_alpha_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut rgba = vec![0u8; 33];
        rgba[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        rgba[25] = 6;
        let p = root.join("a.png");
        fs::write(&p, &rgba).unwrap();
        assert!(has_alpha_channel(&p));
        rgba[25] = 2;
        fs::write(&p, &rgba).unwrap();
        assert!(!has_alpha_channel(&p));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picks_largest_colmap_model() {
        let root =
            std::env::temp_dir().join(format!("meshsplat_sparse_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (name, n) in [("0", 2u64), ("1", 90u64)] {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("cameras.bin"), b"x").unwrap();
            fs::write(d.join("images.bin"), n.to_le_bytes()).unwrap();
        }
        let (path, n) = largest_sparse_model(&root).unwrap();
        assert_eq!(n, 90);
        assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("1"));
        let _ = fs::remove_dir_all(&root);
    }
}

// ---------------------------------------------------------------- 阶段实现

fn stage_analyze(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    if let Some(r) = task.reshoot.clone() {
        let summary = format!(
            "补拍任务：原任务「{}」+ 补拍素材 {}（图片 {} · 视频 {} · {}）",
            r.source_name,
            r.supplement_dir,
            task.stats.images,
            task.stats.videos,
            human_size(task.stats.total_bytes)
        );
        ctx.log(task, "analyze", &summary);
        ctx.log(
            task,
            "analyze",
            &format!(
                "补拍策略：{} · 原模型判断：{} · 原高斯初始化：{}",
                if r.reconstruction == crate::model::ReshootReconstruction::Incremental
                    && !r.fallback_full
                {
                    "增量重建（旧位姿固定）"
                } else {
                    "全量重建"
                },
                r.condition.label(),
                if r.warm_start { "开" } else { "关" }
            ),
        );
        ctx.set_stage(task, idx, Some(1.0), Some(summary));
        return Ok(());
    }
    ctx.log(task, "analyze", "扫描素材目录…");
    let src = PathBuf::from(&task.source_dir);
    let scan = material::scan(&src).map_err(|e| StageErr::Fail(e))?;

    task.stats.images = scan.stats.images;
    task.stats.videos = scan.stats.videos;
    task.stats.clouds = scan.stats.clouds;
    task.stats.total_bytes = scan.stats.total_bytes;

    if !scan.clouds.is_empty() {
        task.mode = Mode::Fused;
    }

    let summary = format!(
        "图片 {} · 视频 {} · 点云 {} · {}",
        scan.stats.images,
        scan.stats.videos,
        scan.stats.clouds,
        human_size(scan.stats.total_bytes)
    );
    ctx.log(task, "analyze", &summary);
    ctx.set_stage(task, idx, Some(0.6), Some(summary.clone()));

    if scan.usable_frames() == 0 {
        return Err(StageErr::Fail(
            "素材目录里没有照片或视频，先放一组绕着设备拍的照片".into(),
        ));
    }
    if !scan.clouds.is_empty() {
        ctx.log(
            task,
            "analyze",
            "检测到点云：联合建模，点云定几何、影像出颜色",
        );
    }

    // 素材检查的第一道闸：张数不够直接拦，别让用户等 40 分钟
    let total = scan.usable_frames();
    if total < 8 && scan.stats.videos == 0 {
        return Err(StageErr::Fail(format!(
            "只有 {total} 张照片，位姿解算基本不可能成功（建议 80 张以上）"
        )));
    }

    ctx.set_stage(task, idx, Some(1.0), Some(summary));
    Ok(())
}

/// 补拍抽帧：把原任务已经抽好的帧 + 原 COLMAP 数据库/模型/预处理图冻结进新工程，
/// 再把补拍目录里的照片/视频按同样的 Quality v2 规则追加成 `supNN_*` 帧。
fn import_reshoot_frames(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let Some(mut info) = task.reshoot.clone() else {
        return Err(StageErr::Fail("不是补拍任务".into()));
    };
    let dst = frames_dir(task);
    let snap = reshoot_dir(task);
    let _ = fs::remove_dir_all(&dst);
    let _ = fs::remove_dir_all(&snap);
    fs::create_dir_all(&dst).map_err(|e| StageErr::Fail(format!("建 frames 目录失败：{e}")))?;
    fs::create_dir_all(&snap).map_err(|e| StageErr::Fail(format!("建补拍快照目录失败：{e}")))?;

    let source_project = PathBuf::from(&info.source_project_dir);
    let src_frames = source_project.join("work").join("frames");
    let mut old_names = Vec::new();
    for ent in fs::read_dir(&src_frames)
        .map_err(|e| StageErr::Fail(format!("读原任务 frames 失败：{e}")))?
        .flatten()
    {
        let p = ent.path();
        if p.is_file() && is_image_ext(&p) {
            let name = ent.file_name().to_string_lossy().to_string();
            link_or_copy(&p, &dst.join(&name)).map_err(StageErr::Fail)?;
            old_names.push(name);
        }
    }
    old_names.sort();
    if old_names.len() < 3 {
        return Err(StageErr::Fail(format!(
            "原任务只有 {} 帧可用，不够增量补拍",
            old_names.len()
        )));
    }
    ctx.log(
        task,
        "frames",
        &format!("复用原任务「{}」{} 帧（冻结快照）", info.source_name, old_names.len()),
    );

    // 冻结原高斯：仅 OOOBrush 的「原模型整体正常」策略会把它作为 init.ply 热启动。
    if info.warm_start {
        let src_splat = project::load(&source_project)
            .and_then(|t| t.outputs.splat)
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        if let Some(p) = src_splat {
            let frozen = snap.join("init-source.ply");
            link_or_copy(&p, &frozen).map_err(StageErr::Fail)?;
            let pts = ply_vertex_count(&frozen).unwrap_or(0);
            ctx.log(
                task,
                "frames",
                &format!("已冻结原高斯作 warm start（{} 点）", pts),
            );
        } else {
            ctx.log(task, "frames", "原任务没有可用的 splat.ply，关闭原高斯初始化");
            info.warm_start = false;
        }
    }

    // 冻结原 COLMAP 数据库、预处理图、mask 与最佳稀疏模型，供增量注册复用。
    let src_colmap = source_project.join("work").join("colmap");
    let mut snapshot_ok = false;
    if info.reconstruction == crate::model::ReshootReconstruction::Incremental {
        let db = src_colmap.join("database.db");
        let images_src = src_colmap.join("images");
        let mut best: Option<(PathBuf, u32)> = None;
        if let Ok(ents) = fs::read_dir(src_colmap.join("sparse")) {
            for ent in ents.flatten() {
                let d = ent.path();
                if d.is_dir() && d.join("cameras.bin").is_file() && d.join("images.bin").is_file() {
                    let n = count_registered(&d.join("images.bin")).unwrap_or(0);
                    if best.as_ref().map(|(_, b)| n > *b).unwrap_or(true) {
                        best = Some((d, n));
                    }
                }
            }
        }
        if db.is_file() && dir_has_image(&images_src) {
            if let Some((model, registered)) = best {
                link_or_copy(&db, &snap.join("base_database.db")).map_err(StageErr::Fail)?;
                link_or_copy_tree(&images_src, &snap.join("base_images")).map_err(StageErr::Fail)?;
                let masks_src = src_colmap.join("masks");
                if masks_src.is_dir() {
                    let _ = link_or_copy_tree(&masks_src, &snap.join("base_masks"));
                }
                link_or_copy_tree(&model, &snap.join("base_model")).map_err(StageErr::Fail)?;
                let cam = single_camera_id(&model)
                    .map(|id| format!("，单相机 id={id}"))
                    .unwrap_or_else(|| "，多相机".into());
                ctx.log(
                    task,
                    "frames",
                    &format!("已冻结原 COLMAP 模型（注册 {} 张{cam}）与数据库", registered),
                );
                snapshot_ok = true;
            }
        }
        if !snapshot_ok {
            ctx.log(
                task,
                "frames",
                "原工程缺少可复用的 COLMAP 数据库/模型/预处理图，自动改为全量重建",
            );
            info.reconstruction = crate::model::ReshootReconstruction::Full;
            info.warm_start = false;
            info.fallback_full = true;
        }
    }

    // 扫描补拍目录并抽新帧。
    let supp = PathBuf::from(&info.supplement_dir);
    let scan = material::scan(&supp).map_err(StageErr::Fail)?;
    let images = scan.images.clone();
    let videos = scan.videos.clone();
    let mut video_info: Vec<VideoInfo> = Vec::new();
    for v in &videos {
        let mut vi = probe_video(ctx, v)?;
        if let Some(actual) = probe_actual_frame_count(ctx, v) {
            vi.total_frames = actual;
        }
        let label = v.file_name().unwrap_or_default().to_string_lossy().to_string();
        ctx.log(
            task,
            "frames",
            &format!(
                "FFprobe 补拍视频 {label}：{}x{}，{:.2} fps，{:.2} s，{} 帧{}",
                vi.width,
                vi.height,
                vi.fps,
                vi.duration,
                vi.total_frames,
                if vi.has_alpha { "，带透明通道" } else { "" }
            ),
        );
        video_info.push(vi);
    }
    let old_alpha = frames_have_alpha(&dst);
    let dataset_alpha =
        old_alpha || images.iter().any(|p| has_alpha_channel(p)) || video_info.iter().any(|v| v.has_alpha);
    if dataset_alpha && !old_alpha {
        ctx.log(
            task,
            "frames",
            "补拍含透明素材：新帧转 PNG，旧帧保留原文件名并在 COLMAP/训练侧补白 mask",
        );
    }

    let plan = Plan::for_task(task);
    let n_img = images.len() as f64;
    for (i, img) in images.iter().enumerate() {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let stem = format!("sup01_img_{:05}", i + 1);
        let src_ext = img
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("jpg")
            .to_ascii_lowercase();
        let alpha = has_alpha_channel(img);
        let keep_ext = if dataset_alpha {
            "png".to_string()
        } else if matches!(src_ext.as_str(), "jpg" | "jpeg" | "png") {
            src_ext.clone()
        } else {
            "jpg".to_string()
        };
        let dst_file = dst.join(format!("{stem}.{keep_ext}"));
        let direct_copy = keep_ext == src_ext
            && src_ext != "webp"
            && !(dataset_alpha && alpha && src_ext != "png");
        if direct_copy {
            fs::copy(img, &dst_file)
                .map_err(|e| StageErr::Fail(format!("复制补拍图 {} 失败：{e}", img.display())))?;
        } else {
            let mut args: Vec<String> = vec![
                "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                "-loglevel".into(), "error".into(),
                "-i".into(), img.display().to_string(),
                "-frames:v".into(), "1".into(),
            ];
            if keep_ext == "jpg" {
                args.extend(["-q:v".into(), "2".into()]);
            } else {
                args.extend([
                    "-pix_fmt".into(),
                    if alpha { "rgba".into() } else { "rgb24".into() },
                ]);
            }
            args.push(dst_file.display().to_string());
            run_ffmpeg(ctx, &args, &format!("补拍图片转码（{}）", img.display()))?;
        }
        if n_img > 5.0 && i % 5 == 0 {
            ctx.set_stage(
                task,
                idx,
                Some(0.1 + 0.35 * ((i as f64 + 1.0) / n_img)),
                Some(format!("整理补拍图片 {}/{}", i + 1, images.len())),
            );
        }
    }

    let v_total = videos.len().max(1) as f64;
    for (vi, video) in videos.iter().enumerate() {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let info_v = &video_info[vi];
        let (target_w, target_h) = match plan.working_limit() {
            Some(limit) => planner::scaled_dimensions(info_v.width, info_v.height, limit),
            None => (info_v.width.max(1), info_v.height.max(1)),
        };
        let frame_plan = planner::plan_video_frames(
            plan.fps,
            plan.rescue_fps,
            info_v.fps,
            info_v.duration,
            info_v.total_frames,
        );
        let selected = &frame_plan.selected;
        if selected.is_empty() {
            return Err(StageErr::Fail(format!("补拍视频没有可抽取的帧：{}", video.display())));
        }
        let expression = selection_expression(selected);
        let script_path = dst.join(format!("supvid{:02}.ffscript", vi + 1));
        let png = dataset_alpha;
        let ext = if png { "png" } else { "jpg" };
        let prefix = format!("sup01_vid{:02}_", vi + 1);
        let pattern = dst.join(format!("{prefix}%06d.{ext}"));
        let mut spec = Spec::new(&ctx.engines.ffmpeg).args([
            "-y", "-hide_banner", "-nostdin", "-nostats", "-i",
        ]);
        spec = spec.arg(video.display().to_string());
        if info_v.has_alpha {
            let script = format!(
                "[0:v:0]select='{expression}',setpts=N/TB,scale={target_w}:{target_h}:flags=lanczos,format=rgba[out]"
            );
            fs::write(&script_path, &script)
                .map_err(|e| StageErr::Fail(format!("写补拍 FFmpeg 脚本失败：{e}")))?;
            spec = spec
                .arg("-/filter_complex")
                .arg(script_path.display().to_string())
                .arg("-map").arg("[out]")
                .arg("-pix_fmt").arg("rgba");
        } else {
            let scale_and_pix = if png {
                format!("scale={target_w}:{target_h}:flags=lanczos,format=rgb24")
            } else {
                format!("scale={target_w}:{target_h}:flags=lanczos")
            };
            let script = format!("select='{expression}',setpts=N/TB,{scale_and_pix}");
            fs::write(&script_path, &script)
                .map_err(|e| StageErr::Fail(format!("写补拍 FFmpeg 脚本失败：{e}")))?;
            spec = spec
                .arg("-map").arg("0:v:0")
                .arg("-/filter:v")
                .arg(script_path.display().to_string());
            if !png {
                spec = spec.arg("-q:v").arg("2");
            }
        }
        let spec = spec
            .arg("-fps_mode").arg("passthrough")
            .arg("-progress").arg("pipe:1")
            .arg(pattern.display().to_string())
            .env("AV_LOG_FORCE_NOCOLOR", "1");
        let label = video.file_name().unwrap_or_default().to_string_lossy().to_string();
        ctx.log(
            task,
            "frames",
            &format!(
                "补拍抽帧：{label}（目标 {:.2} fps / 补帧池 {:.2} fps，工作尺寸 {}x{}，命中 {} 帧）",
                frame_plan.initial_fps,
                frame_plan.rescue_fps,
                target_w,
                target_h,
                selected.len()
            ),
        );
        let base = 0.45 + 0.45 * (vi as f64 / v_total);
        let mut last_report = 0u32;
        let res = runner::run(&spec, &ctx.cancel, |line| {
            if let Some(v) = line
                .strip_prefix("frame=")
                .and_then(|s| s.trim().split_whitespace().next())
                .and_then(|s| s.parse::<u32>().ok())
            {
                if v >= last_report + 10 {
                    last_report = v;
                    ctx.set_stage(
                        task,
                        idx,
                        Some(base),
                        Some(format!("补拍抽帧 {label}：已 {v} 帧")),
                    );
                }
            }
        });
        let _ = fs::remove_file(&script_path);
        match res {
            Ok(o) if o.cancelled => return Err(StageErr::Cancel),
            Ok(o) if o.code != 0 => {
                return Err(died(ctx, task, "frames", &format!("补拍 FFmpeg 抽帧失败（{label}）"), &o));
            }
            Ok(_) => {}
            Err(e) => return Err(StageErr::Fail(e)),
        }
        let mut emitted: Vec<PathBuf> = fs::read_dir(&dst)
            .map_err(|e| StageErr::Fail(format!("读补拍抽帧目录失败：{e}")))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.starts_with(&prefix)
                    && name.ends_with(&format!(".{ext}"))
                    && name.len() == prefix.len() + 6 + 1 + ext.len()
            })
            .collect();
        emitted.sort();
        if emitted.len() != selected.len() {
            return Err(StageErr::Fail(format!(
                "补拍 FFmpeg 抽帧数量不一致：计划 {} 帧，实际写出 {} 帧（{}）",
                selected.len(), emitted.len(), label
            )));
        }
        for (temp, source_index) in emitted.iter().zip(selected.iter()) {
            let target = dst.join(format!("{prefix}{source_index:010}.{ext}"));
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
            fs::rename(temp, &target)
                .map_err(|e| StageErr::Fail(format!("按源帧索引重命名补拍抽帧失败：{e}")))?;
        }
    }

    let total = count_frames(&dst);
    let new_count = total.saturating_sub(old_names.len() as u32);
    if new_count == 0 {
        return Err(StageErr::Fail("补拍素材没有抽出任何新帧".into()));
    }
    info.frames_imported = true;
    task.reshoot = Some(info);
    task.stats.frames = total;
    let msg = format!("共 {total} 帧（原 {} + 补拍 {new_count}）", old_names.len());
    ctx.log(task, "frames", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

fn stage_frames(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let plan = Plan::for_task(task);
    let dir = frames_dir(task);
    if let Some(info) = task.reshoot.clone() {
        if !info.frames_imported {
            return import_reshoot_frames(ctx, task, idx);
        }
    }
    fs::create_dir_all(&dir).map_err(|e| StageErr::Fail(format!("建 frames 目录失败：{e}")))?;

    let src = PathBuf::from(&task.source_dir);
    let scan = material::scan(&src).map_err(|e| StageErr::Fail(e))?;
    let images = scan.images.clone();
    let videos = scan.videos.clone();

    // 先用 FFprobe 读所有视频参数，同时确定整套素材是否含透明通道：
    // 含透明素材时统一用 PNG（无损保留 alpha / mask），不透明素材才用 JPEG。
    let mut video_info: Vec<VideoInfo> = Vec::new();
    for video in &videos {
        let mut info = probe_video(ctx, video)?;
        if let Some(actual) = probe_actual_frame_count(ctx, video) {
            info.total_frames = actual;
        }
        let label = video
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        ctx.log(
            task,
            "frames",
            &format!(
                "FFprobe {label}：{}x{}，{:.2} fps，{:.2} s，{} 帧{}",
                info.width,
                info.height,
                info.fps,
                info.duration,
                info.total_frames,
                if info.has_alpha {
                    "，带透明通道"
                } else {
                    ""
                }
            ),
        );
        video_info.push(info);
    }

    // 全景判定（OOOSplat）：仅支持单段、已拼接、单目、完整 360×180 的 2:1 ERP MP4。
    let single_video_input =
        videos.len() == 1 && images.is_empty() && scan.clouds.is_empty();
    if task.video_projection == crate::panorama::VideoProjection::Equirectangular
        && !single_video_input
    {
        return Err(StageErr::Fail(
            "全景模式目前只支持单个全景视频文件（素材目录不能再混入图片、点云或多段视频）".into(),
        ));
    }
    let mut pano: Option<crate::panorama::PanoramaConfig> = None;
    if let Some(info) = video_info.first() {
        let only_video = single_video_input && videos.len() == 1;
        let wants_pano = match task.video_projection {
            crate::panorama::VideoProjection::Perspective => false,
            crate::panorama::VideoProjection::Equirectangular => {
                crate::panorama::resolve(task.video_projection, &info.projection)
                    .map_err(StageErr::Fail)?
            }
            crate::panorama::VideoProjection::Auto if only_video => {
                // 自动模式下只有 2:1 但没元数据时必须让用户明确选择，不能猜。
                crate::panorama::resolve(task.video_projection, &info.projection)
                    .map_err(StageErr::Fail)?
            }
            crate::panorama::VideoProjection::Auto => false,
        };
        if wants_pano {
            if !only_video || info.has_alpha {
                return Err(StageErr::Fail(if info.has_alpha {
                    "全景视频暂不支持带透明通道的素材".into()
                } else {
                    "全景模式目前只支持单个全景视频文件（素材目录不能再混入图片、点云或多段视频）"
                        .into()
                }));
            }
            let cfg = crate::panorama::PanoramaConfig::from_quality(task.quality, info.width)
                .map_err(StageErr::Fail)?;
            let label = videos[0]
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            ctx.log(
                task,
                "frames",
                &format!(
                    "全景视频输入：{label}（源 {}×{} ERP → SfM {}×{}，训练展开 6 面 {}×{} / {:.0}° FOV）",
                    info.width,
                    info.height,
                    cfg.sfm_width,
                    cfg.sfm_height,
                    cfg.face_size,
                    cfg.face_size,
                    cfg.field_of_view_degrees
                ),
            );
            task.video_projection = crate::panorama::VideoProjection::Equirectangular;
            task.panorama = Some(cfg.clone());
            let colmap_base = work(task).join("colmap");
            fs::create_dir_all(&colmap_base).map_err(|e| StageErr::Fail(e.to_string()))?;
            fs::write(
                colmap_base.join("panorama-camera.json"),
                serde_json::to_vec_pretty(&cfg).map_err(|e| StageErr::Fail(e.to_string()))?,
            )
            .map_err(|e| StageErr::Fail(format!("写全景相机参数失败：{e}")))?;
            pano = Some(cfg);
        } else if task.video_projection
            != crate::panorama::VideoProjection::Perspective
        {
            task.video_projection = crate::panorama::VideoProjection::Perspective;
        }
    }

    let existing = count_frames(&dir);
    let existing_size_ok = pano.as_ref().is_none_or(|p| {
        fs::read_dir(&dir)
            .ok()
            .and_then(|it| {
                it.flatten()
                    .map(|e| e.path())
                    .find(|p| p.is_file() && is_image_ext(p))
                    .and_then(|p| image_dimensions(&p))
            })
            .is_some_and(|(w, h)| w == p.sfm_width && h == p.sfm_height)
    });
    if existing >= 8 && existing_size_ok {
        task.stats.frames = existing;
        let msg = format!("复用已有 {existing} 帧");
        ctx.log(task, "frames", &msg);
        ctx.set_stage(task, idx, Some(1.0), Some(msg));
        return Ok(());
    }
    if existing > 0 {
        // 半截的帧目录或尺寸不匹配的旧全景帧会让位姿解算错乱，先清掉
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let _ = fs::remove_file(e.path());
        }
    }

    let dataset_alpha =
        images.iter().any(|p| has_alpha_channel(p)) || video_info.iter().any(|v| v.has_alpha);
    if dataset_alpha {
        ctx.log(
            task,
            "frames",
            "检测到透明素材：保留 RGBA / Mask 供训练，不再把透明底合成白底喂给模型",
        );
    }

    // 图片：复制或统一转 PNG / JPEG
    let n_img = images.len() as f64;
    for (i, img) in images.iter().enumerate() {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let stem = format!("img_{:05}", i + 1);
        let src_ext = img
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("jpg")
            .to_ascii_lowercase();
        let alpha = has_alpha_channel(img);
        let keep_ext = if dataset_alpha {
            "png".to_string()
        } else if matches!(src_ext.as_str(), "jpg" | "jpeg" | "png") {
            src_ext.clone()
        } else {
            "jpg".to_string()
        };
        let dst = dir.join(format!("{stem}.{keep_ext}"));
        let direct_copy = keep_ext == src_ext
            && src_ext != "webp"
            && !(dataset_alpha && alpha && src_ext != "png");
        if direct_copy {
            fs::copy(img, &dst)
                .map_err(|e| StageErr::Fail(format!("复制 {} 失败：{e}", img.display())))?;
        } else {
            let mut args: Vec<String> = vec![
                "-y".into(),
                "-hide_banner".into(),
                "-nostdin".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                img.display().to_string(),
                "-frames:v".into(),
                "1".into(),
            ];
            if keep_ext == "jpg" {
                args.extend(["-q:v".into(), "2".into()]);
            } else {
                args.extend([
                    "-pix_fmt".into(),
                    if alpha { "rgba".into() } else { "rgb24".into() },
                ]);
            }
            args.push(dst.display().to_string());
            run_ffmpeg(ctx, &args, &format!("图片转码（{}）", img.display()))?;
        }
        if n_img > 5.0 && i % 5 == 0 {
            let p = 0.05 + 0.55 * ((i as f64 + 1.0) / n_img);
            ctx.set_stage(
                task,
                idx,
                Some(p),
                Some(format!("整理图片 {}/{}", i + 1, images.len())),
            );
        }
    }

    // 视频：FFprobe 已经给出 fps / 时长，按 OOOSplat 规则取采样率（6/8/12 fps，
    // 保底 30 帧，且不超过源 fps），再由 FFmpeg 抽帧。
    let v_total = videos.len().max(1) as f64;
    for (vi, video) in videos.iter().enumerate() {
        if ctx.cancelled() {
            return Err(StageErr::Cancel);
        }
        let info = &video_info[vi];
        // OOOSplat Quality v2：先按 6/8/12 fps（保底 30 帧、补帧池 9/12/15 fps）算出
        // 精确源帧索引，再用 select 表达式让 FFmpeg 逐帧直取；视频按工作长边等比缩放。
        let (target_w, target_h) = if let Some(p) = &pano {
            (p.sfm_width, p.sfm_height)
        } else {
            match plan.working_limit() {
                Some(limit) => planner::scaled_dimensions(info.width, info.height, limit),
                None => (info.width.max(1), info.height.max(1)),
            }
        };
        let frame_plan = planner::plan_video_frames(
            plan.fps,
            plan.rescue_fps,
            info.fps,
            info.duration,
            info.total_frames,
        );
        let selected = &frame_plan.selected;
        if selected.is_empty() {
            return Err(StageErr::Fail(format!(
                "视频没有可抽取的帧：{}",
                video.display()
            )));
        }
        let expression = selection_expression(selected);
        let script_path = dir.join(format!("vid{:02}.ffscript", vi + 1));
        let png = dataset_alpha;
        let ext = if png { "png" } else { "jpg" };
        let prefix = format!("vid{:02}_", vi + 1);
        let pattern = dir.join(format!("{prefix}%06d.{ext}"));
        let mut spec = Spec::new(&ctx.engines.ffmpeg).args([
            "-y",
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-i",
        ]);
        spec = spec.arg(video.display().to_string());
        if info.has_alpha {
            let script = format!(
                "[0:v:0]select='{expression}',setpts=N/TB,scale={target_w}:{target_h}:flags=lanczos,format=rgba[out]"
            );
            fs::write(&script_path, &script)
                .map_err(|e| StageErr::Fail(format!("写 FFmpeg 抽帧脚本失败：{e}")))?;
            spec = spec
                .arg("-/filter_complex")
                .arg(script_path.display().to_string())
                .arg("-map")
                .arg("[out]")
                .arg("-pix_fmt")
                .arg("rgba");
        } else {
            let scale_and_pix = if png {
                format!("scale={target_w}:{target_h}:flags=lanczos,format=rgb24")
            } else {
                format!("scale={target_w}:{target_h}:flags=lanczos")
            };
            let script = format!("select='{expression}',setpts=N/TB,{scale_and_pix}");
            fs::write(&script_path, &script)
                .map_err(|e| StageErr::Fail(format!("写 FFmpeg 抽帧脚本失败：{e}")))?;
            spec = spec
                .arg("-map")
                .arg("0:v:0")
                // FFmpeg 7+ 移除了 -filter_script:v，脚本文件改用 -/filter:v
                .arg("-/filter:v")
                .arg(script_path.display().to_string());
            if !png {
                spec = spec.arg("-q:v").arg("2");
            }
        }
        let spec = spec
            .arg("-fps_mode")
            .arg("passthrough")
            .arg("-progress")
            .arg("pipe:1")
            .arg(pattern.display().to_string())
            .env("AV_LOG_FORCE_NOCOLOR", "1");

        let base = 0.6 + 0.4 * (vi as f64 / v_total);
        let mut last_report = 0u32;
        let label = video
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        ctx.log(
            task,
            "frames",
            &format!(
                "抽帧：{label}（OOOSplat Quality v2：目标 {:.2} fps / 补帧池 {:.2} fps，{} {}x{}，命中 {} 帧）",
                frame_plan.initial_fps,
                frame_plan.rescue_fps,
                if pano.is_some() { "全景 ERP 尺寸" } else { "工作尺寸" },
                target_w,
                target_h,
                selected.len()
            ),
        );

        let res = runner::run(&spec, &ctx.cancel, |line| {
            if line.starts_with("frame=") {
                if let Some(v) = line
                    .trim_start_matches("frame=")
                    .trim()
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    if v >= last_report + 10 {
                        last_report = v;
                        ctx.set_stage(
                            task,
                            idx,
                            Some(base),
                            Some(format!("抽帧 {label}：已 {v} 帧")),
                        );
                    }
                }
            }
        });
        let _ = fs::remove_file(&script_path);

        match res {
            Ok(o) if o.cancelled => return Err(StageErr::Cancel),
            Ok(o) if o.code != 0 => {
                return Err(died(
                    ctx,
                    task,
                    "frames",
                    &format!("ffmpeg 抽帧失败（{label}）"),
                    &o,
                ));
            }
            Ok(_) => {}
            Err(e) => return Err(StageErr::Fail(e)),
        }

        // FFmpeg 按输出顺序写 %06d；OOOSplat 校验命中帧数后按源帧索引重命名为
        // `vidXX_0000000123.png`，后续 COLMAP / 数据集目录就按这个顺序。
        let mut emitted: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|e| StageErr::Fail(format!("读抽帧目录失败：{e}")))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.starts_with(&prefix)
                    && name.ends_with(&format!(".{ext}"))
                    && name.len() == prefix.len() + 6 + 1 + ext.len()
            })
            .collect();
        emitted.sort();
        if emitted.len() != selected.len() {
            return Err(StageErr::Fail(format!(
                "FFmpeg 抽帧数量不一致：计划 {} 帧，实际写出 {} 帧（{}）",
                selected.len(),
                emitted.len(),
                label
            )));
        }
        for (temp, source_index) in emitted.iter().zip(selected.iter()) {
            let dst = dir.join(format!("{prefix}{source_index:010}.{ext}"));
            if dst.exists() {
                let _ = fs::remove_file(&dst);
            }
            fs::rename(temp, &dst).map_err(|e| {
                StageErr::Fail(format!("按源帧索引重命名抽帧失败：{e}"))
            })?;
        }
    }

    let frames = count_frames(&dir);
    task.stats.frames = frames;
    if frames == 0 {
        return Err(StageErr::Fail("抽帧结果为空".into()));
    }
    let msg = format!("共 {frames} 帧");
    ctx.log(task, "frames", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

/// 透明补拍但原工程是不透明素材时，旧图没有 mask；生成全白 mask（训练 alpha=255）。
fn ensure_white_masks_for_images(
    ctx: &Ctx,
    _task: &Task,
    images_dir: &Path,
    masks_dir: &Path,
) -> StageResult {
    fs::create_dir_all(masks_dir).map_err(|e| StageErr::Fail(format!("建 masks 失败：{e}")))?;
    for ent in fs::read_dir(images_dir)
        .map_err(|e| StageErr::Fail(format!("读 {} 失败：{e}", images_dir.display())))?
        .flatten()
    {
        let img = ent.path();
        if !img.is_file() || !is_image_ext(&img) {
            continue;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        let mask = masks_dir.join(format!("{name}.png"));
        if mask.is_file() {
            continue;
        }
        let args = vec![
            "-y".into(), "-hide_banner".into(), "-nostdin".into(),
            "-loglevel".into(), "error".into(),
            "-i".into(), img.display().to_string(),
            "-vf".into(), "format=gray,lut=y=255".into(),
            "-frames:v".into(), "1".into(),
            mask.display().to_string(),
        ];
        run_ffmpeg(ctx, &args, &format!("补白 Mask（{name}）"))?;
    }
    Ok(())
}

/// 增量补拍 COLMAP：复用原数据库与原稀疏模型，只给补拍新帧提特征 + 词袋跨新旧匹配，
/// 再用 `--input_path 原模型 --Mapper.fix_existing_frames 1` 把新帧注册进原坐标系。
/// 返回 true = 增量成功；false = 需要自动退回全量重建。
#[allow(clippy::too_many_arguments)]
fn stage_colmap_incremental(
    ctx: &Ctx,
    task: &mut Task,
    idx: usize,
    plan: &Plan,
    base: &Path,
    db: &Path,
    sparse: &Path,
    undist: &Path,
    frames: &Path,
) -> Result<bool, StageErr> {
    let snap = reshoot_dir(task);
    let base_db = snap.join("base_database.db");
    let base_images = snap.join("base_images");
    let base_masks = snap.join("base_masks");
    let base_model = snap.join("base_model");
    if !base_db.is_file()
        || !base_model.join("cameras.bin").is_file()
        || !base_model.join("images.bin").is_file()
        || !dir_has_image(&base_images)
    {
        ctx.log(task, "colmap", "补齐快照不完整，改为全量重建");
        return Ok(false);
    }

    // 新帧：抽帧阶段统一以 sup 开头的补拍帧。
    let mut all_frames: Vec<PathBuf> = fs::read_dir(frames)
        .map_err(|e| StageErr::Fail(format!("读 frames 失败：{e}")))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_image_ext(p))
        .collect();
    all_frames.sort();
    let new_frames: Vec<PathBuf> = all_frames
        .iter()
        .filter(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.starts_with("sup"))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if new_frames.is_empty() {
        ctx.log(task, "colmap", "没有补拍新帧，改为全量重建");
        return Ok(false);
    }

    // 还原工作目录：原预处理图 + mask + 原数据库，再追加新帧预处理。
    let _ = fs::remove_dir_all(sparse);
    let _ = fs::remove_dir_all(undist);
    let _ = fs::remove_dir_all(base.join("images"));
    let _ = fs::remove_dir_all(base.join("masks"));
    let prep = base.join("images");
    let masks = base.join("masks");
    link_or_copy_tree(&base_images, &prep).map_err(StageErr::Fail)?;
    if base_masks.is_dir() && dir_has_image(&base_masks) {
        let _ = link_or_copy_tree(&base_masks, &masks);
    }
    link_or_copy(&base_db, db).map_err(StageErr::Fail)?;

    let has_alpha = frames_have_alpha(frames);
    if has_alpha {
        ensure_white_masks_for_images(ctx, task, &prep, &masks)?;
    }
    ctx.log(
        task,
        "colmap",
        &format!(
            "增量补拍：复用原数据库/模型，预处理 {} 张新帧{}",
            new_frames.len(),
            if has_alpha { "（含透明 mask）" } else { "" }
        ),
    );
    prepare_colmap_subset(ctx, task, plan, &new_frames, &prep, &masks, has_alpha)?;

    // 新帧在 COLMAP 里的相对文件名（prepare 后扩展名可能是 png / jpg）。
    let mut new_names: Vec<String> = Vec::new();
    for f in &new_frames {
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("img");
        let name = format!("{stem}.{}", if has_alpha { "png" } else { "jpg" });
        new_names.push(name);
    }

    let colmap = |args: Vec<String>| {
        let mut path = ctx.engines.colmap_dir.display().to_string();
        if let Ok(existing) = std::env::var("PATH") {
            path = format!("{};{existing}", ctx.engines.colmap_dir.join("bin").display());
        }
        let mut spec = Spec::new(&ctx.engines.colmap_exe);
        for a in args {
            spec = spec.arg(a);
        }
        spec.env("PATH", path).env(
            "QT_PLUGIN_PATH",
            ctx.engines.colmap_dir.join("plugins").display().to_string(),
        )
    };
    let gpu = planner::gpu_info();
    let sfm_gpu = gpu.nvidia_count > 0;
    let gpu_flags = |cmd: &mut Vec<String>, prefix: &str| {
        cmd.extend([
            format!("--{prefix}FeatureMatching.use_gpu"),
            if sfm_gpu { "1" } else { "0" }.into(),
        ]);
        if sfm_gpu {
            cmd.extend([format!("--{prefix}FeatureMatching.gpu_index"), "0".into()]);
        }
    };

    // 1) 只给新帧提特征：同一套相机 → 复用旧 camera_id；否则每张图各自估计内参。
    let new_list = base.join("new-images.txt");
    write_lines(&new_list, &new_names)?;
    let mut args = vec![
        "feature_extractor".to_string(),
        "--database_path".into(),
        db.display().to_string(),
        "--image_path".into(),
        prep.display().to_string(),
        "--image_list_path".into(),
        new_list.display().to_string(),
        "--ImageReader.camera_model".into(),
        "SIMPLE_RADIAL".into(),
        "--FeatureExtraction.use_gpu".into(),
        if sfm_gpu { "1" } else { "0" }.into(),
    ];
    if sfm_gpu {
        args.extend(["--FeatureExtraction.gpu_index".into(), "0".into()]);
    }
    let reuse_cam = if task.reshoot.as_ref().map(|r| r.camera_same).unwrap_or(false) {
        single_camera_id(&base_model)
    } else {
        None
    };
    if let Some(cid) = reuse_cam {
        args.extend([
            "--ImageReader.existing_camera_id".into(),
            cid.to_string(),
        ]);
        ctx.log(task, "colmap", &format!("① 提补拍特征（复用原相机 id={cid}）"));
    } else {
        args.extend(["--ImageReader.single_camera_per_image".into(), "1".into()]);
        if task.reshoot.as_ref().map(|r| r.camera_same).unwrap_or(false) {
            ctx.log(task, "colmap", "① 提补拍特征（原模型多相机，新图各自建相机）");
        } else {
            ctx.log(task, "colmap", "① 提补拍特征（新图各自建相机）");
        }
    }
    args.extend([
        "--FeatureExtraction.max_image_size".into(),
        plan.sfm_max_image_size.to_string(),
        "--SiftExtraction.max_num_features".into(),
        plan.max_features.to_string(),
    ]);
    if has_alpha {
        args.extend([
            "--ImageReader.mask_path".into(),
            masks.display().to_string(),
        ]);
    }
    ctx.set_stage(task, idx, Some(0.15), Some("提补拍特征".into()));
    let res = runner::run(&colmap(args), &ctx.cancel, |line| {
        if let Some((a, b)) = parse_ratio(line) {
            let p = 0.10 + 0.15 * (a / b);
            ctx.set_stage(
                task,
                idx,
                Some(p),
                Some(format!("提补拍特征 {}/{}", a as u32, b as u32)),
            );
        }
    });
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            ctx.log(
                task,
                "colmap",
                &format!("增量提特征失败（退出码 {}），自动退回全量重建", o.code),
            );
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // 2) 词袋匹配：查询列表 = 新帧，数据库 = 旧帧 + 新帧，产生新旧跨集合匹配。
    let vocab = find_vocab_tree(ctx);
    let mut args = if let Some(tree) = &vocab {
        let mut v = vec![
            "vocab_tree_matcher".to_string(),
            "--database_path".into(),
            db.display().to_string(),
        ];
        gpu_flags(&mut v, "");
        v.extend([
            "--VocabTreeMatching.vocab_tree_path".into(),
            tree.display().to_string(),
            "--VocabTreeMatching.match_list_path".into(),
            new_list.display().to_string(),
            "--VocabTreeMatching.num_images".into(),
            "30".into(),
        ]);
        ctx.log(
            task,
            "colmap",
            "② 补拍词袋匹配（新帧对全库检索 30 个候选，建立新旧联系）",
        );
        v
    } else {
        ctx.log(task, "colmap", "② 补拍匹配（未找到词袋树，退回全库全对匹配）");
        let mut v = vec![
            "exhaustive_matcher".to_string(),
            "--database_path".into(),
            db.display().to_string(),
        ];
        gpu_flags(&mut v, "");
        v
    };
    ctx.set_stage(task, idx, Some(0.35), Some("补拍匹配".into()));
    let res = runner::run(&colmap(std::mem::take(&mut args)), &ctx.cancel, |line| {
        if let Some((a, b)) = parse_ratio(line) {
            let p = 0.30 + 0.20 * (a / b);
            ctx.set_stage(
                task,
                idx,
                Some(p),
                Some(format!("补拍匹配 {}/{}", a as u32, b as u32)),
            );
        }
    });
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            ctx.log(
                task,
                "colmap",
                &format!("增量匹配失败（退出码 {}），自动退回全量重建", o.code),
            );
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // 3) 增量 mapper：旧模型作为 input，固定旧帧位姿/内参，只注册新帧。
    let old_names: Vec<String> = colmap_registered_images(&base_model)
        .map(|v| v.into_iter().map(|(_, n, _)| n).collect())
        .unwrap_or_default();
    let mut mapper_names = old_names;
    mapper_names.extend(new_names.iter().cloned());
    let mapper_list = base.join("mapper-images.txt");
    write_lines(&mapper_list, &mapper_names)?;
    fs::create_dir_all(sparse).map_err(|e| StageErr::Fail(e.to_string()))?;
    let allow_two_view_tracks = plan.allow_two_view_tracks && has_alpha;
    let mut args = vec![
        "mapper".to_string(),
        "--database_path".into(),
        db.display().to_string(),
        "--image_path".into(),
        prep.display().to_string(),
        "--input_path".into(),
        base_model.display().to_string(),
        "--output_path".into(),
        sparse.display().to_string(),
        "--Mapper.image_list_path".into(),
        mapper_list.display().to_string(),
        "--Mapper.fix_existing_frames".into(),
        "1".into(),
        "--Mapper.ba_refine_focal_length".into(),
        "0".into(),
        "--Mapper.ba_refine_principal_point".into(),
        "0".into(),
        "--Mapper.ba_refine_extra_params".into(),
        "0".into(),
        "--Mapper.ba_global_frames_ratio".into(),
        "1.30".into(),
        "--Mapper.ba_global_points_ratio".into(),
        "1.30".into(),
    ];
    if allow_two_view_tracks {
        args.extend(["--Mapper.tri_ignore_two_view_tracks".into(), "0".into()]);
    }
    ctx.log(task, "colmap", "③ 增量注册补拍帧（固定旧位姿与内参）");
    let total_all = mapper_names.len().max(1) as f64;
    let mut registered = 0u32;
    let res = runner::run(&colmap(args), &ctx.cancel, |line| {
        if line.contains("Registering image") {
            registered += 1;
            let p = (0.55 + 0.25 * (registered as f64 / total_all)).min(0.80);
            ctx.set_stage(task, idx, Some(p), Some(format!("增量注册 {registered} 张")));
        }
    });
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            ctx.log(
                task,
                "colmap",
                &format!("增量 mapper 失败（退出码 {}），自动退回全量重建", o.code),
            );
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    let Some((best_model, best_n)) = largest_sparse_model(sparse) else {
        ctx.log(task, "colmap", "增量 mapper 没产出模型，自动退回全量重建");
        return Ok(false);
    };
    let new_set: std::collections::HashSet<&str> = new_names.iter().map(|s| s.as_str()).collect();
    let new_registered = colmap_registered_images(&best_model)
        .map(|v| {
            v.into_iter()
                .filter(|(_, n, _)| new_set.contains(n.as_str()))
                .count()
        })
        .unwrap_or(0);
    if best_n < 3 || new_registered == 0 {
        ctx.log(
            task,
            "colmap",
            &format!(
                "增量注册结果不够（总注册 {} 张，新补拍注册 {} / {}），自动退回全量重建",
                best_n,
                new_registered,
                new_names.len()
            ),
        );
        return Ok(false);
    }
    ctx.log(
        task,
        "colmap",
        &format!(
            "增量主模型：注册 {} 张（新补拍 {}/{}）",
            best_n,
            new_registered,
            new_names.len()
        ),
    );

    // 4) 全量去畸变（旧+新一起），透明素材走 RGBA + mask 合成，与全量流程一致。
    let args = vec![
        "image_undistorter".to_string(),
        "--image_path".into(),
        prep.display().to_string(),
        "--input_path".into(),
        best_model.display().to_string(),
        "--output_path".into(),
        undist.display().to_string(),
        "--output_type".into(),
        "COLMAP".into(),
        "--copy_policy".into(),
        "copy".into(),
        "--max_scale".into(),
        "1".into(),
        "--max_image_size".into(),
        plan.undistort_long_side().to_string(),
    ];
    ctx.log(task, "colmap", "④ 去畸变（旧帧 + 补拍帧）");
    ctx.set_stage(task, idx, Some(0.86), Some("去畸变".into()));
    match runner::run(&colmap(args), &ctx.cancel, |_| {}) {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            ctx.log(
                task,
                "colmap",
                &format!("增量去畸变失败（退出码 {}），自动退回全量重建", o.code),
            );
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }
    let undist_sparse = undist.join("sparse");
    let undist_sparse0 = undist_sparse.join("0");
    if !undist_sparse0.join("cameras.bin").is_file() && undist_sparse.join("cameras.bin").is_file() {
        fs::create_dir_all(&undist_sparse0).map_err(|e| StageErr::Fail(e.to_string()))?;
        for ent in fs::read_dir(&undist_sparse)
            .map_err(|e| StageErr::Fail(e.to_string()))?
            .flatten()
        {
            let path = ent.path();
            if path.is_file() {
                let target = undist_sparse0.join(ent.file_name());
                fs::rename(&path, &target)
                    .or_else(|_| fs::copy(&path, &target).map(|_| ()))
                    .map_err(|e| StageErr::Fail(e.to_string()))?;
            }
        }
    }

    if has_alpha {
        let undist_orig = base.join("undist_orig");
        let undist_mask = base.join("undist_mask");
        let orig_src = base.join("orig_src");
        let mask_src = base.join("mask_src");
        let _ = fs::remove_dir_all(&undist_orig);
        let _ = fs::remove_dir_all(&undist_mask);
        let _ = fs::remove_dir_all(&orig_src);
        let _ = fs::remove_dir_all(&mask_src);
        fs::create_dir_all(&orig_src).map_err(|e| StageErr::Fail(e.to_string()))?;
        fs::create_dir_all(&mask_src).map_err(|e| StageErr::Fail(e.to_string()))?;
        for ent in fs::read_dir(frames)
            .map_err(|e| StageErr::Fail(format!("读 frames 失败：{e}")))?
            .flatten()
        {
            let path = ent.path();
            if !path.is_file() || !is_image_ext(&path) {
                continue;
            }
            let name = ent.file_name();
            let name_txt = name.to_string_lossy().to_string();
            let rgb_dst = orig_src.join(&name);
            let orig_vf = if plan.long_side > 0 {
                format!("scale='min({},iw)':-2,format=rgb24", plan.long_side)
            } else {
                "format=rgb24".to_string()
            };
            let args = vec![
                "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                "-loglevel".into(), "error".into(),
                "-i".into(), path.display().to_string(),
                "-vf".into(), orig_vf,
                "-frames:v".into(), "1".into(),
                rgb_dst.display().to_string(),
            ];
            run_ffmpeg(ctx, &args, &format!("准备原始 RGB（{name_txt}）"))?;
            let mask = masks.join(format!("{name_txt}.png"));
            if mask.is_file() {
                let mask_dst = mask_src.join(&name);
                let args = vec![
                    "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                    "-loglevel".into(), "error".into(),
                    "-i".into(), mask.display().to_string(),
                    "-vf".into(), "format=rgb24".into(),
                    "-frames:v".into(), "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("准备 Mask RGB（{name_txt}）"))?;
            }
        }
        let undistort = |image_path: &Path, output: &Path, label: &str| -> StageResult {
            let args = vec![
                "image_undistorter".to_string(),
                "--image_path".into(),
                image_path.display().to_string(),
                "--input_path".into(),
                best_model.display().to_string(),
                "--output_path".into(),
                output.display().to_string(),
                "--output_type".into(),
                "COLMAP".into(),
                "--copy_policy".into(),
                "copy".into(),
                "--max_scale".into(),
                "1".into(),
                "--max_image_size".into(),
                plan.undistort_long_side().to_string(),
            ];
            let _ = fs::remove_dir_all(output);
            match runner::run(&colmap(args), &ctx.cancel, |_| {}) {
                Ok(o) if o.cancelled => Err(StageErr::Cancel),
                Ok(o) if o.code != 0 => Err(died(ctx, task, "colmap", label, &o)),
                Ok(_) => Ok(()),
                Err(e) => Err(StageErr::Fail(e)),
            }
        };
        ctx.log(task, "colmap", "④ 去畸变（透明素材：同步去畸变原图与 Mask）");
        undistort(&orig_src, &undist_orig, "COLMAP 原始画面去畸变失败")?;
        undistort(&mask_src, &undist_mask, "COLMAP Mask 去畸变失败")?;
        let final_imgs = undist.join("images");
        let orig_imgs = undist_orig.join("images");
        let mask_imgs = undist_mask.join("images");
        let names: Vec<String> = fs::read_dir(&final_imgs)
            .map_err(|e| StageErr::Fail(format!("读去畸变图片失败：{e}")))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        for name in names {
            let rgb = orig_imgs.join(&name);
            let mask = mask_imgs.join(&name);
            let out = final_imgs.join(&name);
            if !rgb.is_file() || !mask.is_file() {
                continue;
            }
            let tmp = final_imgs.join(format!("{name}.tmp.png"));
            let args = vec![
                "-y".into(), "-hide_banner".into(), "-nostdin".into(),
                "-loglevel".into(), "error".into(),
                "-i".into(), rgb.display().to_string(),
                "-i".into(), mask.display().to_string(),
                "-filter_complex".into(),
                "[0:v]format=rgb24[rgb];[1:v]format=gray[m];[rgb][m]alphamerge,format=rgba[out]".into(),
                "-map".into(), "[out]".into(),
                "-frames:v".into(), "1".into(),
                tmp.display().to_string(),
            ];
            run_ffmpeg(ctx, &args, &format!("合成训练 RGBA（{name}）"))?;
            let _ = fs::remove_file(&out);
            fs::rename(&tmp, &out).map_err(|e| StageErr::Fail(e.to_string()))?;
        }
        let _ = fs::remove_dir_all(&undist_orig);
        let _ = fs::remove_dir_all(&undist_mask);
        let _ = fs::remove_dir_all(&orig_src);
        let _ = fs::remove_dir_all(&mask_src);
        ctx.log(task, "colmap", "训练图已恢复为 RGBA（背景透明，由训练 loss 屏蔽）");
    }

    let reg = count_registered(&undist.join("sparse").join("0").join("images.bin"));
    if reg.unwrap_or(0) < 3 {
        ctx.log(task, "colmap", "增量去畸变后有效位姿不足 3 张，自动退回全量重建");
        return Ok(false);
    }
    task.metrics.registered = reg;
    let msg = format!("增量注册 {} 张（新补拍 {} 张）", reg.unwrap_or(0), new_registered);
    ctx.log(task, "colmap", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(true)
}

/// OOOSplat Bridge Backfill（自动补帧）：视频任务初始 COLMAP 注册率 < 80% 时，
/// 在补帧池（rescue_count 那组源帧）里按「内部缺口优先、同缺口取中点」挑出
/// min(补帧池 - 已抽帧数, T - 已抽帧数) 张额外源帧，只给新帧提特征、只做新增帧
/// 与前后 2 个邻居的局部匹配，再以初始模型为 input 做一次增量 mapper。
/// 失败/注册数变少时回滚新增帧并保留初始模型继续后面流程。
fn video_source_index_from_name(name: &str) -> Option<u64> {
    let stem = Path::new(name).file_stem()?.to_str()?;
    stem.strip_prefix("vid01_")?.parse::<u64>().ok()
}

fn cleanup_bridge_artifacts(added: &[u64], frames: &Path, base: &Path, has_alpha: bool) {
    let src_ext = if has_alpha { "png" } else { "jpg" };
    for idx in added {
        let stem = format!("vid01_{idx:010}");
        let _ = fs::remove_file(frames.join(format!("{stem}.{src_ext}")));
        let _ = fs::remove_file(frames.join(format!("{stem}.jpg")));
        let _ = fs::remove_file(frames.join(format!("{stem}.png")));
        for ext in ["jpg", "png"] {
            let _ = fs::remove_file(base.join("images").join(format!("{stem}.{ext}")));
        }
        let masks = base.join("masks");
        if let Ok(entries) = fs::read_dir(&masks) {
            let prefix = format!("{stem}.");
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(frames) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("bridge_tmp_") || name == "bridge.ffscript" {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = fs::remove_file(base.join("bridge-images.txt"));
    let _ = fs::remove_file(base.join("bridge-pairs.txt"));
    let _ = fs::remove_dir_all(base.join("sparse-bridge"));
}

enum BridgeAttemptError {
    Cancelled,
    Soft(String),
}

#[allow(clippy::too_many_arguments)]
/// OOOSplat 的 Caspar GPU 全局 BA 阈值（config/pipeline-optimization.json）：
/// 关键点总数和几何验证匹配总数都达到 200 万才值得上 GPU，小数据集 Caspar 反而更慢。
const CASPAR_MIN_KEYPOINTS: u64 = 2_000_000;
const CASPAR_MIN_VERIFIED_MATCHES: u64 = 2_000_000;

/// 数据库统计：keypoints / two_view_geometries 的 rows 总和（与 OOOSplat 同口径）。
fn colmap_database_stats(db: &Path) -> Result<(u64, u64), String> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("数据库打不开：{e}"))?;
    let sum = |table: &str| -> Result<u64, String> {
        let sql = format!("SELECT COALESCE(SUM(rows), 0) FROM {table}");
        let v: i64 = conn
            .query_row(&sql, [], |row| row.get(0))
            .map_err(|e| format!("读 {table} 失败：{e}"))?;
        u64::try_from(v).map_err(|_| format!("{table} 行数为负"))
    };
    Ok((sum("keypoints")?, sum("two_view_geometries")?))
}

/// 判定本次 mapper 能否用局部 Ceres + 全局 Caspar（OOOSplat `select_for_mapper` 的等价检查）。
fn caspar_global_ba_ready(
    db: &Path,
    colmap_exe: &Path,
    has_nvidia: bool,
) -> Result<(u64, u64), String> {
    if !has_nvidia {
        return Err("没有可用的 NVIDIA GPU".into());
    }
    let help = std::process::Command::new(colmap_exe)
        .arg("bundle_adjuster")
        .arg("-h")
        .output()
        .map_err(|e| format!("查询 COLMAP 能力失败：{e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&help.stdout),
        String::from_utf8_lossy(&help.stderr)
    );
    if !text.contains("--BundleAdjustmentCaspar.gpu_index") {
        return Err("当前 COLMAP 未编译 Caspar".into());
    }
    let (keypoints, matches) = colmap_database_stats(db)?;
    if keypoints < CASPAR_MIN_KEYPOINTS || matches < CASPAR_MIN_VERIFIED_MATCHES {
        return Err(format!(
            "数据量未达 Caspar 阈值（关键点 {keypoints} / 验证匹配 {matches}，需各 ≥ {CASPAR_MIN_KEYPOINTS}）"
        ));
    }
    Ok((keypoints, matches))
}

fn maybe_bridge_backfill(
    ctx: &Ctx,
    task: &mut Task,
    idx: usize,
    plan: &Plan,
    frames: &Path,
    base: &Path,
    db: &Path,
    prep: &ColmapPrep,
    best_model: &Path,
    best_n: u32,
    initial_input: u32,
    colmap_cmd: &dyn Fn(Vec<String>) -> Spec,
) -> Result<Option<(PathBuf, u32)>, StageErr> {
    if task.reshoot.is_some() {
        return Ok(None);
    }
    let source_dir = PathBuf::from(&task.source_dir);
    let Ok(scan) = material::scan(&source_dir) else {
        return Ok(None);
    };
    if !scan.images.is_empty() || scan.videos.len() != 1 {
        return Ok(None);
    }
    let video = &scan.videos[0];
    let Ok(mut vi) = probe_video(ctx, video) else {
        return Ok(None);
    };
    if let Some(actual) = probe_actual_frame_count(ctx, video) {
        vi.total_frames = actual;
    }
    let frame_plan = planner::plan_video_frames(
        plan.fps,
        plan.rescue_fps,
        vi.fps,
        vi.duration,
        vi.total_frames,
    );
    if frame_plan.selected.is_empty() {
        return Ok(None);
    }
    let planned_set: std::collections::BTreeSet<u64> = frame_plan.selected.iter().copied().collect();
    let existing_set: std::collections::BTreeSet<u64> = fs::read_dir(frames)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| video_source_index_from_name(&e.file_name().to_string_lossy()))
        .collect();
    if existing_set != planned_set {
        // 已有额外补帧（例如上次 Bridge 成功但去畸变失败后重跑），不再做第二轮补帧。
        return Ok(None);
    }
    let registered: std::collections::BTreeSet<u64> = colmap_registered_images(best_model)
        .map(|images| {
            images
                .into_iter()
                .filter_map(|(_, name, _)| video_source_index_from_name(&name))
                .collect()
        })
        .unwrap_or_default();
    if registered.is_empty() {
        ctx.log(
            task,
            "colmap",
            "Bridge：无法从初始模型解析视频帧名，跳过自动补帧",
        );
        return Ok(None);
    }
    let initial_ratio = best_n as f64 / initial_input.max(1) as f64;
    let budget = frame_plan
        .rescue_frames
        .saturating_sub(initial_input as usize) as u32;
    let mut info = crate::model::BridgeInfo {
        status: "not_needed".into(),
        initial_registered: best_n,
        initial_input,
        initial_ratio,
        budget,
        added_frames: 0,
        final_registered: None,
        final_input: None,
        final_ratio: None,
    };
    if initial_ratio >= planner::BRIDGE_TRIGGER_RATIO {
        ctx.log(
            task,
            "colmap",
            &format!(
                "Bridge：初始注册率 {:.1}%（{}/{}）≥ 80%，无需补帧",
                initial_ratio * 100.0,
                best_n,
                initial_input
            ),
        );
        task.bridge = Some(info);
        ctx.persist(task);
        return Ok(None);
    }
    let bridge_plan = planner::plan_bridge_backfill(&frame_plan, &registered, initial_input as usize);
    if bridge_plan.available_budget == 0 {
        info.status = "no_budget".into();
        ctx.log(
            task,
            "colmap",
            &format!(
                "Bridge：初始注册率 {:.1}%（{}/{}）< 80%，但补帧池预算已用尽",
                initial_ratio * 100.0,
                best_n,
                initial_input
            ),
        );
        task.bridge = Some(info);
        ctx.persist(task);
        return Ok(None);
    }
    if bridge_plan.selected_frame_indices.is_empty() {
        ctx.log(
            task,
            "colmap",
            &format!(
                "Bridge：初始注册率 {:.1}%（{}/{}）< 80%，但没有可用的缺口候选（预算 {}）",
                initial_ratio * 100.0,
                best_n,
                initial_input,
                bridge_plan.available_budget
            ),
        );
        task.bridge = Some(info);
        ctx.persist(task);
        return Ok(None);
    }
    let added = bridge_plan.selected_frame_indices.clone();
    info.budget = bridge_plan.available_budget as u32;
    info.added_frames = added.len() as u32;
    ctx.log(
        task,
        "colmap",
        &format!(
            "Bridge Backfill：初始注册率 {:.1}%（{}/{}）< 80%，预算 {} 帧，补帧 {} 张（内部缺口 {} / 两端外延 {}）",
            initial_ratio * 100.0,
            best_n,
            initial_input,
            bridge_plan.available_budget,
            added.len(),
            bridge_plan.internal_bridge_count,
            bridge_plan.edge_extension_count
        ),
    );
    ctx.set_stage(
        task,
        idx,
        Some(0.82),
        Some(format!("Bridge 补帧 {} 张", added.len())),
    );
    let attempt = (|| -> Result<(PathBuf, u32), BridgeAttemptError> {
        // ① FFmpeg 按源帧索引精确补抽新增帧，沿用主抽帧滤镜与命名 `vid01_<10位源帧号>`。
        let (target_w, target_h) = match plan.working_limit() {
            Some(limit) => planner::scaled_dimensions(vi.width, vi.height, limit),
            None => (vi.width.max(1), vi.height.max(1)),
        };
        let png = prep.has_alpha;
        let ext = if png { "png" } else { "jpg" };
        let prefix = "bridge_tmp_";
        let pattern = frames.join(format!("{prefix}%06d.{ext}"));
        let script_path = frames.join("bridge.ffscript");
        let expression = selection_expression(&added);
        let mut spec = Spec::new(&ctx.engines.ffmpeg).args([
            "-y", "-hide_banner", "-nostdin", "-nostats", "-i",
        ]);
        spec = spec.arg(video.display().to_string());
        if vi.has_alpha {
            let script = format!(
                "[0:v:0]select='{expression}',setpts=N/TB,scale={target_w}:{target_h}:flags=lanczos,format=rgba[out]"
            );
            fs::write(&script_path, &script)
                .map_err(|e| BridgeAttemptError::Soft(format!("写 Bridge FFmpeg 脚本失败：{e}")))?;
            spec = spec
                .arg("-/filter_complex")
                .arg(script_path.display().to_string())
                .arg("-map")
                .arg("[out]")
                .arg("-pix_fmt")
                .arg("rgba");
        } else {
            let scale_and_pix = if png {
                format!("scale={target_w}:{target_h}:flags=lanczos,format=rgb24")
            } else {
                format!("scale={target_w}:{target_h}:flags=lanczos")
            };
            let script = format!("select='{expression}',setpts=N/TB,{scale_and_pix}");
            fs::write(&script_path, &script)
                .map_err(|e| BridgeAttemptError::Soft(format!("写 Bridge FFmpeg 脚本失败：{e}")))?;
            spec = spec
                .arg("-map")
                .arg("0:v:0")
                .arg("-/filter:v")
                .arg(script_path.display().to_string());
            if !png {
                spec = spec.arg("-q:v").arg("2");
            }
        }
        let spec = spec
            .arg("-fps_mode")
            .arg("passthrough")
            .arg("-progress")
            .arg("pipe:1")
            .arg(pattern.display().to_string())
            .env("AV_LOG_FORCE_NOCOLOR", "1");
        let res = runner::run(&spec, &ctx.cancel, |line| {
            if let Some(v) = line
                .strip_prefix("frame=")
                .and_then(|s| s.trim().split_whitespace().next())
                .and_then(|s| s.parse::<u32>().ok())
            {
                ctx.set_stage(
                    task,
                    idx,
                    Some(0.82),
                    Some(format!("Bridge 补帧：已 {v}/{} 帧", added.len())),
                );
            }
        });
        let _ = fs::remove_file(&script_path);
        match res {
            Ok(o) if o.cancelled => return Err(BridgeAttemptError::Cancelled),
            Ok(o) if o.code != 0 => {
                return Err(BridgeAttemptError::Soft(format!(
                    "Bridge FFmpeg 补帧失败（退出码 {}）：{}",
                    o.code,
                    o.tail.join(" | ")
                )));
            }
            Ok(_) => {}
            Err(e) => return Err(BridgeAttemptError::Soft(e)),
        }
        let mut emitted: Vec<PathBuf> = fs::read_dir(frames)
            .map_err(|e| BridgeAttemptError::Soft(format!("读 frames 失败：{e}")))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.starts_with(prefix)
                    && name.ends_with(&format!(".{ext}"))
                    && name.len() == prefix.len() + 6 + 1 + ext.len()
            })
            .collect();
        emitted.sort();
        if emitted.len() != added.len() {
            return Err(BridgeAttemptError::Soft(format!(
                "Bridge FFmpeg 补帧数量不一致：计划 {} 帧，实际写出 {} 帧",
                added.len(),
                emitted.len()
            )));
        }
        let mut added_paths = Vec::new();
        for (temp, &source_index) in emitted.iter().zip(added.iter()) {
            let dst = frames.join(format!("vid01_{source_index:010}.{ext}"));
            if dst.exists() {
                let _ = fs::remove_file(&dst);
            }
            fs::rename(temp, &dst)
                .map_err(|e| BridgeAttemptError::Soft(format!("Bridge 补帧重命名失败：{e}")))?;
            added_paths.push(dst);
        }

        // ② 新帧预处理 + 只给新帧提特征（复用原相机内参）。
        prepare_colmap_subset(ctx, task, plan, &added_paths, &prep.images, &base.join("masks"), prep.has_alpha)
            .map_err(|e| match e {
                StageErr::Cancel => BridgeAttemptError::Cancelled,
                StageErr::Fail(m) => BridgeAttemptError::Soft(m),
            })?;
        let new_names: Vec<String> = added
            .iter()
            .map(|idx| format!("vid01_{idx:010}.{ext}"))
            .collect();
        let image_list = base.join("bridge-images.txt");
        write_lines(&image_list, &new_names).map_err(|e| match e {
            StageErr::Cancel => BridgeAttemptError::Cancelled,
            StageErr::Fail(m) => BridgeAttemptError::Soft(m),
        })?;
        let gpu = planner::gpu_info();
        let sfm_gpu = gpu.nvidia_count > 0;
        let mut args = vec![
            "feature_extractor".to_string(),
            "--database_path".into(),
            db.display().to_string(),
            "--image_path".into(),
            prep.images.display().to_string(),
            "--image_list_path".into(),
            image_list.display().to_string(),
            "--ImageReader.camera_model".into(),
            "SIMPLE_RADIAL".into(),
            "--FeatureExtraction.use_gpu".into(),
            if sfm_gpu { "1" } else { "0" }.into(),
        ];
        if sfm_gpu {
            args.extend(["--FeatureExtraction.gpu_index".into(), "0".into()]);
        }
        if let Some(cid) = single_camera_id(best_model) {
            args.extend([
                "--ImageReader.existing_camera_id".into(),
                cid.to_string(),
            ]);
        } else {
            args.extend(["--ImageReader.single_camera".into(), "1".into()]);
        }
        args.extend([
            "--FeatureExtraction.max_image_size".into(),
            plan.sfm_max_image_size.to_string(),
            "--SiftExtraction.max_num_features".into(),
            plan.max_features.to_string(),
        ]);
        if let Some(masks) = &prep.masks {
            args.extend([
                "--ImageReader.mask_path".into(),
                masks.display().to_string(),
            ]);
        }
        ctx.log(task, "colmap", "Bridge ① 新帧提特征（复用原相机）");
        let mut seen = String::new();
        let res = runner::run(&colmap_cmd(args), &ctx.cancel, |line| {
            if let Some((a, b)) = parse_ratio(line) {
                let msg = format!("Bridge 提特征 {}/{}", a as u32, b as u32);
                if msg != seen {
                    seen = msg.clone();
                    ctx.set_stage(task, idx, Some(0.83), Some(msg));
                }
            }
        });
        match res {
            Ok(o) if o.cancelled => return Err(BridgeAttemptError::Cancelled),
            Ok(o) if o.code != 0 => {
                return Err(BridgeAttemptError::Soft(format!(
                    "Bridge 新帧提特征失败（退出码 {}）：{}",
                    o.code,
                    o.tail.join(" | ")
                )));
            }
            Ok(_) => {}
            Err(e) => return Err(BridgeAttemptError::Soft(e)),
        }

        // ③ 只为「新增帧 ↔ 时间线上前后 2 个邻居」写 pairs，交给 matches_importer。
        let mut timeline: Vec<u64> = frame_plan
            .selected
            .iter()
            .copied()
            .chain(added.iter().copied())
            .collect();
        timeline.sort_unstable();
        timeline.dedup();
        let added_set: std::collections::HashSet<u64> = added.iter().copied().collect();
        let mut pairs = std::collections::BTreeSet::new();
        for (pos, &frame_idx) in timeline.iter().enumerate() {
            if !added_set.contains(&frame_idx) {
                continue;
            }
            let start = pos.saturating_sub(2);
            let end = (pos + 2 + 1).min(timeline.len());
            for &neighbor in &timeline[start..end] {
                if neighbor == frame_idx {
                    continue;
                }
                let ordered = if frame_idx < neighbor {
                    (frame_idx, neighbor)
                } else {
                    (neighbor, frame_idx)
                };
                pairs.insert(ordered);
            }
        }
        if pairs.is_empty() {
            return Err(BridgeAttemptError::Soft(
                "Bridge 没有生成任何局部邻居匹配对".into(),
            ));
        }
        let pair_text = pairs
            .iter()
            .map(|(a, b)| format!("vid01_{a:010}.{ext} vid01_{b:010}.{ext}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let pair_list = base.join("bridge-pairs.txt");
        fs::write(&pair_list, pair_text)
            .map_err(|e| BridgeAttemptError::Soft(format!("写 Bridge 匹配对失败：{e}")))?;
        ctx.log(
            task,
            "colmap",
            &format!("Bridge ② 局部匹配（{} 组邻居帧对）", pairs.len()),
        );
        let mut args = vec![
            "matches_importer".to_string(),
            "--database_path".into(),
            db.display().to_string(),
            "--FeatureMatching.use_gpu".into(),
            if sfm_gpu { "1" } else { "0" }.into(),
        ];
        if sfm_gpu {
            args.extend(["--FeatureMatching.gpu_index".into(), "0".into()]);
        }
        args.extend([
            "--match_list_path".into(),
            pair_list.display().to_string(),
            "--match_type".into(),
            "pairs".into(),
        ]);
        ctx.set_stage(task, idx, Some(0.84), Some("Bridge 局部匹配".into()));
        let res = runner::run(&colmap_cmd(args), &ctx.cancel, |_| {});
        match res {
            Ok(o) if o.cancelled => return Err(BridgeAttemptError::Cancelled),
            Ok(o) if o.code != 0 => {
                return Err(BridgeAttemptError::Soft(format!(
                    "Bridge 局部匹配失败（退出码 {}）：{}",
                    o.code,
                    o.tail.join(" | ")
                )));
            }
            Ok(_) => {}
            Err(e) => return Err(BridgeAttemptError::Soft(e)),
        }

        // ④ 以初始模型为 input 做一次增量 mapper（OOOSplat map_visual：multiple_models=0）。
        let bridge_sparse = base.join("sparse-bridge");
        let _ = fs::remove_dir_all(&bridge_sparse);
        fs::create_dir_all(&bridge_sparse)
            .map_err(|e| BridgeAttemptError::Soft(format!("建 sparse-bridge 失败：{e}")))?;
        let allow_two_view = plan.allow_two_view_tracks && prep.has_alpha;
        let mut args = vec![
            "mapper".to_string(),
            "--database_path".into(),
            db.display().to_string(),
            "--image_path".into(),
            prep.images.display().to_string(),
            "--input_path".into(),
            best_model.display().to_string(),
            "--output_path".into(),
            bridge_sparse.display().to_string(),
            "--Mapper.multiple_models".into(),
            "0".into(),
            "--Mapper.ba_global_frames_ratio".into(),
            "1.30".into(),
            "--Mapper.ba_global_points_ratio".into(),
            "1.30".into(),
        ];
        if allow_two_view {
            args.extend(["--Mapper.tri_ignore_two_view_tracks".into(), "0".into()]);
        }
        ctx.log(
            task,
            "colmap",
            "Bridge ③ 以初始模型继续增量重建",
        );
        ctx.set_stage(task, idx, Some(0.845), Some("Bridge 增量重建".into()));
        let mut bridge_registered = 0u32;
        let total_all = (initial_input as usize + added.len()).max(1) as f64;
        let res = runner::run(&colmap_cmd(args), &ctx.cancel, |line| {
            if line.contains("Registering image") {
                bridge_registered += 1;
                let p = (0.82 + 0.03 * (bridge_registered as f64 / total_all)).min(0.85);
                ctx.set_stage(
                    task,
                    idx,
                    Some(p),
                    Some(format!("Bridge 增量注册 {bridge_registered} 张")),
                );
            }
        });
        match res {
            Ok(o) if o.cancelled => return Err(BridgeAttemptError::Cancelled),
            Ok(o) if o.code != 0 => {
                return Err(BridgeAttemptError::Soft(format!(
                    "Bridge 增量 mapper 失败（退出码 {}）：{}",
                    o.code,
                    o.tail.join(" | ")
                )));
            }
            Ok(_) => {}
            Err(e) => return Err(BridgeAttemptError::Soft(e)),
        }
        let Some((model, n)) = largest_sparse_model(&bridge_sparse) else {
            return Err(BridgeAttemptError::Soft(
                "Bridge 增量 mapper 没有产出可用模型".into(),
            ));
        };
        if n < best_n {
            return Err(BridgeAttemptError::Soft(format!(
                "Bridge 模型注册数少于初始模型（{n} < {best_n}）"
            )));
        }
        Ok((model, n))
    })();

    match attempt {
        Ok((model, n)) => {
            let final_input = initial_input + added.len() as u32;
            info.status = "completed".into();
            info.final_registered = Some(n);
            info.final_input = Some(final_input);
            info.final_ratio = Some(n as f64 / final_input.max(1) as f64);
            task.bridge = Some(info.clone());
            task.stats.frames = final_input;
            ctx.log(
                task,
                "colmap",
                &format!(
                    "Bridge Backfill 完成：注册 {}/{}（{:.1}%）→ {}/{}（{:.1}%），采用增量模型",
                    best_n,
                    initial_input,
                    initial_ratio * 100.0,
                    n,
                    final_input,
                    info.final_ratio.unwrap_or(0.0) * 100.0
                ),
            );
            ctx.persist(task);
            Ok(Some((model, n)))
        }
        Err(BridgeAttemptError::Cancelled) => {
            cleanup_bridge_artifacts(&added, frames, base, prep.has_alpha);
            Err(StageErr::Cancel)
        }
        Err(BridgeAttemptError::Soft(msg)) => {
            cleanup_bridge_artifacts(&added, frames, base, prep.has_alpha);
            info.status = "failed_rolled_back".into();
            task.bridge = Some(info);
            ctx.log(
                task,
                "colmap",
                &format!("Bridge Backfill 失败并回退可用初始模型：{msg}"),
            );
            ctx.persist(task);
            Ok(None)
        }
    }
}

fn stage_colmap(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let plan = Plan::for_task(task);
    let base = work(task).join("colmap");
    let db = base.join("database.db");
    let sparse = base.join("sparse");
    let undist = base.join("undistorted");
    let frames = frames_dir(task);
    let pano = task.panorama.clone();
    let train_dir = training_dataset_dir(task);
    fs::create_dir_all(&base).map_err(|e| StageErr::Fail(e.to_string()))?;

    let cam_bin = train_dir.join("sparse").join("0").join("cameras.bin");
    if cam_bin.is_file() {
        let registered =
            count_registered(&train_dir.join("sparse").join("0").join("images.bin")).unwrap_or(0);
        // 透明素材要求 undist 训练图是 RGBA；旧流程留下的是白底/黑底 RGB，必须重解，
        // 否则会跳过新的 alpha 去畸变流程继续用旧图训练。
        let frames_have_alpha = fs::read_dir(&frames)
            .map(|it| {
                it.flatten()
                    .any(|e| is_image_ext(&e.path()) && has_alpha_channel(&e.path()))
            })
            .unwrap_or(false);
        let undist_is_alpha = fs::read_dir(undist.join("images"))
            .map(|it| {
                it.flatten()
                    .find(|e| is_image_ext(&e.path()))
                    .map(|e| has_alpha_channel(&e.path()))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let min_registered = if pano.is_some() { 6 } else { 3 };
        // 只注册 1~2 张的位姿是退化解，不能复用，否则后面训练怎么跑都会挂
        if registered >= min_registered && !(frames_have_alpha && !undist_is_alpha) {
            if pano.is_some() {
                let poses = registered / 6;
                task.metrics.registered = Some(poses);
                let msg = format!("复用已有全景位姿（{poses} 张 ERP → {registered} 个训练面）");
                ctx.log(task, "colmap", &msg);
                ctx.set_stage(task, idx, Some(1.0), Some(msg));
            } else {
                task.metrics.registered = Some(registered);
                let msg = format!("复用已有位姿（注册 {registered} 张）");
                ctx.log(task, "colmap", &msg);
                ctx.set_stage(task, idx, Some(1.0), Some(msg));
            }
            return Ok(());
        }
        if frames_have_alpha && !undist_is_alpha && pano.is_none() {
            ctx.log(task, "colmap", "旧位姿产物不含透明训练图，重跑去畸变");
        }
        ctx.log(
            task,
            "colmap",
            &format!("上次位姿只注册 {} 张，重新解算", registered),
        );
        let _ = fs::remove_dir_all(&sparse);
        let _ = fs::remove_dir_all(&undist);
        let _ = fs::remove_dir_all(&train_dir);
    }

    if task.reshoot.is_some() && pano.is_some() {
        return Err(StageErr::Fail(
            "全景视频任务暂不支持补拍；请新建一个全景任务".into(),
        ));
    }

    // 补拍增量路径：原数据库 + 原模型冻结快照仍在时，只注册新帧；失败自动退全量。
    if let Some(info) = task.reshoot.clone() {
        let want_incremental = info.reconstruction
            == crate::model::ReshootReconstruction::Incremental
            && !info.fallback_full;
        if want_incremental {
            match stage_colmap_incremental(ctx, task, idx, &plan, &base, &db, &sparse, &undist, &frames)? {
                true => return Ok(()),
                false => {
                    ctx.log(task, "colmap", "开始自动退回全量重建（旧帧 + 补拍帧）");
                    // 清掉增量中间产物，让全量路径从 frames 重新预处理、重提特征。
                    let _ = fs::remove_dir_all(&sparse);
                    let _ = fs::remove_dir_all(&undist);
                    let _ = fs::remove_dir_all(base.join("images"));
                    let _ = fs::remove_dir_all(base.join("masks"));
                    let _ = fs::remove_file(&db);
                    if let Some(r) = task.reshoot.as_mut() {
                        r.fallback_full = true;
                        r.reconstruction = crate::model::ReshootReconstruction::Full;
                        r.warm_start = false;
                    }
                    ctx.persist(task);
                }
            }
        }
    }

    // 有透明素材时按 OOOSplat 流程：COLMAP 读预乘 RGB + mask_path，不合成白底。
    // 遮罩不参与 SIFT 特征检测，透明区脏 RGB 和背景都不会把位姿解崩。
    let prep = prepare_colmap_images(ctx, task, &plan, &frames, &base, idx, pano.as_ref())?;
    let images = prep.images.clone();
    let mut total_frames = count_frames(&images).max(1) as f64;
    // 直接跑 bin\colmap.exe：同目录 DLL 由系统自己找，也不经 cmd 转码
    let colmap = |args: Vec<String>| {
        let mut path = ctx.engines.colmap_dir.display().to_string();
        if let Ok(existing) = std::env::var("PATH") {
            path = format!(
                "{};{existing}",
                ctx.engines.colmap_dir.join("bin").display()
            );
        }
        let mut spec = Spec::new(&ctx.engines.colmap_exe);
        for a in args {
            spec = spec.arg(a);
        }
        spec.env("PATH", path).env(
            "QT_PLUGIN_PATH",
            ctx.engines.colmap_dir.join("plugins").display().to_string(),
        )
    };

    // OOOSplat 的加速探测：有 NVIDIA GPU 就给 COLMAP 明确指定 use_gpu=1 / gpu_index=0；
    // 没有就退回 CPU（use_gpu=0），不再让 COLMAP 自己猜 -1。
    let gpu = planner::gpu_info();
    let sfm_gpu = gpu.nvidia_count > 0;
    // 1) 提特征（OOOSplat：SIMPLE_RADIAL + single_camera + 档位 max_image_size / max_features）
    let mut args = vec![
        "feature_extractor".to_string(),
        "--database_path".into(),
        db.display().to_string(),
        "--image_path".into(),
        images.display().to_string(),
        // 普通素材：OPENCV 多两个切向参数容易把初始模型解崩，SIMPLE_RADIAL 稳；
        // 全景视频：按 OOOSplat 用 EQUIRECTANGULAR（模型 17），参数为 width,height。
        "--ImageReader.camera_model".into(),
        if pano.is_some() {
            "EQUIRECTANGULAR".into()
        } else {
            "SIMPLE_RADIAL".into()
        },
        "--ImageReader.single_camera".into(),
        "1".into(),
        "--FeatureExtraction.use_gpu".into(),
        if sfm_gpu { "1" } else { "0" }.into(),
    ];
    if let Some(p) = &pano {
        args.extend([
            "--ImageReader.camera_params".into(),
            format!("{},{}", p.sfm_width, p.sfm_height),
        ]);
    }
    if sfm_gpu {
        args.extend([
            "--FeatureExtraction.gpu_index".into(),
            "0".into(),
        ]);
    }
    args.extend([
        "--FeatureExtraction.max_image_size".into(),
        pano.as_ref()
            .map(|p| p.sfm_width)
            .unwrap_or(plan.sfm_max_image_size)
            .to_string(),
        "--SiftExtraction.max_num_features".into(),
        plan.max_features.to_string(),
    ]);
    if let Some(masks) = &prep.masks {
        args.extend([
            "--ImageReader.mask_path".into(),
            masks.display().to_string(),
        ]);
    }
    if db.exists() {
        // 重跑时避免旧库干扰
        let _ = fs::remove_file(&db);
    }
    let feature_log = if let Some(p) = &pano {
        format!(
            "① 提特征（全景 EQUIRECTANGULAR {}×{}）",
            p.sfm_width, p.sfm_height
        )
    } else {
        "① 提特征".to_string()
    };
    ctx.log(task, "colmap", &feature_log);
    let mut last = String::new();
    let res = runner::run(&colmap(args.drain(..).collect()), &ctx.cancel, |line| {
        if let Some((a, b)) = parse_ratio(line) {
            let p = 0.05 + 0.30 * (a / b);
            let msg = format!("提特征 {}/{}", a as u32, b as u32);
            if msg != last {
                last = msg.clone();
                ctx.set_stage(task, idx, Some(p), Some(msg));
            }
        }
    });
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            return Err(died(ctx, task, "colmap", "COLMAP 提特征失败", &o));
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // 2) 匹配：OOOSplat 只有视频输入走顺序匹配（overlap 10 + 词袋树闭环检测），
    // 图片输入一律全对匹配（不看张数，200 张以上也是 exhaustive）。
    let sequential = task.stats.videos > 0;
    let vocab_tree = if sequential { find_vocab_tree(ctx) } else { None };
    let gpu_flags: Vec<String> = {
        let mut v = vec![
            "--FeatureMatching.use_gpu".into(),
            if sfm_gpu { "1" } else { "0" }.into(),
        ];
        if sfm_gpu {
            v.extend(["--FeatureMatching.gpu_index".into(), "0".into()]);
        }
        v
    };
    let mut args = if sequential {
        let mut v = vec![
            "sequential_matcher".to_string(),
            "--database_path".into(),
            db.display().to_string(),
        ];
        v.extend(gpu_flags.iter().cloned());
        v.extend([
            "--SequentialMatching.overlap".into(),
            "10".into(),
            "--SequentialMatching.loop_detection".into(),
            if vocab_tree.is_some() { "1" } else { "0" }.into(),
        ]);
        if let Some(tree) = &vocab_tree {
            v.extend([
                "--SequentialMatching.loop_detection_period".into(),
                "10".into(),
                "--SequentialMatching.loop_detection_num_images".into(),
                "50".into(),
                "--SequentialMatching.vocab_tree_path".into(),
                tree.display().to_string(),
            ]);
        }
        v
    } else {
        let mut v = vec![
            "exhaustive_matcher".to_string(),
            "--database_path".into(),
            db.display().to_string(),
        ];
        v.extend(gpu_flags.iter().cloned());
        v
    };
    ctx.log(
        task,
        "colmap",
        if sequential {
            if vocab_tree.is_some() {
                "② 顺序匹配（overlap 10 + 词袋树闭环检测）"
            } else {
                "② 顺序匹配（overlap 10，未找到词袋树，闭环检测关闭）"
            }
        } else {
            "② 全对匹配"
        },
    );
    let mut last = String::new();
    let res = runner::run(&colmap(args.drain(..).collect()), &ctx.cancel, |line| {
        if let Some((a, b)) = parse_ratio(line) {
            let p = 0.38 + 0.22 * (a / b);
            let msg = format!("匹配 {}/{}", a as u32, b as u32);
            if msg != last {
                last = msg.clone();
                ctx.set_stage(task, idx, Some(p), Some(msg));
            }
        }
    });
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            return Err(died(ctx, task, "colmap", "COLMAP 匹配失败", &o));
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // 3) 稀疏重建
    // 重跑时先清掉旧模型，避免上次失败留下的 2 张图残骸被当成结果
    let _ = fs::remove_dir_all(&sparse);
    let _ = fs::remove_dir_all(&undist);
    let _ = fs::remove_dir_all(&train_dir);
    fs::create_dir_all(&sparse).map_err(|e| StageErr::Fail(e.to_string()))?;
    let allow_two_view_tracks = plan.allow_two_view_tracks && prep.has_alpha && pano.is_none();
    let mut args = vec![
        "mapper".to_string(),
        "--database_path".into(),
        db.display().to_string(),
        "--image_path".into(),
        images.display().to_string(),
        "--output_path".into(),
        sparse.display().to_string(),
    ];
    if pano.is_some() {
        // OOOSplat：全景相机不支持 Caspar（CUDA 后端只会走普通相机），且放宽初始三角化条件。
        args.extend([
            "--Mapper.init_min_tri_angle".into(),
            "1".into(),
            "--Mapper.init_max_forward_motion".into(),
            "1".into(),
        ]);
    } else {
        // OOOSplat `MapperBaPolicy`（baPolicyVersion=5）：全局 BA 触发频率 1.30。
        args.extend([
            "--Mapper.ba_global_frames_ratio".into(),
            "1.30".into(),
            "--Mapper.ba_global_points_ratio".into(),
            "1.30".into(),
        ]);
    }
    if allow_two_view_tracks {
        // OOOSplat：精细档 + 透明遮罩才允许 two-view tracks（默认 COLMAP 会忽略）
        args.extend([
            "--Mapper.tri_ignore_two_view_tracks".into(),
            "0".into(),
        ]);
    }
    // OOOSplat `select_for_mapper`：大任务局部 Ceres + 全局 Caspar GPU；不满足条件走 Ceres。
    // 全景 EQUIRECTANGULAR 只允许 Ceres CPU。
    let caspar = if pano.is_some() {
        Err("全景 EQUIRECTANGULAR 不支持 Caspar，固定走 Ceres CPU".to_string())
    } else {
        caspar_global_ba_ready(&db, &ctx.engines.colmap_exe, sfm_gpu)
    };
    match &caspar {
        Ok((keypoints, matches)) => ctx.log(
            task,
            "colmap",
            &format!(
                "③ 稀疏重建（局部 Ceres / 全局 Caspar GPU 0；关键点 {keypoints}，验证匹配 {matches}{}）",
                if allow_two_view_tracks { "，允许 two-view tracks" } else { "" }
            ),
        ),
        Err(reason) => ctx.log(
            task,
            "colmap",
            &format!(
                "③ 稀疏重建（Ceres CPU；{reason}{}）",
                if allow_two_view_tracks { "，允许 two-view tracks" } else { "" }
            ),
        ),
    }
    let attempts: &[bool] = if caspar.is_ok() { &[true, false] } else { &[false] };
    let mut done = false;
    for (attempt_index, &use_caspar) in attempts.iter().enumerate() {
        if attempt_index > 0 {
            // 上一轮 Caspar 中途失败：清掉残缺模型，退 Ceres 从同一数据库重跑
            let _ = fs::remove_dir_all(&sparse);
            fs::create_dir_all(&sparse).map_err(|e| StageErr::Fail(e.to_string()))?;
            ctx.log(
                task,
                "colmap",
                "Caspar GPU 全局平差失败，自动回退 Ceres CPU 重新稀疏重建",
            );
        }
        let mut run_args = args.clone();
        if use_caspar {
            run_args.extend([
                "--Mapper.ba_local_backend".into(),
                "CERES".into(),
                "--Mapper.ba_global_backend".into(),
                "CASPAR".into(),
                "--Mapper.ba_gpu_index".into(),
                "0".into(),
                "--log_level".into(),
                "2".into(),
            ]);
        }
        let mut registered = 0u32;
        let backend = if use_caspar { " · Caspar GPU" } else { "" };
        let res = runner::run(&colmap(run_args), &ctx.cancel, |line| {
            if line.contains("Registering image") {
                registered += 1;
                let p = (0.60 + 0.22 * (registered as f64 / total_frames)).min(0.82);
                ctx.set_stage(
                    task,
                    idx,
                    Some(p),
                    Some(format!("已注册 {registered} 张{backend}")),
                );
            } else if line.contains("Global bundle adjustment")
                || line.contains("Retriangulation and global bundle adjustment")
            {
                // 大任务一次全局平差要跑一阵，不更新文案的话界面看起来像卡在注册数上
                let p = (0.60 + 0.22 * (registered as f64 / total_frames) + 0.005).min(0.84);
                ctx.set_stage(
                    task,
                    idx,
                    Some(p),
                    Some(format!(
                        "全局平差中（已注册 {registered} 张{backend}，需等本轮算完）"
                    )),
                );
            }
        });
        match res {
            Ok(o) if o.cancelled => return Err(StageErr::Cancel),
            Ok(o) if o.code != 0 => {
                if use_caspar {
                    ctx.log(
                        task,
                        "colmap",
                        &format!("Caspar 稀疏重建失败（退出码 {}），回退 Ceres", o.code),
                    );
                    continue;
                }
                return Err(died(ctx, task, "colmap", "COLMAP 重建失败", &o));
            }
            Ok(_) => {
                done = true;
                break;
            }
            Err(e) => {
                if use_caspar {
                    ctx.log(
                        task,
                        "colmap",
                        &format!("Caspar 稀疏重建启动/运行失败：{e}，回退 Ceres"),
                    );
                    continue;
                }
                return Err(StageErr::Fail(e));
            }
        }
    }
    if !done {
        return Err(StageErr::Fail("COLMAP 稀疏重建失败（Caspar 与 Ceres 均未成功）".into()));
    }

    // COLMAP 允许一次输出多个模型（例如 2 张的碎片 + 90 张的主模型），必须取最大的
    let Some((mut best_model, mut best_n)) = largest_sparse_model(&sparse) else {
        return Err(StageErr::Fail(
            "COLMAP 没解出位姿：重叠不足 / 反光 / 纯色面，补拍后重试".into(),
        ));
    };
    if best_n < 3 {
        return Err(StageErr::Fail(format!(
            "COLMAP 只注册了 {best_n}/{} 张图（至少需要 3 张）：重叠不足 / 反光 / 纯色面，补拍后重试",
            total_frames as u32
        )));
    }
    // OOOSplat Bridge Backfill：普通视频任务注册率 < 80% 时自动补帧并增量重建。
    // 全景 EQUIRECTANGULAR 的补帧桥接尚未接入，直接跳过，保持已解出的球面模型。
    if pano.is_none() {
        if let Some((bridge_model, bridge_n)) = maybe_bridge_backfill(
            ctx,
            task,
            idx,
            &plan,
            &frames,
            &base,
            &db,
            &prep,
            &best_model,
            best_n,
            total_frames as u32,
            &colmap,
        )? {
            best_model = bridge_model;
            best_n = bridge_n;
            total_frames = count_frames(&prep.images).max(1) as f64;
        }
    }
    ctx.log(
        task,
        "colmap",
        &format!("主模型：注册 {best_n}/{} 张", total_frames as u32),
    );

    // 全景：COLMAP 球面模型不能直接给针孔训练器用，按 OOOSplat 展开成 6 面针孔缓存。
    if let Some(cfg) = &pano {
        let cache = panorama_training_dir(task);
        let _ = fs::remove_dir_all(&cache);
        ctx.log(
            task,
            "colmap",
            &format!(
                "④ 全景展开：{best_n} 个 ERP 位姿 → {} 个针孔面（{}×{}，每面 {:.0}° FOV）",
                best_n * 6,
                cfg.face_size,
                cfg.face_size,
                cfg.field_of_view_degrees
            ),
        );
        ctx.set_stage(task, idx, Some(0.86), Some("全景展开为训练立方体面".into()));
        let mut last_done = 0u64;
        let faces = crate::panorama::prepare_training_cache(
            &frames,
            &best_model,
            &cache,
            cfg,
            &ctx.cancel,
            |done, total| {
                // 每个 ERP 位姿 6 个面更新一次，避免大任务刷爆事件
                if done == total || done - last_done >= 6 {
                    last_done = done;
                    let p = 0.86 + 0.13 * (done as f64 / total.max(1) as f64);
                    ctx.set_stage(
                        task,
                        idx,
                        Some(p.min(0.99)),
                        Some(format!("全景展开 {done}/{total} 面")),
                    );
                }
            },
        );
        let faces = match faces {
            Ok(n) => n,
            Err(e) if e == "已取消" => return Err(StageErr::Cancel),
            Err(e) => return Err(StageErr::Fail(format!("全景展开失败：{e}"))),
        };
        let registered_faces =
            count_registered(&cache.join("sparse").join("0").join("images.bin")).unwrap_or(0);
        if registered_faces < 6 || registered_faces as usize != faces {
            let _ = fs::remove_dir_all(&cache);
            return Err(StageErr::Fail(format!(
                "全景训练缓存不完整（期望 {faces} 个训练面，实际 {registered_faces}）"
            )));
        }
        task.metrics.registered = Some(best_n);
        let msg = format!(
            "注册 {best_n} 张全景帧 → {registered_faces} 个训练面（{}×{}，面 {}×{}）",
            cfg.sfm_width, cfg.sfm_height, cfg.face_size, cfg.face_size
        );
        ctx.log(task, "colmap", &msg);
        ctx.set_stage(task, idx, Some(1.0), Some(msg));
        return Ok(());
    }

    // 4) 去畸变（2DGS / 训练只认理想针孔，这步不能省）。OOOSplat 的 image_undistorter
    // 固定 copy_policy=copy、max_scale=1（不额外放大），训练尺寸由工作长边决定。
    let args = vec![
        "image_undistorter".to_string(),
        "--image_path".into(),
        images.display().to_string(),
        "--input_path".into(),
        best_model.display().to_string(),
        "--output_path".into(),
        undist.display().to_string(),
        "--output_type".into(),
        "COLMAP".into(),
        "--copy_policy".into(),
        "copy".into(),
        "--max_scale".into(),
        "1".into(),
        "--max_image_size".into(),
        plan.undistort_long_side().to_string(),
    ];
    ctx.log(task, "colmap", "④ 去畸变");
    ctx.set_stage(task, idx, Some(0.86), Some("去畸变".into()));
    let res = runner::run(&colmap(args), &ctx.cancel, |_| {});
    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            return Err(died(ctx, task, "colmap", "COLMAP 去畸变失败", &o));
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // COLMAP 4.x 的 image_undistorter 把结果直接摊在 undist/sparse 下（没有 0 子目录），
    // 而 2DGS 的场景加载器只认 undist/sparse/0，这里统一往下挪一层。
    let undist_sparse = undist.join("sparse");
    let undist_sparse0 = undist_sparse.join("0");
    if !undist_sparse0.join("cameras.bin").is_file() {
        if undist_sparse.join("cameras.bin").is_file() {
            fs::create_dir_all(&undist_sparse0).map_err(|e| StageErr::Fail(e.to_string()))?;
            let ents = fs::read_dir(&undist_sparse).map_err(|e| StageErr::Fail(e.to_string()))?;
            for ent in ents.flatten() {
                let path = ent.path();
                if path.is_file() {
                    let target = undist_sparse0.join(ent.file_name());
                    fs::rename(&path, &target)
                        .or_else(|_| fs::copy(&path, &target).map(|_| ()))
                        .map_err(|e| StageErr::Fail(e.to_string()))?;
                }
            }
        }
    }

    // 透明素材：COLMAP 的 image_undistorter 只输出 RGB，会把 alpha 丢掉。
    // 按 OOOSplat 的语义，训练仍要「原始 RGBA 画面 + mask」。这里用同一套相机模型
    // 分别去畸变原始画面和 mask，再合成 RGBA 写回 undist/images：
    //   1) 第一遍已把预乘 RGB 去畸变到 undist（顺带得到最终 sparse）；
    //   2) 第二遍原始 RGBA 画面 → 只取它的 RGB（原始颜色，不预乘）；
    //   3) 第三遍 mask → 灰度；RGB + mask 合成 RGBA。
    if prep.has_alpha {
        let undist_orig = base.join("undist_orig");
        let undist_mask = base.join("undist_mask");
        let orig_src = base.join("orig_src");
        let mask_src = base.join("mask_src");
        let _ = fs::remove_dir_all(&undist_orig);
        let _ = fs::remove_dir_all(&undist_mask);
        let _ = fs::remove_dir_all(&orig_src);
        let _ = fs::remove_dir_all(&mask_src);
        fs::create_dir_all(&orig_src).map_err(|e| StageErr::Fail(e.to_string()))?;
        fs::create_dir_all(&mask_src).map_err(|e| StageErr::Fail(e.to_string()))?;

        // COLMAP 4.2.1 的 image_undistorter 读 RGBA / 灰度 PNG 会崩（0xC0000409），
        // 这里统一先转成 8bit RGB PNG 再交给它：RGB 保留原始颜色（不预乘），
        // Mask 转成等值 RGB（r=g=b）保证同一套相机参数能去畸变。
        for ent in fs::read_dir(&frames)
            .map_err(|e| StageErr::Fail(format!("读 frames 失败：{e}")))?
            .flatten()
        {
            let path = ent.path();
            if !path.is_file() || !is_image_ext(&path) {
                continue;
            }
            let name = ent.file_name();
            let name_txt = name.to_string_lossy().to_string();
            let rgb_dst = orig_src.join(&name);
            let orig_vf = if plan.long_side > 0 {
                format!("scale='min({},iw)':-2,format=rgb24", plan.long_side)
            } else {
                "format=rgb24".to_string()
            };
            let args: Vec<String> = vec![
                "-y".into(),
                "-hide_banner".into(),
                "-nostdin".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                path.display().to_string(),
                "-vf".into(),
                orig_vf,
                "-frames:v".into(),
                "1".into(),
                rgb_dst.display().to_string(),
            ];
            run_ffmpeg(ctx, &args, &format!("准备原始 RGB（{name_txt}）"))?;

            let mask = base.join("masks").join(format!("{name_txt}.png"));
            if mask.is_file() {
                let mask_dst = mask_src.join(&name);
                let args: Vec<String> = vec![
                    "-y".into(),
                    "-hide_banner".into(),
                    "-nostdin".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-i".into(),
                    mask.display().to_string(),
                    "-vf".into(),
                    "format=rgb24".into(),
                    "-frames:v".into(),
                    "1".into(),
                    mask_dst.display().to_string(),
                ];
                run_ffmpeg(ctx, &args, &format!("准备 Mask RGB（{name_txt}）"))?;
            }
        }

        let undistort = |image_path: &Path, output: &Path, label: &str| -> StageResult {
            let args = vec![
                "image_undistorter".to_string(),
                "--image_path".into(),
                image_path.display().to_string(),
                "--input_path".into(),
                best_model.display().to_string(),
                "--output_path".into(),
                output.display().to_string(),
                "--output_type".into(),
                "COLMAP".into(),
                "--copy_policy".into(),
                "copy".into(),
                "--max_scale".into(),
                "1".into(),
                "--max_image_size".into(),
                plan.undistort_long_side().to_string(),
            ];
            let _ = fs::remove_dir_all(output);
            match runner::run(&colmap(args), &ctx.cancel, |_| {}) {
                Ok(o) if o.cancelled => Err(StageErr::Cancel),
                Ok(o) if o.code != 0 => Err(died(ctx, task, "colmap", label, &o)),
                Ok(_) => Ok(()),
                Err(e) => Err(StageErr::Fail(e)),
            }
        };
        ctx.log(
            task,
            "colmap",
            "④ 去畸变（透明素材：同步去畸变原图与 Mask）",
        );
        undistort(&orig_src, &undist_orig, "COLMAP 原始画面去畸变失败")?;
        undistort(&mask_src, &undist_mask, "COLMAP Mask 去畸变失败")?;

        let final_imgs = undist.join("images");
        let orig_imgs = undist_orig.join("images");
        let mask_imgs = undist_mask.join("images");
        let names: Vec<String> = fs::read_dir(&final_imgs)
            .map_err(|e| StageErr::Fail(format!("读去畸变图片失败：{e}")))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        for name in names {
            let rgb = orig_imgs.join(&name);
            let mask = mask_imgs.join(&name);
            let out = final_imgs.join(&name);
            if !rgb.is_file() || !mask.is_file() {
                continue;
            }
            let tmp = final_imgs.join(format!("{name}.tmp.png"));
            let args: Vec<String> = vec![
                "-y".into(),
                "-hide_banner".into(),
                "-nostdin".into(),
                "-loglevel".into(),
                "error".into(),
                "-i".into(),
                rgb.display().to_string(),
                "-i".into(),
                mask.display().to_string(),
                "-filter_complex".into(),
                "[0:v]format=rgb24[rgb];[1:v]format=gray[m];[rgb][m]alphamerge,format=rgba[out]"
                    .into(),
                "-map".into(),
                "[out]".into(),
                "-frames:v".into(),
                "1".into(),
                tmp.display().to_string(),
            ];
            run_ffmpeg(ctx, &args, &format!("合成训练 RGBA（{name}）"))?;
            let _ = fs::remove_file(&out);
            fs::rename(&tmp, &out).map_err(|e| StageErr::Fail(e.to_string()))?;
        }
        let _ = fs::remove_dir_all(&undist_orig);
        let _ = fs::remove_dir_all(&undist_mask);
        let _ = fs::remove_dir_all(&orig_src);
        let _ = fs::remove_dir_all(&mask_src);
        ctx.log(
            task,
            "colmap",
            "训练图已恢复为 RGBA（背景透明，由训练 loss 屏蔽）",
        );
    }

    let reg = count_registered(&undist.join("sparse").join("0").join("images.bin"));
    if reg.unwrap_or(0) < 3 {
        return Err(StageErr::Fail(format!(
            "去畸变后只有 {} 张有效位姿（至少需要 3 张），请补拍后重试",
            reg.unwrap_or(0)
        )));
    }
    task.metrics.registered = reg;
    let msg = format!("注册 {} 张", reg.unwrap_or(0));
    ctx.log(task, "colmap", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

/// 读 PNG / JPEG 的像素尺寸（去畸变后的训练图只可能是这两种）。
fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let b = fs::read(path).ok()?;
    if b.len() >= 24 && b[0..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if b.len() >= 4 && b[0] == 0xff && b[1] == 0xd8 {
        let mut i = 2usize;
        while i + 3 < b.len() {
            if b[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = b[i + 1];
            if marker == 0xff {
                i += 1;
                continue;
            }
            i += 2;
            if marker == 0xd8 || marker == 0xd9 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                continue;
            }
            if i + 1 >= b.len() {
                break;
            }
            let len = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
            if len < 2 {
                break;
            }
            if matches!(marker, 0xc0 | 0xc1 | 0xc2 | 0xc3 | 0xc5 | 0xc6 | 0xc7 | 0xc9 | 0xca | 0xcb | 0xcd | 0xce | 0xcf) {
                if i + 7 <= b.len() {
                    let h = u16::from_be_bytes([b[i + 3], b[i + 4]]) as u32;
                    let w = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                    return (w > 0 && h > 0).then_some((w, h));
                }
                return None;
            }
            i += len;
        }
    }
    None
}

fn dataset_long_edge(images: &Path) -> Option<u32> {
    let mut first: Option<PathBuf> = None;
    for ent in fs::read_dir(images).ok()?.flatten() {
        let p = ent.path();
        if p.is_file() && is_image_ext(&p) {
            let is_png = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("png"))
                .unwrap_or(false);
            first = Some(p);
            if is_png {
                break;
            }
        }
    }
    let p = first?;
    let (w, h) = image_dimensions(&p)?;
    Some(w.max(h))
}

/// COLMAP `points3D.bin` 开头 8 字节是点数的 u64；OOOSplat 用它算
/// `max_splats = max(profile.max_splats, initial_sfm_points)`，避免把稀疏点裁掉。
fn sparse_point_count(dataset: &Path) -> u64 {
    let path = dataset.join("sparse").join("0").join("points3D.bin");
    let Ok(bytes) = fs::read(&path) else {
        return 0;
    };
    if bytes.len() < 8 {
        return 0;
    }
    u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]])
}

/// OOOSplat `pipeline/splat_budget/current.rs` 的动态 Splat 上限。
/// 新任务不再简单卡在 brushProfiles 的默认 maxSplats（50 万～150 万），而是按
/// 实际有效像素、平均 track 长度与档位系数算（Fast 0.2 / Balanced 0.3 / High 0.4），
/// 再套显存保护（每 1 GiB 显存 50 万 Splat），且不低于 SFM 初始点数。
struct BrushSplatBudget {
    sparse: u64,
    tracked: u64,
    observations: u64,
    effective_pixels: u64,
    max_edge: u32,
}

/// 统计 PNG 里 alpha > 0 的像素（Brush 的 RGBA 有效像素口径）。
fn png_effective_pixels(path: &Path) -> Option<(u32, u32, u64)> {
    let file = fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (color, depth) = reader.output_color_type();
    let (w, h) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if w == 0 || h == 0 {
        return None;
    }
    let has_alpha = matches!(
        color,
        png::ColorType::Rgba | png::ColorType::GrayscaleAlpha
    );
    if !has_alpha {
        return Some((w, h, u64::from(w) * u64::from(h)));
    }
    let size = reader.output_buffer_size()?;
    let mut buf = vec![0u8; size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let samples = color.samples() as usize;
    let sample_bytes = if matches!(depth, png::BitDepth::Sixteen) {
        2
    } else {
        1
    };
    let pixel_bytes = samples * sample_bytes;
    if pixel_bytes == 0 {
        return None;
    }
    let alpha_off = (samples - 1) * sample_bytes;
    let data = &buf[..frame.buffer_size()];
    let count = data
        .chunks_exact(pixel_bytes)
        .filter(|chunk| chunk[alpha_off] != 0)
        .count() as u64;
    Some((w, h, count))
}

fn read_u32_at(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let b = bytes.get(*pos..end)?;
    *pos = end;
    Some(u32::from_le_bytes(b.try_into().ok()?))
}

fn read_u64_at(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let end = pos.checked_add(8)?;
    let b = bytes.get(*pos..end)?;
    *pos = end;
    Some(u64::from_le_bytes(b.try_into().ok()?))
}

/// 解析 COLMAP images.bin：image_id -> (name, observations)。
fn colmap_registered_images(model: &Path) -> Option<Vec<(u32, String, u64)>> {
    let bytes = fs::read(model.join("images.bin")).ok()?;
    let mut pos = 0usize;
    let count = read_u64_at(&bytes, &mut pos)?;
    if count == 0 || count > 1_000_000 {
        return None;
    }
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let id = read_u32_at(&bytes, &mut pos)?;
        if bytes.get(pos..pos.checked_add(60)?).is_none() {
            return None;
        }
        pos += 60;
        let nul = bytes[pos..].iter().position(|&b| b == 0)?;
        let name = String::from_utf8(bytes[pos..pos + nul].to_vec()).ok()?;
        pos += nul + 1;
        let observations = read_u64_at(&bytes, &mut pos)?;
        let entries = observations.checked_mul(24)? as usize;
        if bytes.get(pos..pos.checked_add(entries)?).is_none() {
            return None;
        }
        pos += entries;
        out.push((id, name, observations));
    }
    if pos != bytes.len() {
        return None;
    }
    Some(out)
}

/// 解析 points3D.bin，按 OOOSplat 口径统计：总点数 / 有效 track 点数 / 观测数。
fn colmap_track_stats(
    model: &Path,
    registered: &std::collections::HashMap<u32, u64>,
) -> Option<(u64, u64, u64)> {
    let bytes = fs::read(model.join("points3D.bin")).ok()?;
    let mut pos = 0usize;
    let count = read_u64_at(&bytes, &mut pos)?;
    if count == 0 || count > 1_000_000 {
        return None;
    }
    let mut points = 0u64;
    let mut tracked = 0u64;
    let mut observations = 0u64;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..count {
        if bytes.get(pos..pos.checked_add(43)?).is_none() {
            return None;
        }
        pos += 43;
        let track_len = read_u64_at(&bytes, &mut pos)?;
        if track_len > 1_000_000 {
            return None;
        }
        let entries = (track_len as usize).checked_mul(8)?;
        if bytes.get(pos..pos.checked_add(entries)?).is_none() {
            return None;
        }
        seen.clear();
        let mut valid = 0u64;
        for _ in 0..track_len {
            let id = read_u32_at(&bytes, &mut pos)?;
            let idx = read_u32_at(&bytes, &mut pos)?;
            if registered
                .get(&id)
                .is_some_and(|n| u64::from(idx) < *n)
                && seen.insert(id)
            {
                valid += 1;
            }
        }
        points += 1;
        if valid > 0 {
            tracked += 1;
            observations += valid;
        }
    }
    if pos != bytes.len() || points == 0 || tracked == 0 || observations == 0 {
        return None;
    }
    Some((points, tracked, observations))
}

fn compute_brush_budget(dataset: &Path) -> Option<BrushSplatBudget> {
    let model = dataset.join("sparse").join("0");
    let images = colmap_registered_images(&model)?;
    let mut registered = std::collections::HashMap::new();
    let mut effective_pixels = 0u64;
    let mut max_edge = 0u32;
    for (id, name, observations) in images {
        registered.insert(id, observations);
        let path = dataset.join("images").join(&name);
        let (w, h, pixels) = png_effective_pixels(&path).or_else(|| {
            image_dimensions(&path).map(|(w, h)| (w, h, u64::from(w) * u64::from(h)))
        })?;
        effective_pixels = effective_pixels.checked_add(pixels)?;
        max_edge = max_edge.max(w.max(h));
    }
    let (sparse, tracked, observations) = colmap_track_stats(&model, &registered)?;
    Some(BrushSplatBudget {
        sparse,
        tracked,
        observations,
        effective_pixels,
        max_edge,
    })
}

fn dynamic_max_splats(
    budget: &BrushSplatBudget,
    quality: crate::model::Quality,
    max_resolution: u32,
    memory_mb: Option<u64>,
) -> Option<u32> {
    // OOOSplat current.rs：Fast 0.2 / Balanced 0.3 / High 0.4。
    let coefficient = match quality {
        crate::model::Quality::Fast => 0.2,
        crate::model::Quality::Balanced => 0.3,
        crate::model::Quality::Fine => 0.4,
    };
    let ratio = if max_resolution > 0 && budget.max_edge > max_resolution {
        let r = f64::from(max_resolution) / f64::from(budget.max_edge);
        r * r
    } else {
        1.0
    };
    let pixels = (budget.effective_pixels as f64 * ratio).round();
    if pixels <= 0.0 || budget.tracked == 0 || budget.observations < budget.tracked {
        return None;
    }
    // splat_budget.rs：TANGO_SCALE = 2_462_476 * 0.063_362_106。
    let tango = 2_462_476.0_f64 * 0.063_362_106_f64;
    let value = (coefficient
        * (tango * pixels * budget.tracked as f64 / budget.observations as f64).sqrt())
        .round();
    if !value.is_finite() || value < 1.0 || value > f64::from(u32::MAX) {
        return None;
    }
    let requested = value as u32;
    // current.rs：显存保护按每 GiB 50 万 Splat 估计。
    let hardware = memory_mb
        .filter(|&m| m > 0)
        .map(|m| (u128::from(m) * 500_000 / 1024).min(u128::from(u32::MAX)) as u32);
    let initial = budget.sparse.min(u64::from(u32::MAX)) as u32;
    Some(requested.min(hardware.unwrap_or(u32::MAX)).max(initial))
}

fn output_is_oom(o: &runner::Outcome) -> bool {
    if o.fatal
        .as_deref()
        .map(|f| f.contains("内存不足") || f.to_ascii_lowercase().contains("out of memory"))
        .unwrap_or(false)
    {
        return true;
    }
    o.tail.iter().any(|l| {
        let t = l.to_ascii_lowercase();
        t.contains("out of memory")
            || t.contains("outofmemory")
            || t.contains("out_of_device_memory")
            || t.contains("out_of_host_memory")
            || t.contains("内存不足")
            || t.contains("显存不足")
    })
}

/// OOOBrush 训练：按 OOOSplat `brushProfiles` 组参数，显存不足按 oomFallback 链降级重试。
fn run_brush(
    ctx: &Ctx,
    task: &mut Task,
    idx: usize,
    plan: &Plan,
    trainer: Trainer,
    dataset: &Path,
    model: &Path,
) -> (Result<runner::Outcome, String>, Option<PathBuf>) {
    let exe = ctx.engines.trainer_app(trainer).to_path_buf();
    let brush_out = model.join("brush");
    let source_long_edge = dataset_long_edge(&dataset.join("images")).unwrap_or(4_096);
    let sfm_points = sparse_point_count(dataset);
    // 补拍热启动：抽帧阶段冻结的原高斯会放到 dataset/init.ply，OOOBrush 自动读取它。
    let init_ply = dataset.join("init.ply");
    let init_points = if init_ply.is_file() {
        u64::from(ply_vertex_count(&init_ply).unwrap_or(0))
    } else {
        0
    };
    // OOOSplat 新任务按有效像素 + track 统计动态算 Splat 上限（不再固定卡 profile 默认值）。
    let splat_budget = compute_brush_budget(dataset);
    // 用户手填长边（或档位自身工作长边）是上限；降级 profile 只能更低
    let base_limit = if let Some(p) = &task.panorama {
        p.face_size
    } else if plan.long_side > 0 {
        plan.long_side
    } else {
        u32::MAX
    };
    let pano = task.panorama.clone();
    let gpu = planner::gpu_info();
    let pano_recipe = pano
        .as_ref()
        .map(|_| planner::panorama_brush_recipe(task.quality, gpu.max_memory_mb));
    let mut pano_cap_scale = 1.0_f64;
    let mut active = plan.clone();
    let mut attempt = 0u32;
    let mut last_reported = None;
    let mut last_push = Instant::now();
    loop {
        attempt += 1;
        let spec = active.brush_profile.spec();
        let profile_res = spec.max_resolution.unwrap_or(source_long_edge);
        let max_resolution = profile_res.min(base_limit).max(64);
        let dynamic_splats = splat_budget.as_ref().and_then(|b| {
            dynamic_max_splats(b, task.quality, max_resolution, gpu.max_memory_mb)
        });
        let max_splats = if let Some(r) = pano_recipe {
            // 全景：OOOSplat panorama_training.rs 的点预算只作上限，重训靠增长策略增密
            let cap = ((r.max_splats as f64 * pano_cap_scale).round() as u64).max(0);
            cap.max(sfm_points).min(u32::MAX as u64) as u32
        } else {
            dynamic_splats.unwrap_or_else(|| {
                (spec.max_splats as u64)
                    .max(sfm_points)
                    .min(u32::MAX as u64) as u32
            })
        };
        // OOOSplat 补拍：Splat 预算不得低于初始化点数（原高斯更密时不能越训越少）。
        let max_splats = max_splats.max(init_points.min(u32::MAX as u64) as u32);
        let growth_grad_threshold = pano_recipe
            .map(|r| r.growth_grad_threshold)
            .unwrap_or(spec.growth_grad_threshold);
        let growth_select_fraction = pano_recipe
            .map(|r| r.growth_select_fraction)
            .unwrap_or(spec.growth_select_fraction);
        let growth_stop_iter = pano_recipe
            .map(|r| r.growth_stop_iter)
            .unwrap_or(spec.growth_stop_iter);
        let refine_every = pano_recipe
            .map(|r| r.refine_every)
            .unwrap_or(active.refine_every);
        let _ = fs::remove_dir_all(&brush_out);
        if let Err(e) = fs::create_dir_all(&brush_out) {
            return (Err(e.to_string()), None);
        }
        if attempt > 1 {
            let msg = if pano.is_some() {
                format!(
                    "全景 OOOBrush 显存不足，重试（max-resolution {}px，max-splats {}）",
                    max_resolution, max_splats
                )
            } else {
                format!(
                    "显存不足，OOOBrush 降级到 profile {} 重试（max-resolution {}px，max-splats {}）",
                    active.brush_profile.key(),
                    max_resolution,
                    max_splats
                )
            };
            ctx.log(task, "train", &msg);
        } else {
            ctx.log(
                task,
                "train",
                &format!(
                    "OOOBrush{} profile {}：{} 迭代，max-resolution {}px，max-splats {}{}（SFM 初始点 {}{}），\
                     增密 threshold={} / fraction={} / stop={}，refine-every={}",
                    if pano.is_some() { "（全景配方）" } else { "" },
                    active.brush_profile.key(),
                    plan.iterations,
                    max_resolution,
                    max_splats,
                    if dynamic_splats.is_some() { "（OOOSplat 动态预算）" } else { "" },
                    sfm_points,
                    if init_points > 0 {
                        format!("，旧高斯初始化 {init_points} 点")
                    } else {
                        String::new()
                    },
                    growth_grad_threshold,
                    growth_select_fraction,
                    growth_stop_iter,
                    refine_every
                ),
            );
        }
        let mut spec_builder = Spec::new(&exe)
            .arg("--total-train-iters")
            .arg(plan.iterations.to_string())
            .arg("--max-resolution")
            .arg(max_resolution.to_string())
            .arg("--refine-every")
            .arg(refine_every.to_string())
            .arg("--max-splats")
            .arg(max_splats.to_string())
            .arg("--growth-grad-threshold")
            .arg(growth_grad_threshold.to_string())
            .arg("--growth-select-fraction")
            .arg(growth_select_fraction.to_string())
            .arg("--growth-stop-iter")
            .arg(growth_stop_iter.to_string())
            .arg("--export-every")
            .arg(plan.iterations.to_string())
            .arg("--export-path")
            .arg(brush_out.display().to_string())
            .arg("--export-name")
            .arg("final.ply.tmp")
            .arg(dataset.display().to_string())
            .env(
                "RUST_LOG",
                "info,brush_cli=info,brush_process=info,cubecl_wgpu=info,burn_wgpu=info",
            )
            .env("RUST_BACKTRACE", "1");
        // OOOSplat：Windows 单 NVIDIA 卡时明确指定 CubeCL 设备，避免选中核显/AMD 可切换卡
        if gpu.nvidia_count == 1 {
            spec_builder = spec_builder
                .env("CUBECL_WGPU_DEFAULT_DEVICE", "DiscreteGpu(0)")
                .env("DISABLE_LAYER_AMD_SWITCHABLE_GRAPHICS_1", "1");
        }
        let res = runner::run(&spec_builder, &ctx.cancel, |line| {
            if line.contains("Training progress:") {
                let field = |name: &str| -> Option<f64> {
                    line.split(&format!("{name}="))
                        .nth(1)
                        .and_then(|s| s.split_whitespace().next())
                        .and_then(|s| s.parse::<f64>().ok())
                };
                if let (Some(cur), Some(tot)) = (field("iteration"), field("total")) {
                    if tot > 0.0 {
                        let p = (cur / tot).clamp(0.0, 1.0);
                        let current = cur as u32;
                        let total = tot as u32;
                        if training_progress_due(
                            current,
                            total,
                            last_reported,
                            last_push.elapsed(),
                        ) {
                            last_reported = Some(current);
                            last_push = Instant::now();
                            task.metrics.iteration = Some(current);
                            ctx.set_stage(
                                task,
                                idx,
                                Some(p),
                                Some(format!("{current} / {total} 迭代")),
                            );
                        }
                    }
                }
                return;
            }
            if line.contains("PSNR") {
                if let Some(v) = line
                    .split("PSNR")
                    .last()
                    .and_then(|s| s.split_whitespace().find_map(|t| t.parse::<f64>().ok()))
                {
                    task.metrics.psnr = Some(v);
                    ctx.set_stage(task, idx, None, Some(format!("PSNR {v:.2} dB")));
                }
            }
        });
        match res {
            Ok(o) if o.cancelled => return (Ok(o), None),
            Ok(o) if o.code == 0 => {
                return (Ok(o), Some(brush_out.join("final.ply.tmp")));
            }
            Ok(o) => {
                if output_is_oom(&o) {
                    if pano.is_none() {
                        if let Some(next) = active.brush_profile.spec().oom_fallback {
                            if attempt < 5 {
                                active = active.with_profile(next);
                                continue;
                            }
                        }
                    } else if pano_cap_scale > 0.3 && attempt < 4 {
                        pano_cap_scale *= 0.5;
                        ctx.log(
                            task,
                            "train",
                            &format!(
                                "全景 OOOBrush 显存不足，max-splats 上限降为 {:.0}% 后重试",
                                pano_cap_scale * 100.0
                            ),
                        );
                        continue;
                    }
                }
                return (Ok(o), None);
            }
            Err(e) => return (Err(e), None),
        }
    }
}

fn stage_train(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let trainer = ctx.engines.pick_trainer(task);
    let mut plan = Plan::for_task(task);
    if task.overrides.iterations.is_none() {
        plan = plan.with_trainer(task.quality, trainer);
        if trainer == Trainer::Brush {
            if let Some(cfg) = &task.panorama {
                // OOOSplat presets/panorama_training.rs：全景走独立步数，避免沿用普通构图配方
                let recipe =
                    planner::panorama_brush_recipe(task.quality, planner::gpu_info().max_memory_mb);
                plan.iterations = recipe.total_steps;
                plan.long_side = cfg.face_size;
            }
        }
    }
    let dataset = training_dataset_dir(task);
    let model = model_dir(task);
    if !dataset
        .join("sparse")
        .join("0")
        .join("cameras.bin")
        .is_file()
    {
        return Err(StageErr::Fail("缺少训练数据集，先跑位姿解算".into()));
    }
    let reg = count_registered(&dataset.join("sparse").join("0").join("images.bin")).unwrap_or(0);
    if let Some(cfg) = &task.panorama {
        let poses = reg / 6;
        if poses < 3 {
            return Err(StageErr::Fail(format!(
                "全景位姿只注册了 {poses} 张（至少需要 3 张），无法训练；请点「位姿解算」的 ↻ 重跑"
            )));
        }
        ctx.log(
            task,
            "train",
            &format!(
                "全景训练集：{poses} 个 ERP 位姿 → {reg} 个针孔面（{}×{}）",
                cfg.face_size, cfg.face_size
            ),
        );
    } else if reg < 3 {
        return Err(StageErr::Fail(format!(
            "位姿解算只注册了 {reg} 张（至少需要 3 张），无法训练；请点「位姿解算」的 ↻ 重跑"
        )));
    }
    if let Some((iter, ply)) = latest_point_cloud(&model) {
        if iter >= plan.iterations {
            task.metrics.iteration = Some(iter);
            task.outputs.splat = Some(ply.display().to_string());
            let msg = format!("复用已有训练结果（{iter} 迭代）");
            ctx.log(task, "train", &msg);
            ctx.set_stage(task, idx, Some(1.0), Some(msg));
            return Ok(());
        }
    }
    let resume = latest_checkpoint(&model).filter(|(iter, _)| *iter < plan.iterations);

    ctx.engines
        .require_trainer(trainer)
        .map_err(StageErr::Fail)?;
    fs::create_dir_all(&model).map_err(|e| StageErr::Fail(e.to_string()))?;

    let how = match trainer {
        Trainer::S2d => format!("{} 迭代，降采样 {}x", plan.iterations, plan.resolution),
        Trainer::Brush => format!(
            "{} 迭代，profile {}（OOOSplat 自动优化档 / OOOBrush 增密剪枝）",
            plan.iterations,
            plan.brush_profile.key()
        ),
    };
    ctx.log(task, "train", &format!("{} 训练：{how}", trainer.label()));
    if trainer == Trainer::Brush {
        if let Some(info) = task.reshoot.clone().filter(|r| r.warm_start) {
            let src = reshoot_dir(task).join("init-source.ply");
            let init = dataset.join("init.ply");
            if src.is_file() {
                link_or_copy(&src, &init).map_err(StageErr::Fail)?;
                let pts = ply_vertex_count(&init).unwrap_or(0);
                ctx.log(
                    task,
                    "train",
                    &format!(
                        "补拍热启动：载入原任务「{}」高斯初始化（{} 点），按当前档位正常重训",
                        info.source_name, pts
                    ),
                );
            } else {
                ctx.log(task, "train", "补拍快照里没有原高斯，改用 SFM 稀疏点冷启动");
            }
        }
    }
    task.metrics.total_iterations = Some(plan.iterations);
    task.metrics.trainer = Some(trainer.key().to_string());
    if let Some((iteration, _)) = &resume {
        task.metrics.iteration = Some(*iteration);
        ctx.log(task, "train", &format!("从检查点 {iteration} 继续训练"));
    }

    let mut last_reported = None;
    let mut last_push = Instant::now();
    let mut brush_ply: Option<PathBuf> = None;
    let res = match trainer {
        Trainer::S2d => {
            let app = ctx.engines.trainer_app(trainer).to_path_buf();
            let train_py = app.join("train.py");
            let spec = Spec::new(&ctx.engines.python)
                .arg("-u")
                .arg(train_py.display().to_string())
                .arg("-s")
                .arg(dataset.display().to_string())
                .arg("-m")
                .arg(model.display().to_string())
                .arg("--iterations")
                .arg(plan.iterations.to_string())
                .arg("-r")
                .arg(plan.resolution.to_string())
                .arg("--sh_degree")
                .arg(plan.max_sh_degree.to_string());
            let mut spec = spec.arg("--checkpoint_iterations");
            for iteration in plan.checkpoint_iterations() {
                spec = spec.arg(iteration.to_string());
            }
            if let Some((_, checkpoint)) = &resume {
                spec = spec
                    .arg("--start_checkpoint")
                    .arg(checkpoint.display().to_string());
            }
            let spec = spec.cwd(&app).env("PYTHONUNBUFFERED", "1");
            runner::run(&spec, &ctx.cancel, |line| {
                // tqdm: "Training progress:  45%|####  | 13500/30000 [02:11<04:00, 51.3it/s]"
                if line.contains("Training progress") || line.contains("it/s]") {
                    if let Some((cur, tot)) = parse_pair(&line) {
                        let p = (cur / tot).clamp(0.0, 1.0);
                        let current = cur as u32;
                        let total = tot as u32;
                        if training_progress_due(current, total, last_reported, last_push.elapsed())
                        {
                            last_reported = Some(current);
                            last_push = Instant::now();
                            task.metrics.iteration = Some(current);
                            ctx.set_stage(
                                task,
                                idx,
                                Some(p),
                                Some(format!("{current} / {total} 迭代")),
                            );
                        }
                    }
                    return;
                }
                if line.contains("PSNR") {
                    if let Some(v) = line
                        .split("PSNR")
                        .last()
                        .and_then(|s| s.split_whitespace().find_map(|t| t.parse::<f64>().ok()))
                    {
                        task.metrics.psnr = Some(v);
                        ctx.set_stage(task, idx, None, Some(format!("PSNR {v:.2} dB")));
                    }
                }
            })
        }
        Trainer::Brush => {
            let (res, produced) = run_brush(ctx, task, idx, &plan, trainer, &dataset, &model);
            brush_ply = produced;
            res
        }
    };

    match res {
        Ok(o) if o.cancelled => return Err(StageErr::Cancel),
        Ok(o) if o.code != 0 => {
            let oom = o
                .fatal
                .as_deref()
                .map(|f| f.contains("内存不足"))
                .unwrap_or(false)
                || o.tail
                    .iter()
                    .any(|l| l.to_ascii_lowercase().contains("out of memory"));
            let base = match trainer {
                Trainer::S2d => "2DGS 训练失败",
                Trainer::Brush => "OOOBrush 训练失败",
            };
            let hint = if oom {
                format!("{base}：显存/内存不足（调小训练长边或换快速档）")
            } else if let Some(detail) = last_error_line(&o.tail) {
                format!("{base}：{detail}")
            } else {
                match trainer {
                    Trainer::S2d => "2DGS 训练失败（显存不够换快速档，PSNR 不涨大概率位姿有问题）",
                    Trainer::Brush => {
                        "OOOBrush 训练失败（显存不够就调小训练长边，或换快速档；确认显卡/驱动支持 Vulkan 或 D3D12）"
                    }
                }
                .to_string()
            };
            return Err(died(ctx, task, "train", &hint, &o));
        }
        Ok(_) => {}
        Err(e) => return Err(StageErr::Fail(e)),
    }

    // OOOBrush 导出的是 model/brush/final.ply.tmp，统一落到跟 2DGS 一样的
    // work/train/point_cloud/iteration_N/point_cloud.ply，后面的复用/发布/报告全不用改。
    if let Some(produced) = brush_ply {
        if !produced.is_file() {
            return Err(StageErr::Fail(format!(
                "训练结束但没找到 {}",
                produced.display()
            )));
        }
        let dest_dir = model
            .join("point_cloud")
            .join(format!("iteration_{}", plan.iterations));
        fs::create_dir_all(&dest_dir).map_err(|e| StageErr::Fail(e.to_string()))?;
        let dest = dest_dir.join("point_cloud.ply");
        let tmp = dest_dir.join("point_cloud.ply.tmp");
        fs::copy(&produced, &tmp).map_err(|e| StageErr::Fail(format!("复制高斯失败：{e}")))?;
        let _ = fs::remove_file(&dest);
        fs::rename(&tmp, &dest).map_err(|e| StageErr::Fail(e.to_string()))?;
    }

    let (iter, ply) = latest_point_cloud(&model)
        .ok_or_else(|| StageErr::Fail("训练结束但没找到 point_cloud.ply".into()))?;
    task.metrics.iteration = Some(iter);
    // 原子发布：先落到 out 的临时名，再改名
    let out_dir = out(task);
    fs::create_dir_all(&out_dir).map_err(|e| StageErr::Fail(e.to_string()))?;
    let final_ply = out_dir.join("splat.ply");
    let tmp_ply = out_dir.join("splat.ply.tmp");
    fs::copy(&ply, &tmp_ply).map_err(|e| StageErr::Fail(format!("复制高斯失败：{e}")))?;
    let _ = fs::remove_file(&final_ply);
    fs::rename(&tmp_ply, &final_ply).map_err(|e| StageErr::Fail(e.to_string()))?;
    task.outputs.splat = Some(final_ply.display().to_string());

    let msg = format!(
        "{iter} 迭代，{}",
        human_size(fs::metadata(&final_ply).map(|m| m.len()).unwrap_or(0))
    );
    ctx.log(task, "train", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

fn stage_mesh(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let plan = Plan::for_task(task);
    let out_dir = out(task);
    let final_mesh = out_dir.join("mesh.ply");
    if final_mesh.is_file() {
        task.outputs.mesh = Some(final_mesh.display().to_string());
        let msg = "复用已有网格".to_string();
        ctx.log(task, "mesh", &msg);
        ctx.set_stage(task, idx, Some(1.0), Some(msg));
        return Ok(());
    }
    // 出网格靠的是 surfel 的法向 + 深度图，OOOBrush 的椭球没有可靠法向
    let trainer = ctx.engines.pick_trainer(task);
    if !trainer.makes_mesh() && task.mode == Mode::Image {
        return Err(StageErr::Fail(format!(
            "这次训练用的是 {}，它没有可用的法向场，出不了网格。要网格就把「出网格」勾上（会自动走 2DGS），或者在训练参数里手选 2DGS 后从头重跑训练。",
            trainer.label()
        )));
    }
    fs::create_dir_all(&out_dir).map_err(|e| StageErr::Fail(e.to_string()))?;

    let source = PathBuf::from(&task.source_dir);
    let cloud = if task.mode == Mode::Fused {
        pick_cloud(&source)
    } else {
        None
    };

    if let Some(cloud_path) = cloud {
        // 点云定几何：Poisson 重建，影像那条线只负责颜色
        let ext = cloud_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "ply" | "pcd" | "xyz" | "pts") {
            return Err(StageErr::Fail(format!(
                "点云是 .{ext}，先用 CloudCompare 转成 .ply 或 .pcd 再进来"
            )));
        }
        let shim = ctx.engines.root.join("gauss/shim/mesh_from_cloud.py");
        if !shim.is_file() {
            return Err(StageErr::Fail(format!(
                "缺少点云建模脚本：{}",
                shim.display()
            )));
        }
        ctx.log(
            task,
            "mesh",
            &format!("点云 Poisson 重建（体素 {} m）", plan.cloud_voxel),
        );
        let tmp = out_dir.join("mesh.build.ply"); // open3d 靠扩展名选格式，别取 .tmp
        let spec = Spec::new(&ctx.engines.python)
            .arg("-u")
            .arg(shim.display().to_string())
            .arg("--cloud")
            .arg(cloud_path.display().to_string())
            .arg("--out")
            .arg(tmp.display().to_string())
            .arg("--voxel")
            .arg(plan.cloud_voxel.to_string())
            .arg("--depth")
            .arg(plan.poisson_depth.to_string())
            .cwd(&ctx.engines.gauss_app)
            .env("PYTHONUNBUFFERED", "1");

        let mut progress_seen: Vec<String> = Vec::new();
        let res = runner::run(&spec, &ctx.cancel, |line| {
            if line.starts_with('{') {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    if let Some(p) = v.get("progress").and_then(|p| p.as_f64()) {
                        let detail = v
                            .get("stage")
                            .and_then(|s| s.as_str())
                            .unwrap_or("重建")
                            .to_string();
                        ctx.set_stage(task, idx, Some(p), Some(detail));
                    }
                }
                return;
            }
            progress_seen.push(line.to_string());
            if progress_seen.len() > 400 {
                progress_seen.remove(0);
            }
            ctx.log(task, "mesh", line);
        });
        match res {
            Ok(o) if o.cancelled => return Err(StageErr::Cancel),
            Ok(o) if o.code != 0 => {
                return Err(died(
                    ctx,
                    task,
                    "mesh",
                    "点云重建失败（点云太稀或法线算不出来，先在 CloudCompare 里降采样看看）",
                    &o,
                ))
            }
            Ok(_) => {}
            Err(e) => return Err(StageErr::Fail(e)),
        }
        let _ = fs::remove_file(&final_mesh);
        fs::rename(&tmp, &final_mesh).map_err(|e| StageErr::Fail(e.to_string()))?;
    } else {
        // 纯照片：2DGS 渲染深度图 → TSDF 融合 → marching cubes
        let model = model_dir(task);
        let dataset = training_dataset_dir(task);
        let (iter, _) = latest_point_cloud(&model)
            .ok_or_else(|| StageErr::Fail("还没训练出高斯，先跑训练".into()))?;
        let render_py = ctx.engines.gauss_app.join("render.py");
        // render.py 自己不会建这套输出目录（skip_train/skip_test 时直接写文件），
        // 少了它 Open3D 只会安静地写失败，最后报"没找到融合结果"
        let fuse_dir = model.join("train").join(format!("ours_{iter}"));
        fs::create_dir_all(&fuse_dir).map_err(|e| StageErr::Fail(e.to_string()))?;
        let arg = |v: f64| v.to_string();

        // 体素跟着场景尺度走：档位里的数字是「小件/桌面尺度」调出来的，换成几十米的杆塔
        // 同样 5 mm 会把内存吃到几十 GB。这里按点云对角线折算，再用档位系数微调
        let base_voxel = adaptive_voxel(task, &plan);
        ctx.log(
            task,
            "mesh",
            &format!(
                "场景尺度 → 体素 {base_voxel:.4} m（档位底线 {:.4} m）",
                plan.voxel_size
            ),
        );

        // TSDF 的内存是按体素走的：爆了就自动放宽体素重试，别让用户自己猜参数
        let mut last: Option<(runner::Outcome, f64)> = None;
        for mult in [1.0_f64, 2.0, 3.5] {
            let voxel = base_voxel * mult;
            let sdf = (voxel * 4.0).min(plan.sdf_trunc * mult);
            let spec = Spec::new(&ctx.engines.python)
                .arg("-u")
                .arg(render_py.display().to_string())
                .arg("-m")
                .arg(model.display().to_string())
                .arg("-s")
                .arg(dataset.display().to_string())
                .arg("--iteration")
                .arg(iter.to_string())
                .arg("--skip_test")
                .arg("--skip_train")
                .arg("--depth_ratio")
                .arg("0")
                .arg("--voxel_size")
                .arg(arg(voxel))
                .arg("--sdf_trunc")
                .arg(arg(sdf))
                .arg("--depth_trunc")
                .arg(arg(plan.depth_trunc))
                .cwd(&ctx.engines.gauss_app)
                .idle_timeout(std::time::Duration::from_secs(20 * 60)) // 20 分钟没输出就是卡死
                .env("PYTHONUNBUFFERED", "1");

            ctx.log(
                task,
                "mesh",
                &format!(
                    "TSDF 融合：voxel {} m / sdf_trunc {} m{}",
                    voxel,
                    sdf,
                    if mult > 1.0 {
                        format!(
                            "（内存不足后第 {} 次放宽）",
                            if mult == 2.0 { 1 } else { 2 }
                        )
                    } else {
                        String::new()
                    }
                ),
            );

            let frames = count_depth_frames(task);
            let res = runner::run(&spec, &ctx.cancel, |line| {
                if line.contains("export training images") {
                    ctx.set_stage(task, idx, Some(0.2), Some("渲染深度图".into()));
                } else if line.contains("export mesh") {
                    ctx.set_stage(task, idx, Some(0.7), Some("TSDF 融合".into()));
                } else if let Some(done) = tsdf_progress(line, frames) {
                    // 融合是这儿最慢的一段，把 60/90 这种进度摊到 0.7~0.93
                    ctx.set_stage(
                        task,
                        idx,
                        Some(0.7 + 0.23 * done),
                        Some(format!("TSDF 融合 {:.0}%", done * 100.0)),
                    );
                } else if line.contains("mesh saved at") {
                    ctx.set_stage(task, idx, Some(0.95), Some("网格已输出".into()));
                } else if line.contains("估算包围球") || line.contains("bounding radius") {
                    ctx.set_stage(task, idx, Some(0.18), Some("估算场景尺度".into()));
                }
                ctx.log(task, "mesh", line);
            });

            match res {
                Ok(o) if o.cancelled => return Err(StageErr::Cancel),
                Ok(o) if o.code == 0 => {
                    last = None;
                    break;
                }
                Ok(o) => {
                    let oom = o
                        .fatal
                        .as_deref()
                        .map(|f| f.contains("内存"))
                        .unwrap_or(false)
                        || o.tail.iter().any(|l| {
                            let l = l.to_ascii_lowercase();
                            l.contains("memoryerror") || l.contains("bad allocation")
                        });
                    ctx.log(
                        task,
                        "mesh",
                        &format!(
                            "这一轮失败（退出码 {}）{}",
                            o.code,
                            o.fatal.as_deref().unwrap_or("")
                        ),
                    );
                    last = Some((o, mult));
                    if oom && mult < 3.5 {
                        ctx.log(task, "mesh", "判定为内存不足，放宽体素再来一次");
                        continue;
                    }
                    break;
                }
                Err(e) => return Err(StageErr::Fail(e)),
            }
        }
        if let Some((o, mult)) = last {
            let oom = o
                .fatal
                .as_deref()
                .map(|f| f.contains("内存"))
                .unwrap_or(false)
                || o.tail.iter().any(|l| {
                    let l = l.to_ascii_lowercase();
                    l.contains("memoryerror") || l.contains("bad allocation")
                });
            let msg = if oom {
                format!(
                    "TSDF 融合内存不足（体素已经放宽到 {:.3} m 仍然失败）：这个任务要么在内存更大的机器上跑，\
                     要么只出高斯不勾「出网格」",
                    base_voxel * mult
                )
            } else {
                "TSDF 融合失败（网格破一般是 depth_trunc 不对，换精细档或调参重跑）".into()
            };
            return Err(died(ctx, task, "mesh", &msg, &o));
        }

        let produced = model
            .join("train")
            .join(format!("ours_{iter}"))
            .join("fuse_post.ply");
        if !produced.is_file() {
            return Err(StageErr::Fail(format!(
                "没找到融合结果：{}",
                produced.display()
            )));
        }
        let tmp = out_dir.join("mesh.ply.tmp");
        fs::copy(&produced, &tmp).map_err(|e| StageErr::Fail(format!("复制网格失败：{e}")))?;
        let _ = fs::remove_file(&final_mesh);
        fs::rename(&tmp, &final_mesh).map_err(|e| StageErr::Fail(e.to_string()))?;
    }

    task.outputs.mesh = Some(final_mesh.display().to_string());
    let size = fs::metadata(&final_mesh).map(|m| m.len()).unwrap_or(0);
    let msg = format!("网格 {}", human_size(size));
    ctx.log(task, "mesh", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

fn stage_tiles(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let plan = Plan::for_task(task);
    let out_dir = out(task);
    let tiles_root = out_dir.join("tiles");
    fs::create_dir_all(&tiles_root).map_err(|e| StageErr::Fail(e.to_string()))?;

    // 1) 高斯切 3D Tiles（SPZ + KHR_gaussian_splatting）
    let splat_src = task
        .outputs
        .splat
        .clone()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| latest_point_cloud(&model_dir(task)).map(|(_, p)| p))
        .ok_or_else(|| StageErr::Fail("没有高斯 ply，先跑训练".into()))?;

    let splat_tiles = tiles_root.join("splat");
    let done_marker = splat_tiles.join("tileset.json");
    // 切片用的 3D 版本只是中间产物，不要把 task.outputs.splat 改指向它：
    // 否则导出切片时视口看到 splat 路径变了，会白重新加载一遍。
    let splat_3d = out_dir.join("splat_3d.ply");
    let tiler_src = if !done_marker.is_file() {
        if splat_src == splat_3d {
            // 旧工程里 outputs.splat 已经指到 splat_3d.ply，直接拿来切
            splat_src.clone()
        } else {
            // 2DGS 存的是 2D 高斯（只有 scale_0/1），gotiler 直接拒收，先补 scale_2
            let shim = ctx.engines.root.join("gauss/shim/splat_2d_to_3d.py");
            if !shim.is_file() {
                return Err(StageErr::Fail(format!(
                    "缺少 2D→3D 高斯转换脚本：{}",
                    shim.display()
                )));
            }
            ctx.log(task, "tiles", "2D 高斯补 3D（补 scale_2）");
            ctx.set_stage(task, idx, Some(0.02), Some("转换高斯格式".into()));
            let spec = Spec::new(&ctx.engines.python)
                .arg("-u")
                .arg(shim.display().to_string())
                .arg("--in")
                .arg(splat_src.display().to_string())
                .arg("--out")
                .arg(splat_3d.display().to_string())
                .cwd(&ctx.engines.gauss_app);
            match runner::run(&spec, &ctx.cancel, |line| {
                if !line.trim().is_empty() {
                    ctx.log(task, "tiles", line);
                }
            }) {
                Ok(o) if o.cancelled => return Err(StageErr::Cancel),
                Ok(o) if o.code != 0 => {
                    return Err(died(ctx, task, "tiles", "高斯格式转换失败", &o));
                }
                Ok(_) => {}
                Err(e) => return Err(StageErr::Fail(e)),
            }
            if !splat_3d.is_file() {
                return Err(StageErr::Fail("转换没产出 splat_3d.ply".into()));
            }
            splat_3d.clone()
        }
    } else {
        splat_3d.clone()
    };
    if !done_marker.is_file() {
        ctx.log(task, "tiles", "高斯切片（SPZ + 3D Tiles 1.1）");
        let spec = Spec::new(&ctx.engines.tiler)
            .arg("splats")
            .arg(tiler_src.display().to_string())
            .arg("-o")
            .arg(splat_tiles.display().to_string())
            .arg("--splats-per-tile")
            .arg(plan.splats_per_tile.to_string())
            .arg("--max-sh-degree")
            .arg(plan.max_sh_degree.to_string())
            // COLMAP / OpenCV 约定：y 轴朝下
            .arg("--input-up-axis")
            .arg("-y")
            .arg("--no-preview")
            .arg("--plain");
        let mut pct = 0.0f64;
        ctx.set_stage(task, idx, None, Some("高斯切片".into()));
        let res = runner::run(&spec, &ctx.cancel, |line| {
            if let Some((a, b)) = parse_pair(line) {
                let p = (a / b).clamp(0.0, 1.0);
                if (p - pct).abs() >= 0.02 {
                    pct = p;
                    ctx.set_stage(
                        task,
                        idx,
                        Some(0.05 + 0.55 * p),
                        Some(format!("高斯切片 {:.0}%", p * 100.0)),
                    );
                }
            } else {
                ctx.log(task, "tiles", line);
            }
        });
        match res {
            Ok(o) if o.cancelled => return Err(StageErr::Cancel),
            Ok(o) if o.code != 0 => {
                return Err(died(ctx, task, "tiles", "高斯切片失败", &o));
            }
            Ok(_) => {}
            Err(e) => return Err(StageErr::Fail(e)),
        }
        if !done_marker.is_file() {
            return Err(StageErr::Fail("切片器没写出 tileset.json".into()));
        }
    } else {
        ctx.log(task, "tiles", "复用已有高斯 tileset");
    }
    task.outputs.tiles = Some(done_marker.display().to_string());

    // 2) 有点云就再切一套点云 tiles（fused 模式）
    if task.mode == Mode::Fused {
        let source = PathBuf::from(&task.source_dir);
        if let Some(cloud) = pick_cloud(&source) {
            let cloud_tiles = tiles_root.join("cloud");
            let marker = cloud_tiles.join("tileset.json");
            if !marker.is_file() {
                ctx.log(task, "tiles", "点云切片");
                // pcloud 子命令没有 --no-preview（只有 splats 有），别照抄
                let spec = Spec::new(&ctx.engines.tiler)
                    .arg("pcloud")
                    .arg(cloud.display().to_string())
                    .arg("-o")
                    .arg(cloud_tiles.display().to_string())
                    .arg("--crs")
                    .arg("local")
                    .arg("--plain");
                let res = runner::run(&spec, &ctx.cancel, |line| {
                    ctx.set_stage(task, idx, Some(0.7), Some("点云切片".into()));
                    ctx.log(task, "tiles", line);
                });
                match res {
                    Ok(o) if o.cancelled => return Err(StageErr::Cancel),
                    Ok(o) if o.code != 0 => {
                        // 点云切片失败不致命，高斯那套已经可用
                        ctx.log(task, "tiles", "点云切片失败，跳过（高斯 tileset 仍可用）");
                    }
                    Ok(_) => {
                        if marker.is_file() {
                            task.outputs.cloud_tiles = Some(marker.display().to_string());
                        }
                    }
                    Err(e) => {
                        ctx.log(task, "tiles", &format!("点云切片异常：{e}"));
                    }
                }
            } else {
                task.outputs.cloud_tiles = Some(marker.display().to_string());
            }
        }
    }

    // 3) 有网格就再合成一套：高斯 tileset + mesh.glb 挂到同一个总 tileset 下，
    //    Cesium 里一个 tileset 就能同时看到高斯和精细网格
    if task.options.mesh {
        if let Some(mesh_ply) = task.outputs.mesh.clone() {
            if Path::new(&mesh_ply).is_file() {
                ctx.set_stage(task, idx, Some(0.9), Some("合并网格瓦片".into()));
                match merge_tileset(task, &splat_tiles, Path::new(&mesh_ply)) {
                    Ok((path, vc, tc, size)) => {
                        ctx.log(
                            task,
                            "tiles",
                            &format!(
                                "合并 tileset：网格 {} 万顶点 / {} 万三角，glb {}",
                                vc / 10_000,
                                tc / 10_000,
                                human_size(size)
                            ),
                        );
                        task.outputs.merged_tiles = Some(path);
                    }
                    Err(e) => ctx.log(
                        task,
                        "tiles",
                        &format!("合并 tileset 失败（单套 tileset 不受影响）：{e}"),
                    ),
                }
            }
        }
    }

    let msg = if task.outputs.merged_tiles.is_some() {
        "高斯 + 网格合并 tileset".to_string()
    } else if task.outputs.cloud_tiles.is_some() {
        "高斯 + 点云两套 tileset".to_string()
    } else {
        "高斯 tileset".to_string()
    };
    ctx.log(task, "tiles", &msg);
    ctx.set_stage(task, idx, Some(1.0), Some(msg));
    Ok(())
}

/// 导出前按需切片：只跑 tiles 阶段，不改任务其余阶段状态；
/// 进度写回 project.json 并通过 task://update 推给界面，前端据此画进度条。
pub fn run_slice(ctx: &Ctx, task: &mut Task) -> Result<(), String> {
    let idx = task
        .stage_index("tiles")
        .ok_or_else(|| "任务没有切片阶段".to_string())?;
    {
        let s = &mut task.stages[idx];
        s.status = StageStatus::Running;
        s.progress = Some(0.0);
        s.started_at = Some(now_ms());
        s.finished_at = None;
        s.detail = None;
    }
    ctx.log(task, "tiles", "—— 切片（导出前按需执行） ——");
    ctx.persist(task);
    match stage_tiles(ctx, task, idx) {
        Ok(()) => {
            {
                let s = &mut task.stages[idx];
                s.status = StageStatus::Done;
                s.progress = Some(1.0);
                s.finished_at = Some(now_ms());
            }
            ctx.persist(task);
            Ok(())
        }
        Err(StageErr::Cancel) => {
            {
                let s = &mut task.stages[idx];
                s.status = StageStatus::Pending;
                s.progress = None;
                s.detail = Some("已取消".into());
            }
            ctx.log(task, "tiles", "已取消");
            ctx.persist(task);
            Err("切片已取消".into())
        }
        Err(StageErr::Fail(msg)) => {
            {
                let s = &mut task.stages[idx];
                s.status = StageStatus::Failed;
                s.finished_at = Some(now_ms());
                s.detail = Some(msg.clone());
            }
            ctx.log(task, "tiles", &format!("失败：{msg}"));
            ctx.persist(task);
            Err(msg)
        }
    }
}

/// 算网格要平移多少才能跟高斯瓦片重合。
///
/// 切片器写瓦片时会把高斯点从 COLMAP 坐标挪到它自己的原点（纯平移，朝向不变），
/// 网格如果还待在 COLMAP 坐标里就会偏出几米。两边都是同一场景、同一朝向、
/// 只差平移，所以拿"两边瓦片的 aabb 中心之差"当平移量最稳，
/// 不依赖切片器内部怎么定原点。比较时必须都用瓦片局部坐标 —— 高斯瓦片根节点上
/// 那个旋转矩阵是被 tileset 的 root transform 抵掉的，不能重复算一次。
fn align_shift(splat_tiles: &Path, splat: &serde_json::Value, mesh_ply: &Path) -> Option<[f64; 3]> {
    // 找第一个带 content 的高斯瓦片（通常是 root 自己的粗瓦片）
    fn first_content(v: &serde_json::Value) -> Option<String> {
        if let Some(u) = v.pointer("/content/uri").and_then(|x| x.as_str()) {
            return Some(u.to_string());
        }
        v.get("children")?
            .as_array()?
            .iter()
            .find_map(first_content)
    }
    let uri = first_content(splat.get("root")?)?;
    if uri.ends_with(".json") {
        return None;
    }
    let splat_aabb = crate::glb::glb_positions_aabb(&splat_tiles.join(&uri), false)?;

    let mesh = crate::glb::read_ply(mesh_ply).ok()?;
    let m = crate::glb::yup_aabb(mesh.aabb);

    let mut shift = [0.0; 3];
    for k in 0..3 {
        let sc = (splat_aabb[k] + splat_aabb[k + 3]) / 2.0;
        let mc = (m[k] + m[k + 3]) / 2.0;
        shift[k] = sc - mc;
    }
    Some(shift)
}

/// 把高斯 tileset 和网格 glb 合成一个总 tileset。
///
/// 做法是把原来的高斯 root 内联进新 root：高斯 root 上的 `transform`
/// （切片器默认把局部坐标挂到 ECEF `6378137,0,0` 那个点）提到新 root 上，
/// 高斯的那几个瓦片改成指向 `../splat/data/*.glb`，网格 glb 作为兄弟瓦片。
/// 这样高斯和网格共享同一个变换，在 Cesium 里是重合的；只加一个地址就能都出来。
/// 网格没做八叉树切片，很大时首屏会重，等自研切片器接上再换。
fn merge_tileset(
    task: &Task,
    splat_tiles: &Path,
    mesh_ply: &Path,
) -> Result<(String, usize, usize, u64), String> {
    let merged_dir = out(task).join("tiles").join("merged");
    fs::create_dir_all(&merged_dir).map_err(|e| format!("建合并目录失败：{e}"))?;
    let glb_path = merged_dir.join("mesh.glb");

    let raw = fs::read_to_string(splat_tiles.join("tileset.json"))
        .map_err(|e| format!("读高斯 tileset 失败：{e}"))?;
    let splat: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析高斯 tileset 失败：{e}"))?;
    let splat_root = splat.get("root").cloned().unwrap_or_else(|| json!({}));

    // 切片器会把高斯点整体平移到它自己的原点，网格得跟着挪，否则合并后在 Cesium 里错开。
    // 平移量直接用两边 glb 的实际 aabb 中心差算，不猜切片器内部逻辑。
    let shift = align_shift(splat_tiles, &splat, mesh_ply).unwrap_or([0.0; 3]);
    let (vc, tc, size, aabb) = crate::glb::ply_to_glb_in(mesh_ply, &glb_path, shift)?;
    // 记下来，单独导出网格 glb 时也要用同一份平移，导出件才能跟高斯重合
    let _ = fs::write(
        merged_dir.join("align.json"),
        serde_json::to_string_pretty(&json!({
            "shift": shift,
            "unit": "米（Y-up，切片器局部坐标系）"
        }))
        .unwrap_or_default(),
    );

    let splat_bv = splat_root.get("boundingVolume").cloned().unwrap_or_else(
        || json!({ "box": [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] }),
    );
    let splat_ge = splat_root
        .get("geometricError")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    // 高斯的瓦片搬过来时，content 的相对路径要重写到 ../splat/ 下
    fn rewrite_uris(mut v: serde_json::Value) -> serde_json::Value {
        if let Some(uri) = v.pointer("/content/uri").and_then(|u| u.as_str()) {
            let abs = format!("../splat/{uri}");
            v["content"]["uri"] = json!(abs);
        }
        if let Some(kids) = v.get_mut("children").and_then(|c| c.as_array_mut()) {
            let old = std::mem::take(kids);
            *kids = old.into_iter().map(rewrite_uris).collect();
        }
        v
    }

    // 高斯 root 自带的 transform 提到最外层；内联的瓦片不能再带一次，否则重复平移
    let mut splat_tile = rewrite_uris(splat_root.clone());
    if let Some(obj) = splat_tile.as_object_mut() {
        obj.remove("transform");
    }
    // 原来 root 上的 asset/extensions 声明（KHR_gaussian_splatting 等）在总 tileset 上也要声明
    let extensions_used = splat
        .get("extensionsUsed")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let (minx, miny, minz) = (aabb[0], aabb[1], aabb[2]);
    let (maxx, maxy, maxz) = (aabb[3], aabb[4], aabb[5]);
    let cx = (minx + maxx) / 2.0;
    let cy = (miny + maxy) / 2.0;
    let cz = (minz + maxz) / 2.0;
    let hx = ((maxx - minx) / 2.0).max(0.001);
    let hy = ((maxy - miny) / 2.0).max(0.001);
    let hz = ((maxz - minz) / 2.0).max(0.001);

    // 根盒取高斯盒与网格盒的并集（两者同一局部坐标系，直接算 AABB 并）
    fn box_to_aabb(b: &serde_json::Value) -> Option<[f64; 6]> {
        let a = b.get("box")?.as_array()?;
        if a.len() < 12 {
            return None;
        }
        let g = |i: usize| a[i].as_f64().unwrap_or(0.0);
        let (c, ax, ay, az) = (
            [g(0), g(1), g(2)],
            [g(3), g(4), g(5)],
            [g(6), g(7), g(8)],
            [g(9), g(10), g(11)],
        );
        // 只处理轴对齐盒（切片器和我们都写轴对齐盒）
        let mut lo = [f64::MAX; 3];
        let mut hi = [f64::MIN; 3];
        for k in 0..3 {
            let sx = ax[k].abs() + ay[k].abs() + az[k].abs();
            lo[k] = c[k] - sx;
            hi[k] = c[k] + sx;
        }
        Some([lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]])
    }
    let mut root_lo = [minx, miny, minz];
    let mut root_hi = [maxx, maxy, maxz];
    if let Some(s) = box_to_aabb(&splat_bv) {
        for k in 0..3 {
            root_lo[k] = root_lo[k].min(s[k]);
            root_hi[k] = root_hi[k].max(s[k + 3]);
        }
    }
    let mut root_box = Vec::with_capacity(12);
    for k in 0..3 {
        root_box.push((root_lo[k] + root_hi[k]) / 2.0);
    }
    for k in 0..3 {
        let mut axis = [0.0; 3];
        axis[k] = ((root_hi[k] - root_lo[k]) / 2.0).max(0.001);
        root_box.extend_from_slice(&axis);
    }

    let mut root = json!({
        "refine": "ADD",
        "boundingVolume": { "box": root_box },
        "geometricError": splat_ge.max(1.0),
        "children": [
            splat_tile,
            {
                "boundingVolume": { "box": [cx, cy, cz, hx, 0.0, 0.0, 0.0, hy, 0.0, 0.0, 0.0, hz] },
                "geometricError": 0.0,
                "content": { "uri": "mesh.glb" }
            }
        ]
    });
    if let Some(tf) = splat_root.get("transform") {
        root["transform"] = tf.clone();
    }

    let mut tileset = json!({
        "asset": { "version": "1.1" },
        "geometricError": splat_ge.max(128.0),
        "root": root
    });
    if !extensions_used.is_empty() {
        tileset["extensionsUsed"] = json!(extensions_used);
        if let Some(req) = splat.get("extensionsRequired") {
            tileset["extensionsRequired"] = req.clone();
        }
        if let Some(ext) = splat.get("extensions") {
            tileset["extensions"] = ext.clone();
        }
    }

    let path = merged_dir.join("tileset.json");
    fs::write(
        &path,
        serde_json::to_string_pretty(&tileset).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("写合并 tileset 失败：{e}"))?;
    Ok((path.display().to_string(), vc, tc, size))
}

fn stage_report(ctx: &Ctx, task: &mut Task, idx: usize) -> StageResult {
    let out_dir = out(task);
    fs::create_dir_all(&out_dir).map_err(|e| StageErr::Fail(e.to_string()))?;
    let path = out_dir.join("report.md");

    let q = match task.quality {
        crate::model::Quality::Fast => "快速",
        crate::model::Quality::Balanced => "均衡",
        crate::model::Quality::Fine => "精细",
    };
    let mut md = String::new();
    md.push_str(&format!("# {}\n\n", task.name));
    md.push_str(&format!("- 素材目录：`{}`\n", task.source_dir));
    if let Some(r) = &task.reshoot {
        md.push_str(&format!(
            "- 补拍：基于「{}」+ 补拍素材 `{}`（{}；{}；原高斯初始化：{}）\n",
            r.source_name,
            r.supplement_dir,
            r.condition.label(),
            if r.reconstruction == crate::model::ReshootReconstruction::Incremental
                && !r.fallback_full
            {
                "增量注册"
            } else {
                "全量重建"
            },
            if r.warm_start { "开" } else { "关" }
        ));
    }
    md.push_str(&format!("- 工程目录：`{}`\n", task.project_dir));
    md.push_str(&format!(
        "- 模式：{} · 档位：{}\n",
        if task.mode == Mode::Fused {
            "影像 + 点云"
        } else {
            "纯照片"
        },
        q
    ));
    md.push_str(&format!(
        "- 素材：图片 {} · 视频 {} · 点云 {} · 共 {}\n\n",
        task.stats.images,
        task.stats.videos,
        task.stats.clouds,
        human_size(task.stats.total_bytes)
    ));

    md.push_str("## 指标\n\n");
    md.push_str(&format!(
        "- 帧数：{}\n",
        if task.stats.frames > 0 {
            task.stats.frames.to_string()
        } else {
            "—".into()
        }
    ));
    md.push_str(&format!(
        "- 注册相机：{}\n",
        task.metrics
            .registered
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".into())
    ));
    md.push_str(&format!(
        "- 训练器：{}\n",
        task.metrics
            .trainer
            .as_deref()
            .and_then(Trainer::from_key)
            .map(|t| t.label())
            .unwrap_or("—")
    ));
    md.push_str(&format!(
        "- 训练迭代：{}\n",
        task.metrics
            .iteration
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".into())
    ));
    md.push_str(&format!(
        "- PSNR：{}\n\n",
        task.metrics
            .psnr
            .map(|v| format!("{v:.2} dB"))
            .unwrap_or_else(|| "—".into())
    ));

    md.push_str("## 产物\n\n");
    let mut any = false;
    for (label, p) in [
        ("高斯 ply", task.outputs.splat.clone()),
        ("网格 ply", task.outputs.mesh.clone()),
        ("高斯 3D Tiles", task.outputs.tiles.clone()),
        ("合并 3D Tiles", task.outputs.merged_tiles.clone()),
        ("点云 3D Tiles", task.outputs.cloud_tiles.clone()),
    ] {
        if let Some(p) = p {
            let size = fs::metadata(&p)
                .map(|m| human_size(m.len()))
                .unwrap_or_default();
            md.push_str(&format!("- {label}：`{p}` {size}\n"));
            any = true;
        }
    }
    if !task.options.mesh {
        md.push_str("- 网格：本次未勾选，没出\n");
    }
    if !task.options.tiles {
        md.push_str("- 切片：未在训练流程中执行（导出时按需切片）\n");
    }
    if !any {
        md.push_str("- 暂无\n");
    }

    md.push_str("\n## 验收清单\n\n");
    md.push_str("- [ ] COLMAP 注册率 ≥ 95%，重投影误差 < 1.0 px\n");
    if task.options.mesh {
        md.push_str("- [ ] 网格没有大面积破洞，平面是平的\n");
        md.push_str("- [ ] 量 3 个真实尺寸，偏差在 ±2% 以内\n");
    }
    if task.options.tiles {
        md.push_str("- [ ] 首屏 tileset 下载量在预算内\n");
        md.push_str("- [ ] 网格瓦片是整块单瓦片（未做八叉树），大场景按需再切\n");
    }

    fs::write(&path, md).map_err(|e| StageErr::Fail(format!("写报告失败：{e}")))?;
    task.outputs.report = Some(path.display().to_string());
    ctx.log(task, "report", "报告已写入 out/report.md");
    ctx.set_stage(task, idx, Some(1.0), Some("report.md".into()));
    Ok(())
}

// ---------------------------------------------------------------- 主循环

pub fn run_pipeline(ctx: &Ctx, task: &mut Task) {
    task.status = TaskStatus::Running;
    task.error = None;
    ctx.persist(task);

    loop {
        if ctx.cancelled() {
            task.status = TaskStatus::Paused;
            ctx.persist(task);
            return;
        }
        let idx = match task.next_stage() {
            Some(i) => i,
            None => break,
        };

        // 出网格 / 切片是可选阶段：没勾选就整段跳过，别让用户白等
        let opt_key = task.stages[idx].key.clone();
        if crate::model::is_optional(&opt_key) {
            let on = match opt_key.as_str() {
                "mesh" => task.options.mesh,
                "tiles" => task.options.tiles,
                _ => true,
            };
            if !on {
                {
                    let s = &mut task.stages[idx];
                    s.status = StageStatus::Skipped;
                    s.progress = None;
                    s.detail = Some("未勾选".into());
                    s.finished_at = Some(now_ms());
                }
                ctx.log(task, &opt_key, "未勾选，跳过");
                ctx.persist(task);
                continue;
            }
        }

        let cur_key = task.stages[idx].key.clone();
        // 旧任务可能已经带着“注册 2 张”的 done 位姿进入训练阶段；自动把位姿解算打回重跑，
        // 否则修好的预处理/相机模型根本没机会生效。
        if cur_key == "train" {
            let bins = training_dataset_dir(task).join("sparse").join("0").join("images.bin");
            let reg = count_registered(&bins).unwrap_or(0);
            if !bins.is_file() || reg < 3 {
                if let Some(ci) = task.stage_index("colmap") {
                    {
                        let s = &mut task.stages[ci];
                        s.status = StageStatus::Pending;
                        s.progress = None;
                        s.finished_at = None;
                        s.detail = Some("位姿不可用，自动重解".into());
                    }
                    ctx.log(
                        task,
                        "train",
                        &format!("位姿只注册 {reg} 张（至少需要 3 张），自动重跑位姿解算"),
                    );
                    ctx.persist(task);
                    continue;
                }
            }
        }

        {
            let s = &mut task.stages[idx];
            s.status = StageStatus::Running;
            s.progress = Some(0.0);
            s.started_at = Some(now_ms());
            s.detail = None;
        }
        let key = task.stages[idx].key.clone();
        let label = task.stages[idx].label.clone();
        ctx.log(task, &key, &format!("—— {label} ——"));
        ctx.persist(task);

        let res = match key.as_str() {
            "analyze" => stage_analyze(ctx, task, idx),
            "frames" => stage_frames(ctx, task, idx),
            "colmap" => stage_colmap(ctx, task, idx),
            "train" => stage_train(ctx, task, idx),
            "mesh" => stage_mesh(ctx, task, idx),
            "tiles" => stage_tiles(ctx, task, idx),
            "report" => stage_report(ctx, task, idx),
            _ => Err(StageErr::Fail(format!("未知阶段 {key}"))),
        };

        match res {
            Ok(()) => {
                {
                    let s = &mut task.stages[idx];
                    s.status = StageStatus::Done;
                    s.progress = Some(1.0);
                    s.finished_at = Some(now_ms());
                }
                ctx.persist(task);
            }
            Err(StageErr::Cancel) => {
                {
                    let s = &mut task.stages[idx];
                    s.status = StageStatus::Pending;
                    s.progress = None;
                    s.detail = Some("已取消".into());
                }
                task.status = TaskStatus::Paused;
                ctx.log(task, &key, "已取消");
                ctx.persist(task);
                return;
            }
            Err(StageErr::Fail(msg)) => {
                {
                    let s = &mut task.stages[idx];
                    s.status = StageStatus::Failed;
                    s.finished_at = Some(now_ms());
                    s.detail = Some(msg.clone());
                }
                task.status = TaskStatus::Failed;
                task.error = Some(msg.clone());
                ctx.log(task, &key, &format!("失败：{msg}"));
                ctx.persist(task);
                return;
            }
        }
    }

    task.status = TaskStatus::Done;
    ctx.persist(task);
    let _ = ctx.app.emit("task://done", task.id.clone());
}
