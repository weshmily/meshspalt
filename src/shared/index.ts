/**
 * 前后端共用的类型。字段名跟 Rust 侧的 `#[serde(rename_all = "camelCase")]`
 * 一一对应，改一边记得改另一边（这是最容易"编译通过、一点就崩"的地方）。
 */

export type StageStatus = "pending" | "running" | "done" | "failed" | "skipped";
export type TaskStatus = "draft" | "running" | "paused" | "failed" | "done";
export type Mode = "image" | "fused";
export type Quality = "fast" | "balanced" | "fine";

/** 视频投影：auto = 有 ERP 元数据按全景，只有 2:1 尺寸则要求用户选择 */
export type VideoProjection = "auto" | "perspective" | "equirectangular";

export interface PanoramaConfig {
  version: number;
  sfmWidth: number;
  sfmHeight: number;
  faceSize: number;
  fieldOfViewDegrees: number;
}

export type StageKey =
  | "analyze"
  | "frames"
  | "colmap"
  | "train"
  | "mesh"
  | "tiles"
  | "report";

export interface StageState {
  key: StageKey | string;
  label: string;
  status: StageStatus;
  /** 0~1；null 表示不定态（引擎不给进度） */
  progress: number | null;
  detail?: string;
  startedAt?: number;
  finishedAt?: number;
}

export interface Stats {
  images: number;
  videos: number;
  clouds: number;
  totalBytes: number;
  frames: number;
}

export interface Metrics {
  psnr?: number;
  iteration?: number;
  totalIterations?: number;
  registered?: number;
  /** 实际跑的训练器：2dgs / brush（老工程可能是 3dgs / fastgs） */
  trainer?: Trainer;
}

/** 跑之前选的产物开关：不勾就整段跳过 */
export interface TaskOptions {
  mesh: boolean;
  tiles: boolean;
}

export interface Outputs {
  splat?: string;
  mesh?: string;
  tiles?: string;
  cloudTiles?: string;
  mergedTiles?: string;
  report?: string;
}

/** 手改的训练参数：留空就用档位默认 */
/** 训练器：2DGS 贴表面出网格，OOOBrush 只出泼溅（替代原 3DGS / FastGS） */
export type Trainer = "2dgs" | "brush";

export const TRAINER_LABELS: Record<Trainer, string> = {
  "2dgs": "2DGS",
  brush: "OOOBrush",
};

/** 只有 2DGS 有可靠法向，能进 TSDF 出网格 */
export function trainerMakesMesh(t: string): boolean {
  return t === "2dgs";
}

/**
 * 不出网格时自动挑哪个：OOOBrush 优先，没装退 2DGS。
 * 这里只管"期望值"给界面显示，真跑的时候后端按引擎体检结果再确认一次。
 */
export function autoTrainer(options: Pick<TaskOptions, "mesh">): Trainer {
  return options.mesh ? "2dgs" : "brush";
}

export interface TrainOverrides {
  /** 训练迭代数（2DGS 致密化在 15000 就停，后面只是精修） */
  iterations?: number;
  /** 训练长边，同时决定抽帧尺寸与 COLMAP 的 max_image_size */
  longSide?: number;
  /** 手选训练器；不填 = 自动（出网格 → 2DGS，不出 → OOOBrush，没装退 2DGS） */
  trainer?: Trainer;
}

export type ReshootCondition = "good" | "appearance" | "geometry";
export type ReshootReconstruction = "incremental" | "full";

/** 补拍派生任务：在完成的任务上追加新素材后继续训练，原任务与产物不动 */
export interface ReshootInfo {
  sourceTaskId: string;
  sourceName: string;
  sourceProjectDir: string;
  supplementDir: string;
  condition: ReshootCondition;
  reconstruction: ReshootReconstruction;
  warmStart: boolean;
  cameraSame: boolean;
  framesImported: boolean;
  fallbackFull: boolean;
}

export const RESHOOT_CONDITIONS: {
  value: ReshootCondition;
  label: string;
  desc: string;
}[] = [
  {
    value: "good",
    label: "原模型整体正常，补充细节",
    desc: "增量注册新帧（旧位姿固定）+ 用原高斯初始化（OOOBrush），按当前档位正常重训",
  },
  {
    value: "appearance",
    label: "结构正常但效果不满意",
    desc: "增量注册新帧，但从头训练高斯",
  },
  {
    value: "geometry",
    label: "明显变形或错位",
    desc: "全部素材从头跑位姿解算与训练（冷启动）",
  },
];

