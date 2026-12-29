import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppInfo,
  AppSettings,
  EngineStatus,
  LogEvent,
  PointEditResult,
  PreviewProgressEvent,
  Quality,
  ReshootCondition,
  ScanInfo,
  Task,
  TaskOptions,
  TrainOverrides,
  VideoProjection,
} from "@/shared";

/** 浏览器里跑 vite dev 时没有 Tauri 运行时，这里统一兜底，别让页面白屏 */
export function inTauri(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

/** 统一错误信息：Rust 侧 command 返回的 Err(String) 会是字符串本身 */
export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}

export async function fetchAppInfo(): Promise<AppInfo> {
  if (!inTauri()) {
    return {
      name: "MeshSplat",
      version: "0.1.0",
      os: "browser",
      arch: "-",
      inTauri: false,
      projectsRoot: "",
    };
  }
  return invoke<AppInfo>("app_info");
}

export async function probeEngines(force = false): Promise<EngineStatus[]> {
  if (!inTauri()) return [];
  try {
    return await invoke<EngineStatus[]>("probe_engines", { force });
  } catch {
    return [];
  }
}

export async function listTasks(): Promise<Task[]> {
  if (!inTauri()) return [];
  try {
    return await invoke<Task[]>("list_tasks");
  } catch {
    return [];
  }
}

/** 打开磁盘上已有工程（工程目录 / 工程根 / project.json 均可），返回导入后的任务 */
export async function openProject(path: string): Promise<Task[]> {
  return invoke<Task[]>("open_project", { path });
}

export async function pickDirectory(title: string, defaultPath?: string): Promise<string | null> {
  if (!inTauri()) return null;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    directory: true,
    multiple: false,
    title,
    defaultPath,
  });
  return typeof picked === "string" ? picked : null;
}

export async function scanSource(path: string): Promise<ScanInfo> {
  return invoke<ScanInfo>("scan_source", { path });
}

export async function createTask(input: {
  name: string;
  sourceDir: string;
  quality: Quality;
  options?: TaskOptions;
  overrides?: TrainOverrides;
  projection?: VideoProjection;
}): Promise<Task> {
  return invoke<Task>("create_task", {
    name: input.name,
    sourceDir: input.sourceDir,
    quality: input.quality,
    options: input.options,
    overrides: input.overrides,
    projection: input.projection,
  });
}

/** 基于已完成任务创建补拍派生任务（原任务/产物不动） */
export async function createReshootTask(input: {
  sourceTaskId: string;
  supplementDir: string;
  condition: ReshootCondition;
  cameraSame?: boolean;
}): Promise<Task> {
  return invoke<Task>("create_reshoot_task", {
    sourceTaskId: input.sourceTaskId,
    supplementDir: input.supplementDir,
    condition: input.condition,
    cameraSame: input.cameraSame ?? false,
  });
}

export async function getSettings(): Promise<AppSettings> {
  if (!inTauri()) {
    return { projectsRoot: "", defaultRoot: "", isDefault: true };
  }
  return invoke<AppSettings>("get_settings");
}

export async function setProjectsRoot(path: string | null): Promise<string> {
  return invoke<string>("set_projects_root", { path });
}

export async function setTaskOptions(
  id: string,
  options: TaskOptions,
): Promise<Task> {
  return invoke<Task>("set_task_options", { id, options });
}

/** kind: splat / mesh_ply / mesh_glb / tiles / tiles_merged */
export async function exportArtifact(
  id: string,
  kind: string,
  destDir: string,
): Promise<string> {
  return invoke<string>("export_artifact", { id, kind, destDir });
}

/** 开始流式导出编辑后的高斯：清空/创建目标文件 */
export async function beginEditedSplatExport(
  id: string,
  destPath: string,
): Promise<string> {
  return invoke<string>("begin_edited_splat_export", { id, destPath });
}

/** 追加一块编辑后高斯的 PLY 原始字节到目标文件 */
export async function appendEditedSplatChunk(
  destPath: string,
  chunk: Uint8Array,
): Promise<number> {
  return invoke<number>("append_edited_splat_chunk", chunk, {
    headers: {
      "x-meshsplat-path": encodeURIComponent(destPath),
    },
  });
}

