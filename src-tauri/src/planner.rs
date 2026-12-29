//! 档位 → 参数。对齐 OOOSplat 自动优化开启的规划（planner_enabled = true）：
//! 图片 / 视频 → 精确源帧索引抽帧 → COLMAP（SIMPLE_RADIAL + 顺序匹配/全对匹配）→ OOOBrush。
//! 工作分辨率、SFM 特征图尺寸、Brush profile（步数 / max-splats / 增密参数）都按
//! `config/pipeline-optimization.json` 的 brushProfiles 走；精细档再按显存选
//! highLarge / highStandard / highLow（读不到显存时 highLow），显存不足逐级降级。
//! 2DGS 只负责 MeshSplat 自己的出网格流程，默认迭代数保持 15k / 20k / 30k。

use crate::model::{Quality, Task, TrainOverrides, Trainer};
use std::sync::OnceLock;

/// OOOSplat `brushProfiles` 的六个档。分辨率字段 `None` 表示「源图长边」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum BrushProfile {
    Fast,
    Balanced,
    HighLow,
    HighStandard,
    HighLarge,
    HighEmergency,
}

#[derive(Debug, Clone, Copy)]
pub struct BrushProfileSpec {
    /// 视频抽帧后的工作长边上限；None = 源尺寸不缩放
    pub working_max_long_edge: Option<u32>,
    /// COLMAP 提特征时的 max_image_size
    pub sfm_max_image_size: u32,
    pub total_steps: u32,
    /// Brush `--max-resolution`；None = 源长边
    pub max_resolution: Option<u32>,
    pub max_splats: u32,
    pub growth_grad_threshold: f64,
    pub growth_select_fraction: f64,
    pub growth_stop_iter: u32,
    /// 显存不足时降级到的档；None 表示不再降
    pub oom_fallback: Option<BrushProfile>,
}

impl BrushProfile {
    pub fn key(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::HighLow => "highLow",
            Self::HighStandard => "highStandard",
            Self::HighLarge => "highLarge",
            Self::HighEmergency => "highEmergency",
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "快速（fast）",
            Self::Balanced => "均衡（balanced）",
            Self::HighLow => "精细-低显存（highLow）",
            Self::HighStandard => "精细-标准（highStandard）",
            Self::HighLarge => "精细-大显存（highLarge）",
            Self::HighEmergency => "精细-应急（highEmergency）",
        }
    }

    pub fn spec(self) -> BrushProfileSpec {
        match self {
            Self::Fast => BrushProfileSpec {
                working_max_long_edge: Some(1600),
                sfm_max_image_size: 1200,
                total_steps: 8_000,
                max_resolution: Some(1600),
                max_splats: 500_000,
                growth_grad_threshold: 0.0022,
                growth_select_fraction: 0.11,
                growth_stop_iter: 7_000,
                oom_fallback: None,
            },
            Self::Balanced => BrushProfileSpec {
                working_max_long_edge: Some(1920),
                sfm_max_image_size: 1600,
                total_steps: 15_000,
                max_resolution: Some(1920),
                max_splats: 1_000_000,
                growth_grad_threshold: 0.002,
                growth_select_fraction: 0.12,
                growth_stop_iter: 13_000,
                oom_fallback: None,
            },
            Self::HighLow => BrushProfileSpec {
                working_max_long_edge: Some(3200),
                sfm_max_image_size: 3200,
                total_steps: 30_000,
                max_resolution: Some(3200),
                max_splats: 1_200_000,
                growth_grad_threshold: 0.0018,
                growth_select_fraction: 0.13,
                growth_stop_iter: 21_000,
                oom_fallback: Some(Self::HighEmergency),
            },
            Self::HighStandard => BrushProfileSpec {
                working_max_long_edge: Some(3840),
                sfm_max_image_size: 3200,
                total_steps: 30_000,
                max_resolution: Some(3840),
                max_splats: 1_500_000,
                growth_grad_threshold: 0.0016,
                growth_select_fraction: 0.14,
                growth_stop_iter: 23_000,
                oom_fallback: Some(Self::HighLow),
            },
            Self::HighLarge => BrushProfileSpec {
                working_max_long_edge: None,
                sfm_max_image_size: 3200,
                total_steps: 30_000,
                max_resolution: None,
                max_splats: 4_000_000,
                growth_grad_threshold: 0.0015,
                growth_select_fraction: 0.15,
                growth_stop_iter: 24_000,
                oom_fallback: Some(Self::HighStandard),
            },
            Self::HighEmergency => BrushProfileSpec {
                working_max_long_edge: Some(2000),
                sfm_max_image_size: 2000,
                total_steps: 30_000,
                max_resolution: Some(2000),
                max_splats: 1_000_000,
                growth_grad_threshold: 0.0023,
                growth_select_fraction: 0.1,
                growth_stop_iter: 16_000,
                oom_fallback: None,
            },
        }
    }

    /// OOOSplat `high_profile_for_memory`：>=12288 MiB → HighLarge，>=8192 → HighStandard，否则 HighLow。
    pub fn high_for_memory(memory_mb: Option<u64>) -> Self {
        match memory_mb {
            Some(mb) if mb >= 12_288 => Self::HighLarge,
            Some(mb) if mb >= 8_192 => Self::HighStandard,
            _ => Self::HighLow,
        }
    }
}

