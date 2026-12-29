//! 应用级设置。目前只有一项：工程根目录落在哪。
//!
//! 默认还是 `%LOCALAPPDATA%\com.meshsplat.desktop\projects`，
//! 用户可以在新建任务时改到 D 盘之类的大盘上，改完记这里，下次默认用它。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::Manager;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// 空表示用默认位置
    pub projects_root: Option<String>,
    /// 用户通过「打开工程」引入的外部工程目录（不在当前 projects_root 下的）
    #[serde(default)]
    pub opened_projects: Vec<String>,
}

fn settings_file(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("取配置目录失败：{e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("建配置目录失败：{e}"))?;
    Ok(dir.join("settings.json"))
}

pub fn load(app: &tauri::AppHandle) -> Settings {
    let Ok(path) = settings_file(app) else {
        return Settings::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save(app: &tauri::AppHandle, s: &Settings) -> Result<(), String> {
    let path = settings_file(app)?;
    let raw = serde_json::to_string_pretty(s).map_err(|e| format!("序列化设置失败：{e}"))?;
    fs::write(&path, raw).map_err(|e| format!("写设置失败：{e}"))
}

/// 没配过时的默认工程根
pub fn default_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(|e| format!("取应用数据目录失败：{e}"))?
        .join("projects"))
}

/// 当前生效的工程根（设置优先，其次默认），顺手建目录
pub fn projects_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    // 便携/自测场景可用环境变量临时覆盖工程根，不改本机 settings.json。
    if let Ok(env_root) = std::env::var("MESHSPLAT_PROJECTS_ROOT") {
        let s = env_root.trim();
        if !s.is_empty() {
            let dir = PathBuf::from(s);
            fs::create_dir_all(&dir)
                .map_err(|e| format!("建工程根目录失败：{}：{e}", dir.display()))?;
            return Ok(dir);
        }
    }
    let configured = load(app)
        .projects_root
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let dir = match configured {
        Some(p) => p,
        None => default_root(app)?,
    };
    fs::create_dir_all(&dir).map_err(|e| format!("建工程根目录失败：{}：{e}", dir.display()))?;
    Ok(dir)
}
