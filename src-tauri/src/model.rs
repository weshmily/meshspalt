//! 任务模型：前端可见的全部类型都从这里出，字段名一律 camelCase。
//! project.json 存的就是 `Task` 本身，读写一个文件即可。

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum StageStatus {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Draft,
    Running,
    Paused,
    Failed,
    Done,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// 只有照片 / 视频
    Image,
    /// 影像 + 点云（无人机、手持 SLAM）
    Fused,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Fast,
    Balanced,
    Fine,
}

/// 阶段顺序与中文名。前端照这份顺序画进度条，别在两边各写一套。
/// mesh / tiles 是可选阶段：不勾选就整段跳过，只留核心的"分析→抽帧→位姿→训练→报告"。
pub const STAGE_KEYS: [(&str, &str); 7] = [
    ("analyze", "素材分析"),
    ("frames", "抽帧"),
    ("colmap", "位姿解算"),
    ("train", "训练"),
    ("mesh", "出网格"),
    ("tiles", "切片"),
    ("report", "报告"),
];

pub fn is_optional(key: &str) -> bool {
    matches!(key, "mesh" | "tiles")
}

/// 跑之前问用户要哪几样产物
#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TaskOptions {
    /// 三角网格（TSDF / Poisson）
    pub mesh: bool,
    /// 3D Tiles 切片
    pub tiles: bool,
}