export interface Task {
  id: string;
  name: string;
  sourceDir: string;
  projectDir: string;
  mode: Mode;
  quality: Quality;
  /** 新建时的视频投影选择；auto 在全景元数据确认或用户选择后落成具体值 */
  videoProjection?: VideoProjection;
  /** 全景任务解析后的 SfM / 训练面参数；普通任务没有 */
  panorama?: PanoramaConfig;
  /** 手改的训练参数，空对象表示全按档位走 */
  overrides?: TrainOverrides;
  options: TaskOptions;
  reshoot?: ReshootInfo;
  /** OOOSplat Bridge Backfill 自动补帧结果 */
  bridge?: BridgeInfo;
  /** 从任务列表藏起来（"删除但保留本地文件"），文件还在，可以恢复 */
  hidden: boolean;
  status: TaskStatus;
  createdAt: number;
  updatedAt: number;
  stages: StageState[];
  stats: Stats;
  metrics: Metrics;
  outputs: Outputs;
  error?: string;
}

export interface BridgeInfo {
  status: "not_needed" | "no_budget" | "completed" | "failed_rolled_back" | string;
  initialRegistered: number;
  initialInput: number;
  initialRatio: number;
  budget: number;
  addedFrames: number;
  finalRegistered?: number;
  finalInput?: number;
  finalRatio?: number;
}

export interface PreviewProgressEvent {
  taskId: string;
  which: PreviewSource;
  requestId: string;
  progress: number;
  label: string;
}

export interface AppSettings {
  projectsRoot: string;
  defaultRoot: string;
  isDefault: boolean;
}

/** 视口删点保存的结果 */
export interface PointEditResult {
  path: string;
  verts: number;
  faces: number;
  removed: number;
}

/** 预览源：高斯 / 网格 */
export type PreviewSource = "splat" | "mesh";

/** 这类阶段在顶栏以开关形式出现，不进左侧阶段列表 */
export const OPTIONAL_STAGES: string[] = ["mesh", "tiles"];

export interface AppInfo {
  name: string;
  version: string;
  os: string;
  arch: string;
  inTauri: boolean;
  projectsRoot: string;
}

export interface EngineStatus {
  id: string;
  label: string;
  found: boolean;
  version?: string;
  path?: string;
}

export interface ScanPanorama {
  fileName: string;
  /** 单目、已拼接、完整 360×180、2:1 ERP MP4，可按全景处理 */
  eligible: boolean;
  /** FFprobe 明确带 equirectangular 球面元数据 */
  confirmedErp: boolean;
  /** 只有 2:1 画幅线索，需要用户确认普通视频还是全景视频 */
  requiresChoice: boolean;
  unsupported: boolean;
  reason: string;
}

export interface ScanInfo {
  stats: Stats;
  mode: Mode;
  sample: string[];
  panorama?: ScanPanorama;
}

export interface LogEvent {
  taskId: string;
  stage: string;
  line: string;
}

export const STAGE_ORDER: StageKey[] = [
  "analyze",
  "frames",
  "colmap",
  "train",
  "mesh",
  "tiles",
  "report",
];

export const STAGE_LABELS: Record<StageKey, string> = {
  analyze: "素材分析",
  frames: "抽帧",
  colmap: "位姿解算",
  train: "训练",
  mesh: "出网格",
  tiles: "切片",
  report: "报告",
};

export const QUALITY_LABELS: Record<Quality, string> = {
  fast: "快速",
  balanced: "均衡",
  fine: "精细",
};

/**
 * 各档位默认值（对齐 OOOSplat 自动优化开启的 brushProfiles）：
 * 快速 fast 1600 长边 / 6 fps；均衡 balanced 1920 / 8 fps；
 * 精细按显存选 highLarge（原图）/ highStandard（3840）/ highLow（3200），0 = 自动。
 */
export const QUALITY_DEFAULTS: Record<
  Quality,
  { iterations: number; longSide: number; fps: number }
> = {
  fast: { iterations: 15000, longSide: 1600, fps: 6 },
  balanced: { iterations: 20000, longSide: 1920, fps: 8 },
  fine: { iterations: 30000, longSide: 0, fps: 12 },
};

/** 各训练器的默认迭代数（与后端 planner.rs 对齐：OOOBrush 按 OOOSplat 三档 8k/15k/30k） */
export function trainerIterations(quality: Quality, trainer: "" | Trainer): number {
  if (quality === "fine") return 30000;
  if (trainer === "brush") return quality === "fast" ? 8000 : 15000;
  return quality === "fast" ? 15000 : 20000;
}

export const QUALITY_HINTS: Record<Quality, string> = {
  fast: "OOOSplat fast：6 fps / 工作长边 1600 / SFM 1200 · OOOBrush 8k（2DGS 15k）",
  balanced: "OOOSplat balanced：8 fps / 工作长边 1920 / SFM 1600 · OOOBrush 15k（2DGS 20k）· 交付默认",
  fine: "OOOSplat high：12 fps / 按显存选 3200·3840·原图 / SFM 3200 · 30k 迭代 · 要看清螺栓",
};

export function emptyStats(): Stats {
  return { images: 0, videos: 0, clouds: 0, totalBytes: 0, frames: 0 };
}

export function humanSize(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return i === 0 ? `${bytes} B` : `${v.toFixed(1)} ${units[i]}`;
}
