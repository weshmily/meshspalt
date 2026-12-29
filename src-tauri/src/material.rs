//! 素材扫描：照片 / 视频 / 点云三类的识别与统计。
//! 只读目录，不改任何文件。

use crate::model::Stats;
use std::fs;
use std::path::{Path, PathBuf};

const IMAGE_EXT: [&str; 9] = [
    "jpg", "jpeg", "png", "tif", "tiff", "bmp", "webp", "heic", "jfif",
];
const VIDEO_EXT: [&str; 6] = ["mp4", "mov", "m4v", "avi", "mkv", "mts"];
const CLOUD_EXT: [&str; 7] = ["las", "laz", "ply", "pcd", "e57", "xyz", "pts"];

#[derive(Default, Debug, Clone)]
pub struct Scan {
    pub stats: Stats,
    pub images: Vec<PathBuf>,
    pub videos: Vec<PathBuf>,
    pub clouds: Vec<PathBuf>,
}

impl Scan {
    pub fn usable_frames(&self) -> u32 {
        self.stats.images + self.stats.videos
    }
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn walk(dir: &Path, depth: usize, out: &mut Scan, skip: &[&str]) {
    if depth > 6 {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            // 别把我们自己生成的中间目录当素材
            if skip.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                continue;
            }
            walk(&path, depth + 1, out, skip);
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let ext = ext_of(&path);
        if IMAGE_EXT.contains(&ext.as_str()) {
            out.stats.images += 1;
            out.stats.total_bytes += size;
            out.images.push(path);
        } else if VIDEO_EXT.contains(&ext.as_str()) {
            out.stats.videos += 1;
            out.stats.total_bytes += size;
            out.videos.push(path);
        } else if CLOUD_EXT.contains(&ext.as_str()) {
            out.stats.clouds += 1;
            out.stats.total_bytes += size;
            out.clouds.push(path);
        }
    }
}

pub fn scan(dir: &Path) -> Result<Scan, String> {
    if !dir.is_dir() {
        return Err(format!("素材目录不存在：{}", dir.display()));
    }
    let mut out = Scan::default();
    walk(dir, 0, &mut out, &["work", "out", "node_modules", "target"]);
    out.images.sort();
    out.videos.sort();
    out.clouds.sort();
    Ok(out)
}

/// 人类可读体积，日志和报告里都用这同一套
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}
