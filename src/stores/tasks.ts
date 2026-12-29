import { computed, ref } from "vue";
import { defineStore } from "pinia";
import type {
  Quality,
  ReshootCondition,
  Task,
  TaskOptions,
  TrainOverrides,
  VideoProjection,
} from "@/shared";
import {
  cancelTask,
  createReshootTask,
  createTask,
  deleteTask,
  exportArtifact,
  listTasks,
  onTaskDone,
  onTaskLog,
  onTaskUpdate,
  openProject as apiOpenProject,
  readLog,
  regenerateTask,
  restoreTask,
  retryFrom,
  setTaskOptions,
  sliceTask,
  startTask,
} from "@/ipc";

const MAX_LOG_LINES = 600;

export const useTaskStore = defineStore("tasks", () => {
  /** 磁盘上的全部任务，含已藏起来的（hidden） */
  const tasks = ref<Task[]>([]);
  const currentId = ref<string | null>(null);
  /** 当前任务的日志尾部，只留最后 600 行，多了滚动会卡 */
  const logs = ref<string[]>([]);
  const booted = ref(false);
  /** 任务列表里"显示已隐藏"的开关 */
  const showHidden = ref(false);
  /** 连文件一起删掉的 id；迟到的 task://update 别再把它加回列表 */
  const purged = new Set<string>();

  /** 列表上真正给人看的：默认滤掉藏起来的 */
  const visibleTasks = computed(() =>
    showHidden.value ? tasks.value : tasks.value.filter((t) => !t.hidden),
  );

  const hiddenCount = computed(() => tasks.value.filter((t) => t.hidden).length);

  const current = computed(
    () => tasks.value.find((t) => t.id === currentId.value) ?? null,
  );

  /** 顶栏那条细线吃这个：只有 running 的任务才有百分比 */
  const runningProgress = computed<number | null>(() => {
    const t = current.value;
    if (!t || t.status !== "running") return null;
    const total = t.stages.length || 1;
    let sum = 0;
    for (const s of t.stages) {
      if (s.status === "done") sum += 1;
      else if (s.status === "running") sum += s.progress ?? 0.3;
    }
    return Math.min(1, sum / total);
  });

  const runningTask = computed(
    () => tasks.value.find((t) => t.status === "running") ?? null,
  );

  function upsert(task: Task) {
    if (purged.has(task.id)) return;
    const idx = tasks.value.findIndex((t) => t.id === task.id);
    if (idx >= 0) tasks.value[idx] = task;
    else tasks.value.unshift(task);
  }

  function pushLog(line: string) {
    logs.value.push(line);
    if (logs.value.length > MAX_LOG_LINES) {
      logs.value.splice(0, logs.value.length - MAX_LOG_LINES);
    }
  }

  /** 把一个任务各阶段的历史日志尾巴拼起来（切任务、重启后回看用） */
  async function loadLogs(id: string) {
    const t = tasks.value.find((x) => x.id === id);
    if (!t) return;
    const lines: string[] = [];
    for (const s of t.stages) {
      if (s.status === "pending") continue;
      const tail = await readLog(t.id, s.key, 120).catch(() => [] as string[]);
      for (const line of tail) lines.push(`[${s.key}] ${line}`);
    }
    if (currentId.value === id) logs.value = lines.slice(-MAX_LOG_LINES);
  }

  async function boot() {
    if (booted.value) return;
    booted.value = true;
    const list = await listTasks();
    tasks.value = list;
    if (!currentId.value) {
      currentId.value = visibleTasks.value[0]?.id ?? null;
      if (currentId.value) void loadLogs(currentId.value);
    }

    await onTaskUpdate((task) => upsert(task));
    await onTaskLog((ev) => {
      if (ev.taskId === currentId.value) pushLog(`[${ev.stage}] ${ev.line}`);
    });
    await onTaskDone(() => {
      /* 状态已经通过 task://update 推过来了，这里只留着清缓存用 */
    });
  }

  async function create(input: {
    name: string;
    sourceDir: string;
    quality: Quality;
    options?: TaskOptions;
    overrides?: TrainOverrides;
    projection?: VideoProjection;
  }) {
    const task = await createTask(input);
    tasks.value.unshift(task);
    currentId.value = task.id;
    logs.value = [];
    return task;
  }

  /** 在完成任务上追加新素材，新建独立补拍任务，原任务和产物不动 */
  async function reshoot(input: {
    sourceTaskId: string;
    supplementDir: string;
    condition: ReshootCondition;
    cameraSame?: boolean;
  }) {
    const task = await createReshootTask(input);
    tasks.value.unshift(task);
    currentId.value = task.id;
    logs.value = [];
    return task;
  }

  /** 打开磁盘上已有工程（完成的 / 半途的都能继续），返回选中的第一个任务 */
  async function openExisting(path: string) {
    const list = await apiOpenProject(path);
    for (const t of list) upsert(t);
    const first = list[0];
    if (first) {
      currentId.value = first.id;
      logs.value = [];
      void loadLogs(first.id);
    }
    return list;
  }

  /** 顶栏那两个开关：改完顺手把任务对象换掉，别等 4 秒轮询 */
  async function setOptions(id: string, options: TaskOptions) {
    const task = await setTaskOptions(id, options);
    upsert(task);
  }

  /** 单独导出某个产物到用户选的目录，返回落盘路径 */
  async function exportTo(id: string, kind: string, destDir: string) {
    return exportArtifact(id, kind, destDir);
  }

  /** 重新拉一遍任务列表：命令行批处理、另一个窗口建的任务都能及时冒出来 */
  async function refresh() {
    const list = await listTasks();
    tasks.value = list;
    // 只有还没选中任务时才自动选第一个；当前任务暂时没读到（比如正在写盘）
    // 不要切到别的任务，否则新训练完的任务会被晾在一边、中间窗口不加载。
    if (!currentId.value) {
      currentId.value = visibleTasks.value[0]?.id ?? null;
      if (currentId.value) void loadLogs(currentId.value);
    }
  }

  /**
   * 删除任务。`deleteFiles` 是弹窗里那个勾：
   * - false：只藏起来，工程目录（work / out / 产物）原样留着，点「恢复」就能回来；
   * - true：连工程目录一起删，不可恢复。素材目录两种情况都不动。
   * 正在跑的任务也能删：后端先把引擎停掉、等流水线线程退出再动文件。
   */
  async function remove(id: string, deleteFiles = false) {
    await deleteTask(id, deleteFiles);
    if (deleteFiles) {
      purged.add(id);
      tasks.value = tasks.value.filter((t) => t.id !== id);
    } else {
      const t = tasks.value.find((x) => x.id === id);
      if (t) t.hidden = true;
    }
    if (currentId.value === id) {
      logs.value = [];
      currentId.value = visibleTasks.value.find((t) => t.id !== id)?.id ?? null;
      if (currentId.value) void loadLogs(currentId.value);
    }
  }

  /** 把藏起来的任务放回列表（文件一直都在） */
  async function restore(id: string) {
    const task = await restoreTask(id);
    upsert(task);
  }

  function toggleHidden() {
    showHidden.value = !showHidden.value;
  }

  async function select(id: string | null) {
    if (id === currentId.value && logs.value.length > 0) return;
    currentId.value = id;
    logs.value = [];
    if (id) await loadLogs(id);
  }

  async function start(id: string) {
    const wasDone = tasks.value.find((t) => t.id === id)?.status === "done";
    await startTask(id);
    // 完成后点「重新生成」会清空旧日志重新跑，界面上的旧日志也一起清掉
    if (wasDone && currentId.value === id) logs.value = [];
  }

  async function regenerate(
    id: string,
    input: { quality: Quality; options: TaskOptions; overrides?: TrainOverrides },
  ) {
    await regenerateTask(id, input);
    if (currentId.value === id) logs.value = [];
  }

  /** 导出前按需切片，完成后把最新任务（含 tiles / mergedTiles 产物路径）写回列表 */
  async function slice(id: string) {
    const updated = await sliceTask(id);
    upsert(updated);
  }

  async function cancel(id: string) {
    await cancelTask(id);
  }

  async function retry(id: string, stage: string) {
    await retryFrom(id, stage);
  }

  return {
    tasks,
    visibleTasks,
    hiddenCount,
    showHidden,
    currentId,
    current,
    runningProgress,
    runningTask,
    logs,
    boot,
    refresh,
    create,
    reshoot,
    openExisting,
    remove,
    restore,
    toggleHidden,
    select,
    start,
    regenerate,
    slice,
    cancel,
    retry,
    setOptions,
    exportTo,
    pushLog,
  };
});