/// 进程内只探测一次 GPU（nvidia-smi）。拿不到显存时按 OOOSplat 规则退回 highLow。
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuInfo {
    pub nvidia_count: usize,
    pub max_memory_mb: Option<u64>,
}

pub fn gpu_info() -> GpuInfo {
    static INFO: OnceLock<GpuInfo> = OnceLock::new();
    *INFO.get_or_init(probe_gpu)
}

fn probe_gpu() -> GpuInfo {
    let out = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let Ok(out) = out else {
        return GpuInfo::default();
    };
    if !out.status.success() {
        return GpuInfo::default();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut count = 0usize;
    let mut max_mb: Option<u64> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = line.parse::<u64>() else {
            continue;
        };
        count += 1;
        max_mb = Some(max_mb.map_or(v, |m| m.max(v)));
    }
    GpuInfo {
        nvidia_count: count,
        max_memory_mb: max_mb,
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    /// 视频初始抽帧率（OOOSplat initialFps：快速 6 / 均衡 8 / 精细 12）
    pub fps: f64,
    /// 视频补帧候选池上限帧率（rescueMaxFps：9 / 12 / 15）
    pub rescue_fps: f64,
    /// 工作长边：视频缩放上限、COLMAP 去畸变后的训练尺寸上限；0 = 原始尺寸
    pub long_side: u32,
    /// COLMAP feature_extractor 的 `--FeatureExtraction.max_image_size`
    pub sfm_max_image_size: u32,
    pub max_features: u32,
    pub iterations: u32,
    /// 2DGS 的 -r 降采样倍数
    pub resolution: i32,
    pub voxel_size: f64,
    pub sdf_trunc: f64,
    /// < 0 表示交给 render.py 按场景半径自动估
    pub depth_trunc: f64,
    pub splats_per_tile: u32,
    pub max_sh_degree: u32,
    /// fused 模式：点云 Poisson 体素
    pub cloud_voxel: f64,
    pub poisson_depth: i32,

    /// OOOBrush 实际采用的 profile（精细档按显存选）
    pub brush_profile: BrushProfile,
    /// profile 的步数（默认迭代数；用户手填时以手填为准）
    pub brush_default_steps: u32,
    pub max_splats: u32,
    pub growth_grad_threshold: f64,
    pub growth_select_fraction: f64,
    pub growth_stop_iter: u32,
    /// OOOSplat `shared.brushRefineEvery`
    pub refine_every: u32,
    /// 精细档 + 透明遮罩时允许 two-view tracks（OOOSplat `should_allow_two_view_tracks`）
    pub allow_two_view_tracks: bool,
}

impl Plan {
    pub fn from(q: Quality) -> Self {
        let gpu = gpu_info();
        Self::from_with_memory(q, gpu.max_memory_mb)
    }

    /// 可测试入口：直接传入可用显存（MiB），None = 读不到显存。
    pub fn from_with_memory(q: Quality, memory_mb: Option<u64>) -> Self {
        let profile = match q {
            Quality::Fast => BrushProfile::Fast,
            Quality::Balanced => BrushProfile::Balanced,
            Quality::Fine => BrushProfile::high_for_memory(memory_mb),
        };
        let spec = profile.spec();
        let (fps, rescue_fps, mesh_iters, max_features, allow_two_view_tracks) = match q {
            Quality::Fast => (6.0, 9.0, 15_000, 4_096, false),
            Quality::Balanced => (8.0, 12.0, 20_000, 8_192, false),
            Quality::Fine => (12.0, 15.0, 30_000, 16_384, true),
        };
        let (resolution, voxel_size, sdf_trunc, splats_per_tile, cloud_voxel, poisson_depth) =
            match q {
                Quality::Fast => (1, 0.015, 0.060, 40_000, 0.05, 9),
                Quality::Balanced => (1, 0.008, 0.032, 60_000, 0.03, 10),
                Quality::Fine => (1, 0.003, 0.012, 80_000, 0.015, 11),
            };
        Self {
            fps,
            rescue_fps,
            long_side: spec.working_max_long_edge.unwrap_or(0),
            sfm_max_image_size: spec.sfm_max_image_size,
            max_features,
            iterations: mesh_iters,
            resolution,
            voxel_size,
            sdf_trunc,
            depth_trunc: -1.0,
            splats_per_tile,
            max_sh_degree: 3,
            cloud_voxel,
            poisson_depth,
            brush_profile: profile,
            brush_default_steps: spec.total_steps,
            max_splats: spec.max_splats,
            growth_grad_threshold: spec.growth_grad_threshold,
            growth_select_fraction: spec.growth_select_fraction,
            growth_stop_iter: spec.growth_stop_iter,
            refine_every: 200,
            allow_two_view_tracks,
        }
    }

    /// 不同高斯引擎的默认迭代数：OOOBrush 对齐 OOOSplat profile 的 totalSteps
    /// （快速 8000 / 均衡 15000 / 精细 30000）；2DGS 保持 15k / 20k / 30k。
    /// 用户手工填了迭代数则一律以手填为准。
    pub fn default_iterations(&self, q: Quality, trainer: Trainer) -> u32 {
        match (q, trainer) {
            (Quality::Fast, Trainer::S2d) => 15_000,
            (Quality::Fast, Trainer::Brush) => 8_000,
            (Quality::Balanced, Trainer::S2d) => 20_000,
            (Quality::Balanced, Trainer::Brush) => 15_000,
            (Quality::Fine, _) => 30_000,
        }
    }

    pub fn with_trainer(mut self, q: Quality, trainer: Trainer) -> Self {
        self.iterations = self.default_iterations(q, trainer);
        self
    }

    /// COLMAP `image_undistorter --max_image_size`：训练图保持在 working 尺寸以内。
    /// 0（源尺寸）对应 COLMAP 的无限制值 -1。
    pub fn undistort_long_side(&self) -> i64 {
        if self.long_side == 0 {
            -1
        } else {
            self.long_side as i64
        }
    }

    /// 训练/去畸变前的最大允许长边；0 = 不限制（源尺寸）
    pub fn working_limit(&self) -> Option<u32> {
        (self.long_side > 0).then_some(self.long_side)
    }

    /// 训练中途落盘节点。引擎默认 7000 才第一次保存，慢任务取消时损失太大。
    pub fn checkpoint_iterations(&self) -> Vec<u32> {
        let mut out: Vec<u32> = [1000, 3000, 7000, 15000]
            .into_iter()
            .filter(|&i| i < self.iterations)
            .collect();
        out.push(self.iterations);
        out
    }

    /// 给某个任务用的参数：档位默认值 + 用户在新建任务里手填的覆盖项。
    /// 手填值走一遍夹取，免得一个笔误（比如 0 或 300）把整个任务跑废。
    pub fn for_task(task: &Task) -> Self {
        Self::with_overrides(task.quality, &task.overrides)
    }

    pub fn with_overrides(q: Quality, o: &TrainOverrides) -> Self {
        let mut p = Self::from(q);
        if let Some(v) = o.iterations {
            if v > 0 {
                p.iterations = v.clamp(MIN_ITERS, MAX_ITERS);
            }
        }
        if let Some(v) = o.long_side {
            if v > 0 {
                // 手填长边：同时决定视频工作尺寸、训练图尺寸上限和 COLMAP 特征图尺寸
                let v = v.clamp(MIN_SIDE, MAX_SIDE);
                p.long_side = v;
                p.sfm_max_image_size = v;
            }
        }
        p
    }

    /// 显存不足时按 OOOSplat oomFallback 降级到下一个 profile（仅精细档有降级链）。
    pub fn with_profile(&self, profile: BrushProfile) -> Self {
        let spec = profile.spec();
        let mut next = self.clone();
        next.brush_profile = profile;
        next.brush_default_steps = spec.total_steps;
        next.max_splats = spec.max_splats;
        next.growth_grad_threshold = spec.growth_grad_threshold;
        next.growth_select_fraction = spec.growth_select_fraction;
        next.growth_stop_iter = spec.growth_stop_iter;
        next
    }
}

/// OOOSplat `presets/panorama_training.rs`：全景任务用独立 OOOBrush 配方。
/// 点预算只是上限，训练仍按场景自行增密；显存不足时按 `panorama_memory_max_splats` 收紧。
#[derive(Debug, Clone, Copy)]
pub struct PanoramaBrushRecipe {
    pub total_steps: u32,
    pub max_splats: u32,
    pub growth_grad_threshold: f64,
    pub growth_select_fraction: f64,
    pub growth_stop_iter: u32,
    pub refine_every: u32,
}

pub fn panorama_memory_max_splats(quality: Quality, memory_mb: Option<u64>) -> u32 {
    match memory_mb {
        Some(n) if n >= 24 * 1024 => 10_000_000,
        Some(n) if n >= 16 * 1024 => 7_500_000,
        Some(n) if n >= 12 * 1024 => match quality {
            Quality::Balanced => 3_000_000,
            _ => 5_000_000,
        },
        Some(n) if n >= 8 * 1024 => match quality {
            Quality::Fine => 3_000_000,
            _ => 2_000_000,
        },
        _ => 1_000_000,
    }
}

pub fn panorama_brush_recipe(quality: Quality, memory_mb: Option<u64>) -> PanoramaBrushRecipe {
    let (total_steps, requested_cap, threshold, fraction, stop) = match quality {
        Quality::Fast => (12_000, 1_000_000, 0.0018, 0.20, 10_000),
        Quality::Balanced => (30_000, 5_000_000, 0.0012, 0.25, 25_000),
        Quality::Fine => (45_000, 10_000_000, 0.0010, 0.30, 38_000),
    };
    PanoramaBrushRecipe {
        total_steps,
        max_splats: requested_cap.min(panorama_memory_max_splats(quality, memory_mb)),
        growth_grad_threshold: threshold,
        growth_select_fraction: fraction,
        growth_stop_iter: stop,
        refine_every: 200,
    }
}

/// 迭代数下限：2DGS 的致密化要到 500 次才开始，太少连点都铺不满
pub const MIN_ITERS: u32 = 2_000;
/// 迭代数上限：再多只是精修，纯浪费时间
pub const MAX_ITERS: u32 = 60_000;
/// 长边下限：低于这个 COLMAP 很难配准
pub const MIN_SIDE: u32 = 640;
pub const MAX_SIDE: u32 = 4_096;

/// OOOSplat `shared.minimumSelectedFrames`
pub const MINIMUM_SELECTED_FRAMES: u64 = 30;

/// OOOSplat 的 `scaled_dimensions`：超过 max_long_edge 才等比缩小（四舍五入，至少 1）。
pub fn scaled_dimensions(width: u32, height: u32, max_long_edge: u32) -> (u32, u32) {
    let long_edge = width.max(height).max(1);
    if max_long_edge == 0 || long_edge <= max_long_edge {
        return (width.max(1), height.max(1));
    }
    let scale = max_long_edge as f64 / long_edge as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

/// OOOSplat `QualityV2FrameSelection.create_plan`：返回要抽取的源帧索引（升序、去重）。
#[derive(Debug, Clone)]
pub struct VideoFramePlan {
    pub selected: Vec<u64>,
    /// uniform_frames(video, rescue_count)：Bridge Backfill 的补帧候选池
    pub candidates: Vec<u64>,
    pub initial_fps: f64,
    pub rescue_fps: f64,
    pub rescue_frames: usize,
}

pub fn plan_video_frames(
    fps_target: f64,
    rescue_target: f64,
    source_fps: f64,
    duration: f64,
    total_frames: u64,
) -> VideoFramePlan {
    if total_frames == 0 || !(source_fps > 0.0) || !(duration > 0.0) {
        return VideoFramePlan {
            selected: Vec::new(),
            candidates: Vec::new(),
            initial_fps: fps_target,
            rescue_fps: rescue_target,
            rescue_frames: 0,
        };
    }
    let minimum_required_fps = MINIMUM_SELECTED_FRAMES as f64 / duration;
    let initial_fps = fps_target
        .max(minimum_required_fps)
        .min(source_fps);
    let rescue_fps = rescue_target
        .max(minimum_required_fps)
        .min(source_fps);
    let initial_count = ((duration * initial_fps).round() as u64).clamp(1, total_frames);
    let rescue_count = ((duration * rescue_fps).round() as u64).clamp(initial_count, total_frames);

    let frame_at = |count: u64, position: u64| -> u64 {
        (((position as f64 * total_frames as f64) / count as f64).floor()
            .min((total_frames.saturating_sub(1)) as f64)) as u64
    };
    // uniform_frames(video, rescue_count)
    let mut candidates = Vec::new();
    for position in 0..rescue_count {
        let idx = frame_at(rescue_count, position);
        if candidates.last().copied() != Some(idx) {
            candidates.push(idx);
        }
    }
    // subset(candidates, initial_count)
    let selected = if initial_count as usize >= candidates.len() {
        candidates.clone()
    } else {
        let total = candidates.len();
        let count = initial_count as usize;
        let mut out = Vec::new();
        for position in 0..count {
            let pool = position * total / count;
            if out.last().copied() != Some(candidates[pool]) {
                out.push(candidates[pool]);
            }
        }
        out
    };
    VideoFramePlan {
        selected,
        rescue_frames: candidates.len(),
        candidates,
        initial_fps,
        rescue_fps,
    }
}

/// OOOSplat `bridges.trigger_ratio`：初始注册率低于 80% 才自动补帧。
pub const BRIDGE_TRIGGER_RATIO: f64 = 0.8;

/// 一次 Bridge Backfill 的选择结果（对应 OOOSplat `BridgeBackfillPlan`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BridgeBackfillPlan {
    pub available_budget: usize,
    pub selected_frame_indices: Vec<u64>,
    pub internal_bridge_count: usize,
    pub edge_extension_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GapKind {
    Internal,
    Edge,
}

#[derive(Debug, Clone, Copy)]
struct Gap {
    start: u64,
    end: u64,
    kind: GapKind,
}

impl Gap {
    fn span(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

fn gap_priority(gap: Gap) -> u8 {
    match gap.kind {
        GapKind::Internal => 1,
        GapKind::Edge => 0,
    }
}

/// 从已选源帧中找「未注册连续段」，左右锚点是已注册帧；两端都无锚点的不成缺口。
fn unregistered_gaps(selected: &[u64], registered: &std::collections::BTreeSet<u64>) -> Vec<Gap> {
    let mut gaps = Vec::new();
    let mut position = 0usize;
    while position < selected.len() {
        if registered.contains(&selected[position]) {
            position += 1;
            continue;
        }
        let start_position = position;
        while position < selected.len() && !registered.contains(&selected[position]) {
            position += 1;
        }
        let end_position = position;
        let left = start_position
            .checked_sub(1)
            .and_then(|index| selected.get(index))
            .filter(|frame| registered.contains(frame));
        let right = selected
            .get(end_position)
            .filter(|frame| registered.contains(frame));
        let (start, end, kind) = match (left, right) {
            (Some(left), Some(right)) => (*left, *right, GapKind::Internal),
            (None, Some(right)) => (selected[0], *right, GapKind::Edge),
            (Some(left), None) => (*left, *selected.last().expect("selected is not empty"), GapKind::Edge),
            (None, None) => continue,
        };
        if start < end {
            gaps.push(Gap { start, end, kind });
        }
    }
    gaps
}

fn midpoint_candidate(gap: Gap, candidates: &[u64], excluded: &std::collections::BTreeSet<u64>) -> Option<u64> {
    let midpoint = gap.start as f64 + gap.span() as f64 / 2.0;
    candidates
        .iter()
        .copied()
        .filter(|&frame| frame > gap.start && frame < gap.end && !excluded.contains(&frame))
        .min_by(|&left, &right| {
            let ld = (left as f64 - midpoint).abs();
            let rd = (right as f64 - midpoint).abs();
            ld.partial_cmp(&rd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.cmp(&right))
        })
}

/// 移植 OOOSplat `plan_bridge_backfill`：只在候选池（rescue_count 的那组源帧）里挑，
/// 预算 = max(0, rescue_frames - 已选帧数)，内部缺口优先于两端外延，同一缺口先取中点；
/// 每轮重新计算缺口，不要求填满预算。
pub fn plan_bridge_backfill(
    frame_plan: &VideoFramePlan,
    registered_source_indices: &std::collections::BTreeSet<u64>,
    initial_input_images: usize,
) -> BridgeBackfillPlan {
    let mut out = BridgeBackfillPlan {
        available_budget: frame_plan.rescue_frames.saturating_sub(initial_input_images),
        ..Default::default()
    };
    let registered_count = frame_plan
        .selected
        .iter()
        .filter(|index| registered_source_indices.contains(index))
        .count();
    if registered_count == 0
        || frame_plan.selected.is_empty()
        || initial_input_images == 0
        || out.available_budget == 0
        || registered_count as f64 / initial_input_images as f64 >= BRIDGE_TRIGGER_RATIO
    {
        return out;
    }
    let mut excluded: std::collections::BTreeSet<u64> = frame_plan.selected.iter().copied().collect();
    let mut added = Vec::new();
    let mut internal_count = 0usize;
    let mut edge_count = 0usize;
    let mut gaps = unregistered_gaps(&frame_plan.selected, registered_source_indices);
    while added.len() < out.available_budget {
        let best = gaps
            .iter()
            .enumerate()
            .filter_map(|(index, gap)| {
                midpoint_candidate(*gap, &frame_plan.candidates, &excluded)
                    .map(|candidate| (index, *gap, candidate))
            })
            .max_by(|(_, lg, lc), (_, rg, rc)| {
                gap_priority(*lg)
                    .cmp(&gap_priority(*rg))
                    .then_with(|| lg.span().cmp(&rg.span()))
                    .then_with(|| rg.start.cmp(&lg.start))
                    .then_with(|| rc.cmp(lc))
            })
            .map(|(index, gap, candidate)| (index, gap, candidate));
        let Some((index, gap, candidate)) = best else {
            break;
        };
        gaps.swap_remove(index);
        excluded.insert(candidate);
        added.push(candidate);
        match gap.kind {
            GapKind::Internal => internal_count += 1,
            GapKind::Edge => edge_count += 1,
        }
        for child in [
            Gap { start: gap.start, end: candidate, kind: gap.kind },
            Gap { start: candidate, end: gap.end, kind: gap.kind },
        ] {
            if child.span() > 1
                && midpoint_candidate(child, &frame_plan.candidates, &excluded).is_some()
            {
                gaps.push(child);
            }
        }
    }
    out.selected_frame_indices = added;
    out.internal_bridge_count = internal_count;
    out.edge_extension_count = edge_count;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(iters: Option<u32>, side: Option<u32>) -> TrainOverrides {
        TrainOverrides {
            iterations: iters,
            long_side: side,
            trainer: None,
        }
    }

    #[test]
    fn balanced_defaults_align_ooosplat_profiles() {
        let p = Plan::from_with_memory(Quality::Balanced, None);
        assert_eq!(p.iterations, 20_000);
        assert_eq!(p.long_side, 1920);
        assert_eq!(p.sfm_max_image_size, 1600);
        assert_eq!(p.max_features, 8192);
        assert_eq!(p.fps, 8.0);
        assert_eq!(p.rescue_fps, 12.0);
        assert_eq!(p.max_sh_degree, 3);
        assert_eq!(p.brush_profile, BrushProfile::Balanced);
        assert_eq!(p.max_splats, 1_000_000);
        assert_eq!(p.growth_grad_threshold, 0.002);
        assert_eq!(p.growth_select_fraction, 0.12);
        assert_eq!(p.growth_stop_iter, 13_000);
        assert_eq!(p.clone().with_trainer(Quality::Fast, Trainer::Brush).iterations, 8_000);
        assert_eq!(p.clone().with_trainer(Quality::Balanced, Trainer::Brush).iterations, 15_000);
        assert_eq!(p.clone().with_trainer(Quality::Fine, Trainer::Brush).iterations, 30_000);
        assert_eq!(p.with_trainer(Quality::Balanced, Trainer::S2d).iterations, 20_000);
    }

    #[test]
    fn fast_profile_aligns_ooosplat() {
        let p = Plan::from_with_memory(Quality::Fast, Some(16_376));
        assert_eq!(p.long_side, 1600);
        assert_eq!(p.sfm_max_image_size, 1200);
        assert_eq!(p.fps, 6.0);
        assert_eq!(p.rescue_fps, 9.0);
        assert_eq!(p.max_features, 4096);
        assert_eq!(p.max_splats, 500_000);
        assert_eq!(p.growth_grad_threshold, 0.0022);
        assert_eq!(p.growth_select_fraction, 0.11);
        assert_eq!(p.growth_stop_iter, 7_000);
        assert_eq!(p.brush_profile, BrushProfile::Fast);
    }

    #[test]
    fn fine_profile_follows_gpu_memory_tiers() {
        let low = Plan::from_with_memory(Quality::Fine, None);
        assert_eq!(low.brush_profile, BrushProfile::HighLow);
        assert_eq!(low.long_side, 3200);
        assert_eq!(low.sfm_max_image_size, 3200);
        assert_eq!(low.max_splats, 1_200_000);
        assert_eq!(low.growth_grad_threshold, 0.0018);
        assert_eq!(low.growth_select_fraction, 0.13);
        assert_eq!(low.growth_stop_iter, 21_000);

        let standard = Plan::from_with_memory(Quality::Fine, Some(8_192));
        assert_eq!(standard.brush_profile, BrushProfile::HighStandard);
        assert_eq!(standard.long_side, 3840);
        assert_eq!(standard.sfm_max_image_size, 3200);
        assert_eq!(standard.max_splats, 1_500_000);
        assert_eq!(standard.growth_grad_threshold, 0.0016);
        assert_eq!(standard.growth_stop_iter, 23_000);
        assert_eq!(
            standard.brush_profile.spec().oom_fallback,
            Some(BrushProfile::HighLow)
        );

        let large = Plan::from_with_memory(Quality::Fine, Some(12_288));
        assert_eq!(large.brush_profile, BrushProfile::HighLarge);
        assert_eq!(large.long_side, 0, "highLarge 不缩放源视频/原图");
        assert_eq!(large.sfm_max_image_size, 3200);
        assert_eq!(large.max_splats, 4_000_000);
        assert_eq!(large.growth_grad_threshold, 0.0015);
        assert_eq!(large.growth_select_fraction, 0.15);
        assert_eq!(large.growth_stop_iter, 24_000);
        assert_eq!(
            large.brush_profile.spec().oom_fallback,
            Some(BrushProfile::HighStandard)
        );
        assert_eq!(large.undistort_long_side(), -1);
    }

    #[test]
    fn overrides_replace_defaults() {
        let p = Plan::with_overrides(Quality::Balanced, &o(Some(12_000), Some(1280)));
        assert_eq!(p.iterations, 12_000);
        assert_eq!(p.long_side, 1280);
        assert_eq!(p.sfm_max_image_size, 1280);
        assert_eq!(p.undistort_long_side(), 1280);
        // 其他参数不该被带偏
        assert_eq!(p.fps, 8.0);
        assert_eq!(p.resolution, 1);
    }

    #[test]
    fn empty_or_zero_overrides_keep_defaults() {
        let p = Plan::with_overrides(Quality::Fine, &o(None, None));
        assert_eq!(p.iterations, 30_000);
        assert_eq!(p.long_side, Plan::from(Quality::Fine).long_side);

        let p = Plan::with_overrides(Quality::Fine, &o(Some(0), Some(0)));
        assert_eq!(p.iterations, 30_000);
        assert_eq!(p.long_side, Plan::from(Quality::Fine).long_side);
    }

    #[test]
    fn checkpoints_cover_early_and_final_iterations() {
        let p = Plan::from_with_memory(Quality::Fine, None).with_trainer(Quality::Fine, Trainer::Brush);
        assert_eq!(
            p.checkpoint_iterations(),
            vec![1000, 3000, 7000, 15000, 30000]
        );

        let p = Plan::with_overrides(Quality::Fast, &o(Some(2000), None));
        assert_eq!(p.checkpoint_iterations(), vec![1000, 2000]);
    }

    #[test]
    fn silly_values_are_clamped() {
        let p = Plan::with_overrides(Quality::Fast, &o(Some(50), Some(100)));
        assert_eq!(p.iterations, MIN_ITERS);
        assert_eq!(p.long_side, MIN_SIDE);

        let p = Plan::with_overrides(Quality::Fast, &o(Some(999_999), Some(99_999)));
        assert_eq!(p.iterations, MAX_ITERS);
        assert_eq!(p.long_side, MAX_SIDE);
    }

    #[test]
    fn scaled_dimensions_match_ooosplat() {
        assert_eq!(scaled_dimensions(3840, 2160, 1600), (1600, 900));
        assert_eq!(scaled_dimensions(3840, 2160, 1920), (1920, 1080));
        assert_eq!(scaled_dimensions(1920, 1080, 3200), (1920, 1080));
        assert_eq!(scaled_dimensions(1080, 1920, 1920), (1080, 1920));
    }

    #[test]
    fn video_frame_plan_matches_ooosplat_quality_v2() {
        // 30fps / 60s / 1800 帧
        let fast = plan_video_frames(6.0, 9.0, 30.0, 60.0, 1800);
        assert_eq!(fast.selected.len(), 360);
        assert_eq!(fast.rescue_frames, 540);
        assert!((fast.initial_fps - 6.0).abs() < 1e-9);
        assert_eq!(fast.selected[0], 0);
        // 候选池 540 帧（每 3.33 帧取 1）再抽 360 → 第 2 张落在源帧 3
        assert_eq!(fast.selected[1], 3);
        assert_eq!(*fast.selected.last().unwrap(), 1793);

        let balanced = plan_video_frames(8.0, 12.0, 30.0, 60.0, 1800);
        assert_eq!(balanced.selected.len(), 480);
        assert_eq!(balanced.rescue_frames, 720);

        let high = plan_video_frames(12.0, 15.0, 30.0, 60.0, 1800);
        assert_eq!(high.selected.len(), 720);
        assert_eq!(high.rescue_frames, 900);
    }

    #[test]
    fn short_video_keeps_thirty_frame_minimum_without_exceeding_source() {
        let plan = plan_video_frames(6.0, 9.0, 30.0, 3.0, 90);
        assert_eq!(plan.selected.len(), 30);
        assert_eq!(plan.rescue_frames, 30);

        let short = plan_video_frames(6.0, 9.0, 20.0, 1.0, 20);
        assert_eq!(short.selected.len(), 20);
    }

    #[test]
    fn oom_fallback_chain_matches_config() {
        let p = Plan::from_with_memory(Quality::Fine, Some(12_288));
        let next = p.with_profile(BrushProfile::HighStandard);
        assert_eq!(next.max_splats, 1_500_000);
        assert_eq!(next.growth_grad_threshold, 0.0016);
        let low = next.with_profile(BrushProfile::HighLow);
        assert_eq!(low.max_splats, 1_200_000);
        assert_eq!(
            low.brush_profile.spec().oom_fallback,
            Some(BrushProfile::HighEmergency)
        );
        assert_eq!(
            BrushProfile::HighLarge.spec().oom_fallback,
            Some(BrushProfile::HighStandard)
        );
        assert_eq!(
            BrushProfile::HighStandard.spec().oom_fallback,
            Some(BrushProfile::HighLow)
        );
    }

    fn bridge_plan(selected: &[u64], candidates: &[u64]) -> VideoFramePlan {
        VideoFramePlan {
            selected: selected.to_vec(),
            candidates: candidates.to_vec(),
            initial_fps: 6.0,
            rescue_fps: 9.0,
            rescue_frames: candidates.len(),
        }
    }

    #[test]
    fn bridge_skips_when_eighty_percent_registered() {
        let plan = bridge_plan(&[0, 10, 20, 30, 40], &[0, 5, 10, 15, 20, 25, 30, 35, 40]);
        let registered: std::collections::BTreeSet<u64> = [0, 10, 20, 30].into_iter().collect();
        let report = plan_bridge_backfill(&plan, &registered, 5);
        assert_eq!(report.available_budget, 4);
        assert!(report.selected_frame_indices.is_empty());
    }

    #[test]
    fn bridge_bisects_longest_internal_gap_and_respects_budget() {
        let plan = bridge_plan(
            &[0, 20, 40, 60, 80, 100],
            &(0..=100).step_by(10).collect::<Vec<_>>(),
        );
        let registered: std::collections::BTreeSet<u64> = [0, 20, 80, 100].into_iter().collect();
        let report = plan_bridge_backfill(&plan, &registered, 6);
        // 已注册的是 0/20/80/100，只有 20..80 是未注册连续段（40、60 相邻连成一段）：
        // 预算 5，但候选池只到已选范围内，先取中点 50，再拆成左半 30、右半 70，之后无候选可填
        assert_eq!(report.available_budget, 5);
        assert_eq!(report.selected_frame_indices, vec![50, 30, 70]);
    }

    #[test]
    fn bridge_never_picks_existing_or_exceeds_budget() {
        let plan = bridge_plan(
            &[0, 20, 40, 60, 80, 100],
            &(0..=100).step_by(5).collect::<Vec<_>>(),
        );
        let registered: std::collections::BTreeSet<u64> = [0, 100].into_iter().collect();
        let report = plan_bridge_backfill(&plan, &registered, 6);
        assert_eq!(report.available_budget, 15);
        assert_eq!(report.selected_frame_indices.len(), 15);
        let existing: std::collections::BTreeSet<u64> = plan.selected.iter().copied().collect();
        assert!(report
            .selected_frame_indices
            .iter()
            .all(|index| !existing.contains(index)));
        let unique: std::collections::BTreeSet<u64> =
            report.selected_frame_indices.iter().copied().collect();
        assert_eq!(unique.len(), report.selected_frame_indices.len());
    }
}