/** 导出中途失败时清理写了一半的文件 */
export async function cancelEditedSplatExport(destPath: string): Promise<void> {
  await invoke("cancel_edited_splat_export", { destPath });
}

/** 导出单个文件到用户选定的完整路径：splat / mesh_ply / mesh_glb */
export async function exportFileArtifact(
  id: string,
  kind: string,
  destPath: string,
): Promise<string> {
  return invoke<string>("export_file", { id, kind, destPath });
}

/**
 * 取视口要画的点。后端返回的是裸二进制（不是 JSON），invoke 这里拿到的就是
 * ArrayBuffer —— 40 字节头 + xyz f32 + rgb u8。
 */
export async function previewPoints(
  id: string,
  which: "splat" | "mesh",
  requestId?: string,
): Promise<ArrayBuffer> {
  return invoke<ArrayBuffer>("preview_points", {
    id,
    which,
    requestId: requestId ?? null,
  });
}

export async function onPreviewProgress(
  cb: (ev: PreviewProgressEvent) => void,
): Promise<UnlistenFn | null> {
  if (!inTauri()) return null;
  return listen<PreviewProgressEvent>("preview://progress", (e) => cb(e.payload));
}

/** 视口删完点后落盘：removed 是源文件里的顶点下标 */
export async function savePointEdit(
  id: string,
  which: "splat" | "mesh",
  removed: number[],
  name?: string,
): Promise<PointEditResult> {
  return invoke<PointEditResult>("save_point_edit", { id, which, removed, name });
}

export async function startTask(id: string): Promise<void> {
  await invoke("start_task", { id });
}

/** 带参数重新生成：覆盖质量档位/训练器/出网格选项后清空旧产物从头跑 */
export async function regenerateTask(
  id: string,
  input: { quality: Quality; options: TaskOptions; overrides?: TrainOverrides },
): Promise<void> {
  await invoke("regenerate_task", {
    id,
    quality: input.quality,
    options: input.options,
    overrides: input.overrides,
  });
}

/** 导出前按需切片：只跑 tiles 阶段，期间推 task://update 供进度条显示 */
export async function sliceTask(id: string): Promise<Task> {
  return invoke<Task>("slice_task", { id });
}

export async function cancelTask(id: string): Promise<void> {
  await invoke("cancel_task", { id });
}

export async function retryFrom(id: string, stage: string): Promise<void> {
  await invoke("retry_from", { id, stage });
}

/** deleteFiles=true 连工程目录一起删；false 只从列表里藏起来（文件全留） */
export async function deleteTask(id: string, deleteFiles = false): Promise<void> {
  await invoke("delete_task", { id, deleteFiles });
}

/** 把藏起来的任务放回列表 */
export async function restoreTask(id: string): Promise<Task> {
  return invoke<Task>("restore_task", { id });
}

export async function readLog(
  id: string,
  stage: string,
  tail = 300,
): Promise<string[]> {
  if (!inTauri()) return [];
  try {
    return await invoke<string[]>("read_log", { id, stage, tail });
  } catch {
    return [];
  }
}

export async function readReport(id: string): Promise<string> {
  if (!inTauri()) throw new Error("浏览器预览里读不到报告，用桌面端打开");
  return invoke<string>("read_report", { id });
}

export async function openPath(path: string): Promise<void> {
  await invoke("open_path", { path });
}

export async function onTaskUpdate(
  cb: (task: Task) => void,
): Promise<UnlistenFn | null> {
  if (!inTauri()) return null;
  return listen<Task>("task://update", (e) => cb(e.payload));
}

export async function onTaskLog(
  cb: (ev: LogEvent) => void,
): Promise<UnlistenFn | null> {
  if (!inTauri()) return null;
  return listen<LogEvent>("task://log", (e) => cb(e.payload));
}

export async function onTaskDone(
  cb: (id: string) => void,
): Promise<UnlistenFn | null> {
  if (!inTauri()) return null;
  return listen<string>("task://done", (e) => cb(e.payload));
}
