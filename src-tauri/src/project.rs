//! 工程目录与 project.json 的读写。
//!
//! 目录按手册 11.6 摆：
//! ```text
//! <projects>/<id>/
//! ├── project.json   参数快照 + 阶段状态 + 指标 + 产物
//! ├── work/          frames / colmap / train / logs
//! └── out/           splat.ply / mesh.ply / tiles/ / report.md
//! ```

use crate::model::{now_ms, StageStatus, Task};
use std::fs;
use std::path::{Path, PathBuf};

pub fn projects_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    crate::settings::projects_root(app)
}

/// 目录名只留 ASCII：Open3D 的 rply 用 ANSI fopen 写 PLY，
/// 路径里只要有一个中文字符就 "RPly: Unable to create file"，
/// 而融合出来的 ply 正是整条链路的核心产物。名字本身完整存在 project.json 里。
fn sanitize(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    if out.is_empty() {
        out.push_str("task");
    }
    out.chars().take(40).collect()
}

/// id 用人看得懂的 `yyyyMMdd-HHmmss_名字` 形式，重名就加后缀。
pub fn make_id(root: &Path, name: &str) -> String {
    let now = now_ms() / 1000;
    let secs = now % 86_400;
    let days = now / 86_400;
    // 2026-12-21 只是显示用，粗算即可；真正的时间戳另有 createdAt
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        2024 + days / 366,
        (days % 366) / 31 + 1,
        days % 31 + 1,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    );
    let base = format!("{stamp}_{}", sanitize(name));
    let mut id = base.clone();
    let mut n = 2;
    while root.join(&id).exists() {
        id = format!("{base}_{n}");
        n += 1;
    }
    id
}

pub fn ensure_dirs(project_dir: &Path) -> Result<(), String> {
    for sub in [
        "work/frames",
        "work/colmap",
        "work/train",
        "work/logs",
        "out",
    ] {
        fs::create_dir_all(project_dir.join(sub)).map_err(|e| format!("建目录 {sub} 失败：{e}"))?;
    }
    Ok(())
}

pub fn project_file(project_dir: &Path) -> PathBuf {
    project_dir.join("project.json")
}

pub fn load(dir: &Path) -> Option<Task> {
    let raw = fs::read_to_string(project_file(dir)).ok()?;
    let mut task: Task = match serde_json::from_str(&raw) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("project.json 解析失败（{}）：{e}", dir.display());
            return None;
        }
    };
    // 目录被挪过、改过名（整盘搬家、手工复制）时以磁盘实际位置和目录名为准，
    // 否则 id 跟目录对不上，读日志 / 续跑都会找错地方
    let actual = dir.display().to_string();
    if task.project_dir != actual {
        task.project_dir = actual;
    }
    if let Some(name) = dir.file_name().and_then(|s| s.to_str()) {
        if task.id != name {
            task.id = name.to_string();
        }
    }
    Some(task)
}

pub fn list(root: &Path) -> Vec<Task> {
    let mut tasks: Vec<Task> = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            if let Some(t) = load(&entry.path()) {
                tasks.push(t);
            }
        }
    }
    tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    tasks
}

/// 原子写：先写 .tmp 再 rename，断电不会留下半截 json。
pub fn save(task: &Task) -> Result<(), String> {
    let dir = PathBuf::from(&task.project_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("建工程目录失败：{e}"))?;
    let target = project_file(&dir);
    let tmp = dir.join("project.json.tmp");
    let raw = serde_json::to_string_pretty(task).map_err(|e| format!("序列化失败：{e}"))?;
    fs::write(&tmp, raw).map_err(|e| format!("写 project.json 失败：{e}"))?;
    // 直接覆盖 rename，避免"先删再改"中间出现 project.json 不存在的空窗，
    // 被轮询/事件监听撞上会把正在进行中的任务当成丢失。
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&target);
        fs::rename(&tmp, &target).map_err(|e| format!("提交 project.json 失败：{e}"))?;
    }
    Ok(())
}

/// 正在跑的任务不允许被删；顺手把 work/out 一起清掉。
pub fn delete(task: &Task) -> Result<(), String> {
    let dir = PathBuf::from(&task.project_dir);
    if !dir.exists() {
        return Ok(());
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("删除工程目录失败：{e}"))
}

/// 记一条日志到 work/logs/<stage>.log，同时返回给调用方决定要不要推事件。
pub fn append_log(project_dir: &Path, stage: &str, line: &str) {
    use std::io::Write;
    let path = project_dir
        .join("work")
        .join("logs")
        .join(format!("{stage}.log"));
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

pub fn read_log(project_dir: &Path, stage: &str, tail: usize) -> Vec<String> {
    let path = project_dir
        .join("work")
        .join("logs")
        .join(format!("{stage}.log"));
    let raw = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(tail);
    lines[start..].iter().map(|s| s.to_string()).collect()
}

/// 阶段状态复位（重新跑某个阶段时把后续阶段一并回退）
pub fn rewind(task: &mut Task, from: usize) {
    for stage in task.stages.iter_mut().skip(from) {
        stage.status = StageStatus::Pending;
        stage.progress = None;
        stage.detail = None;
        stage.started_at = None;
        stage.finished_at = None;
    }
}