impl Default for TaskOptions {
    fn default() -> Self {
        Self {
            mesh: true,
            tiles: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StageState {
    pub key: String,
    pub label: String,
    pub status: StageStatus,
    /// 0~1；None 表示不定态（引擎不给进度的那种）
    pub progress: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Stats {
    pub images: u32,
    pub videos: u32,
    pub clouds: u32,
    pub total_bytes: u64,
    /// 抽帧后帧数（frames 阶段之后才有意义）
    pub frames: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Metrics {
    pub psnr: Option<f64>,
    pub iteration: Option<u32>,
    pub total_iterations: Option<u32>,
    /// COLMAP 注册上的相机数
    pub registered: Option<u32>,
    /// 实际跑的训练器（2dgs / brush），报告和详情面板照这个显示
    pub trainer: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Outputs {
    /// 高斯 ply 绝对路径
    pub splat: Option<String>,
    /// 网格 ply 绝对路径
    pub mesh: Option<String>,
    /// 高斯 3D Tiles 目录（tileset.json 所在）
    pub tiles: Option<String>,
    /// 点云 3D Tiles 目录（fused 模式才有）
    pub cloud_tiles: Option<String>,
    /// 高斯 + 网格合并成的一套 tileset（tiles/merged/tileset.json）
    pub merged_tiles: Option<String>,
    pub report: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trainer {
    /// 2DGS（surfel）：高斯是贴在表面上的圆盘，带可靠法向，TSDF 融合能出网格
    #[serde(rename = "2dgs")]
    S2d,
    /// OOOBrush（Apache-2.0 的 headless `brush-cli.exe`）：3DGS 表示、只出泼溅。
    /// 旧工程里的 "3dgs" / "fastgs" 反序列化时也归到这里，避免老 project.json 打不开。
    #[serde(rename = "brush", alias = "3dgs", alias = "fastgs")]
    Brush,
}

impl Trainer {
    pub fn key(self) -> &'static str {
        match self {
            Trainer::S2d => "2dgs",
            Trainer::Brush => "brush",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Trainer::S2d => "2DGS",
            Trainer::Brush => "OOOBrush",
        }
    }

    /// 只有 surfel 版带可靠法向，能进 TSDF 出网格
    pub fn makes_mesh(self) -> bool {
        matches!(self, Trainer::S2d)
    }

    /// 从 metrics.trainer 存下的 key 反查（老工程没有这个字段）
    pub fn from_key(key: &str) -> Option<Trainer> {
        match key {
            "2dgs" => Some(Trainer::S2d),
            "brush" => Some(Trainer::Brush),
            _ => None,
        }
    }
}

/// 补拍时对原模型的判断（对应 OOOSplat 的三种补拍条件）：
/// - Good：原模型整体正常，只想补细节 → 增量重建 + 旧高斯初始化
/// - Appearance：结构正常但效果不满意 → 增量重建 + 从头训练
/// - Geometry：明显变形/错位 → 全量重建 + 从头训练
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReshootCondition {
    #[default]
    Good,
    Appearance,
    Geometry,
}

impl ReshootCondition {
    pub fn label(self) -> &'static str {
        match self {
            ReshootCondition::Good => "原模型整体正常，补充细节",
            ReshootCondition::Appearance => "结构正常但效果不满意",
            ReshootCondition::Geometry => "明显变形或错位",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "good" | "normal" => Ok(ReshootCondition::Good),
            "appearance" | "quality" => Ok(ReshootCondition::Appearance),
            "geometry" | "deformed" | "full" => Ok(ReshootCondition::Geometry),
            other => Err(format!("不认识的补拍条件：{other}")),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReshootReconstruction {
    /// 沿用旧相机模型/数据库，只注册补拍新图（旧位姿固定）
    #[default]
    Incremental,
    /// 全部素材从头跑 COLMAP
    Full,
}

/// 派生补拍任务上的配置与进度。原任务和它的 work/out 完全不动，
/// 新素材、快照和训练结果都落在新任务自己的工程目录里。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct ReshootInfo {
    pub source_task_id: String,
    pub source_name: String,
    pub source_project_dir: String,
    /// 补拍新素材目录（照片目录 / 含视频目录）
    pub supplement_dir: String,
    pub condition: ReshootCondition,
    pub reconstruction: ReshootReconstruction,
    /// 是否把原任务的 out/splat.ply 作为 OOOBrush 的 init.ply 热启动
    pub warm_start: bool,
    /// 新素材是否与原素材同一套相机设置（增量模式复用旧相机内参）
    pub camera_same: bool,
    /// 旧帧 + 快照是否已导入（抽帧阶段落盘，断点重跑用）
    pub frames_imported: bool,
    /// 增量注册失败后是否已经自动退回全量重建
    pub fallback_full: bool,
}

impl Default for ReshootInfo {
    fn default() -> Self {
        Self {
            source_task_id: String::new(),
            source_name: String::new(),
            source_project_dir: String::new(),
            supplement_dir: String::new(),
            condition: ReshootCondition::Good,
            reconstruction: ReshootReconstruction::Incremental,
            warm_start: false,
            camera_same: false,
            frames_imported: false,
            fallback_full: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TrainOverrides {
    /// 训练迭代数；None / 0 = 用档位默认
    pub iterations: Option<u32>,
    /// 训练长边（同时决定抽帧尺寸和 COLMAP 的 max_image_size）；None / 0 = 用档位默认
    pub long_side: Option<u32>,
    /// 手选训练器；None = 自动（出网格 → 2DGS，不出 → OOOBrush，没装退 2DGS）
    pub trainer: Option<Trainer>,
}

/// OOOSplat Bridge Backfill 自动补帧结果（仅视频单源任务可能产生）。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct BridgeInfo {
    /// not_needed / no_budget / completed / failed_rolled_back
    pub status: String,
    pub initial_registered: u32,
    pub initial_input: u32,
    pub initial_ratio: f64,
    pub budget: u32,
    pub added_frames: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_registered: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_input: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_ratio: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub name: String,
    /// 素材目录（就地读，不复制）
    pub source_dir: String,
    /// 工程目录：project.json / work / out 都在这里
    pub project_dir: String,
    pub mode: Mode,
    pub quality: Quality,
    /// 视频投影选择：auto / perspective / equirectangular（默认 auto）
    #[serde(default)]
    pub video_projection: crate::panorama::VideoProjection,
    /// 全景任务解析后的 SfM/训练面配置；普通任务为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panorama: Option<crate::panorama::PanoramaConfig>,
    /// 手改的训练参数（迭代数 / 长边），空着就按档位走
    #[serde(default)]
    pub overrides: TrainOverrides,
    #[serde(default)]
    pub options: TaskOptions,
    /// 补拍派生任务的原任务信息与策略；普通任务为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reshoot: Option<ReshootInfo>,
    /// OOOSplat Bridge Backfill 自动补帧结果；未触发/旧任务为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeInfo>,
    /// "删除但保留本地文件"只在列表里藏起来：project.json 和 work / out 都还在，
    /// 需要在工程目录里手工改回 `hidden: false`，或者点列表里的「恢复」。
    #[serde(default)]
    pub hidden: bool,
    pub status: TaskStatus,
    pub created_at: u64,
    pub updated_at: u64,
    pub stages: Vec<StageState>,
    #[serde(default)]
    pub stats: Stats,
    #[serde(default)]
    pub metrics: Metrics,
    #[serde(default)]
    pub outputs: Outputs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Task {
    pub fn new(
        id: String,
        name: String,
        source_dir: String,
        project_dir: String,
        mode: Mode,
        quality: Quality,
        options: TaskOptions,
    ) -> Self {
        let now = now_ms();
        Self {
            id,
            name,
            source_dir,
            project_dir,
            mode,
            quality,
            video_projection: crate::panorama::VideoProjection::Auto,
            panorama: None,
            overrides: TrainOverrides::default(),
            options,
            reshoot: None,
            bridge: None,
            hidden: false,
            status: TaskStatus::Draft,
            created_at: now,
            updated_at: now,
            stages: STAGE_KEYS
                .iter()
                .map(|(key, label)| StageState {
                    key: (*key).to_string(),
                    label: (*label).to_string(),
                    status: StageStatus::Pending,
                    progress: None,
                    detail: None,
                    started_at: None,
                    finished_at: None,
                })
                .collect(),
            stats: Stats::default(),
            metrics: Metrics::default(),
            outputs: Outputs::default(),
            error: None,
        }
    }

    pub fn stage_index(&self, key: &str) -> Option<usize> {
        self.stages.iter().position(|s| s.key == key)
    }

    /// 第一个还没跑完的阶段；skipped 算跑完；全 done 返回 None
    pub fn next_stage(&self) -> Option<usize> {
        self.stages
            .iter()
            .position(|s| !matches!(s.status, StageStatus::Done | StageStatus::Skipped))
    }
}

/// 推给前端的日志行
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LogEvent {
    pub task_id: String,
    pub stage: String,
    pub line: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 老工程的 project.json 里没有 overrides，必须还能读
    #[test]
    fn old_project_json_without_overrides_still_parses() {
        let json = r#"{
            "id": "t1", "name": "老任务", "sourceDir": "C:/src", "projectDir": "C:/p",
            "mode": "image", "quality": "balanced",
            "status": "draft", "createdAt": 1, "updatedAt": 1, "stages": []
        }"#;
        let t: Task = serde_json::from_str(json).unwrap();
        assert_eq!(t.overrides.iterations, None);
        assert_eq!(t.overrides.long_side, None);
    }

    /// 手改参数按 camelCase 存取，读回来不能变成 0
    #[test]
    fn overrides_are_camel_case_roundtrip() {
        let mut t: Task = serde_json::from_str(
            r#"{
                "id": "t2", "name": "新任务", "sourceDir": "C:/src", "projectDir": "C:/p",
                "mode": "image", "quality": "balanced",
                "overrides": { "iterations": 12000, "longSide": 1280 },
                "status": "draft", "createdAt": 1, "updatedAt": 1, "stages": []
            }"#,
        )
        .unwrap();
        assert_eq!(t.overrides.iterations, Some(12_000));
        assert_eq!(t.overrides.long_side, Some(1280));

        let back: Task = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back.overrides.long_side, Some(1280));

        t.overrides = TrainOverrides::default();
        assert!(serde_json::to_string(&t).unwrap().contains("\"overrides\""));
    }

    /// 舍弃 3DGS / FastGS 后，老工程里的 trainer 仍要能读，并归到 OOOBrush
    #[test]
    fn legacy_trainer_names_map_to_brush() {
        for old in ["3dgs", "fastgs", "brush"] {
            let t: Trainer = serde_json::from_str(&format!("\"{old}\"")).unwrap();
            assert_eq!(t, Trainer::Brush);
        }
        let s2d: Trainer = serde_json::from_str("\"2dgs\"").unwrap();
        assert_eq!(s2d, Trainer::S2d);
        assert_eq!(Trainer::Brush.key(), "brush");
        assert_eq!(Trainer::Brush.label(), "OOOBrush");
        assert!(Trainer::S2d.makes_mesh());
        assert!(!Trainer::Brush.makes_mesh());
    }
}
