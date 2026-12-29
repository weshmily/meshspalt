<script setup lang="ts">
/**
 * 中间视口：源码级集成 SuperSplat 编辑器（src/supersplat，不再用 iframe 加载 public/supersplat 构建产物）。
 *
 * 分工：
 *   - 高斯：把原始 PLY 直接交给同进程的 SuperSplat `loadSplat`，走它官方 import 链路，后续选择 / 删除 / 撤销 / 导出全部是 SuperSplat 自己的逻辑；
 *   - 网格：后端 MSPT（含三角面索引）交给 `loadMesh`，由 MeshModel 用 PlayCanvas Mesh 加载，和场景管理器里的高斯一起列出、可独立显隐；
 *   - 默认打开任务时同时加载高斯和网格（任务勾选了出网格且产物存在时）；切换任务时清空当前场景后重新加载，避免串台。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useTaskStore } from "@/stores/tasks";
import { errText, inTauri, onPreviewProgress, previewPoints } from "@/ipc";
import type { SuperSplatHandle } from "@/supersplat-loader.mjs";

type SrcKind = "splat" | "mesh";
type LoaderModule = typeof import("@/supersplat-loader.mjs");

const store = useTaskStore();
const hostRef = ref<HTMLDivElement | null>(null);

const task = computed(() => store.current);
const hasSplat = computed(() => !!task.value?.outputs.splat);
/** 没勾「出网格」时，即使工程目录里还留着上一次的 mesh.ply，也不加载网格 */
const hasMesh = computed(() => !!task.value?.options.mesh && !!task.value?.outputs.mesh);
const hasAnyOutput = computed(() => hasSplat.value || hasMesh.value);

const loading = ref(false);
const loadingWhich = ref<SrcKind | null>(null);
const loadLabel = ref("");
const loadProgress = ref(0);
const loadPct = computed(() => Math.max(0, Math.min(100, Math.round(loadProgress.value * 100))));
const errorText = ref("");

/** 当前编辑器实例（整个应用生命周期复用同一个 WebGPU device / EditorUI） */
let bridge: SuperSplatHandle | null = null;
let bootPromise: Promise<SuperSplatHandle | null> | null = null;

/** 当前任务会话代次：切任务 / 重试 / 卸载时 +1，旧的加载任务全部作废 */
let session = 0;
let disposed = false;
let lastFingerprint = "";
let reqSeq = 0;
let activeRequest = "";
let stopProgress: (() => void) | null = null;
/** 所有任务切换/重置串行执行，避免旧的 import 和新任务重入打架 */
let chain: Promise<void> = Promise.resolve();

const errorMessage = (e: unknown): string => {
  const text = errText(e);
  return text || (e instanceof Error ? e.message : String(e ?? "未知错误"));
};

function fingerprintOf() {
  const t = task.value;
  return t ? `${t.id}|${t.outputs.splat ?? ""}|${t.options.mesh ? t.outputs.mesh ?? "" : ""}` : "";
}

/** 当前视口已经完整加载好的任务 id，宿主导出时用来核对编辑场景属于哪个任务 */
function setLoadedTaskId(id: string) {
  (window as unknown as Record<string, unknown>).__meshsplatLoadedTaskId = id;
}

function resetLoading() {
  activeRequest = "";
  loading.value = false;
  loadingWhich.value = null;
  loadProgress.value = 0;
  loadLabel.value = "";
}

function withTimeout<T>(p: Promise<T>, ms: number, message: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error(message)), ms);
    p.then(
      (v) => {
        window.clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        window.clearTimeout(timer);
        reject(e);
      },
    );
  });
}

/**
 * 懒加载并挂载源码集成的 SuperSplat。真正耗时的 WebGPU device 创建 / UI 构建只做一次。
 * 通过 .mjs 薄壳引入：SuperSplat 上游源码在独立 tsconfig 下检查，不拖进宿主 vue-tsc 的严格模式。
 */
async function getBridge(mySession: number): Promise<SuperSplatHandle | null> {
  if (bridge) return bridge;
  if (disposed || mySession !== session || !hostRef.value) return null;

  if (!bootPromise) {
    const host = hostRef.value;
    bootPromise = (async () => {
      try {
        const { loadSuperSplat } = (await import("@/supersplat-loader.mjs")) as LoaderModule;
        const mod = await loadSuperSplat();
        const handle = await mod.mountSuperSplat(host);
        bridge = handle;
        return handle;
      } catch (e) {
        console.error("[viewport] SuperSplat 启动失败", e);
        if (mySession === session) errorText.value = `SuperSplat 编辑器启动失败：${errorMessage(e)}`;
        // 允许「重试」重新挂载（清掉半初始化状态）
        if (mySession === session) bootPromise = null;
        throw e;
      }
    })();
  }

  try {
    return await bootPromise;
  } catch {
    return null;
  }
}

/** 读取某个产物并直接交给同进程的 SuperSplat 导入 / 网格绘制 */
async function loadSource(which: SrcKind, mySession: number, handle: SuperSplatHandle): Promise<boolean> {
  const t = task.value;
  if (!t || mySession !== session) return false;
  const path = which === "splat" ? t.outputs.splat : t.options.mesh ? t.outputs.mesh : "";
  if (!path) return true;
  if (!inTauri()) {
    if (mySession === session) {
      errorText.value = "浏览器预览里读不到工程文件，请用 pnpm app / pnpm tauri:dev 起桌面端";
    }
    return false;
  }

  const live = () => !disposed && mySession === session && task.value?.id === t.id;
  const requestId = `${mySession}-${which}-${++reqSeq}`;
  activeRequest = requestId;
  loading.value = true;
  loadingWhich.value = which;
  loadProgress.value = 0.02;
  loadLabel.value = which === "splat" ? "正在读取高斯文件…" : "正在读取网格模型…";
  errorText.value = "";

  try {
    const buf = await previewPoints(t.id, which, requestId);
    if (!live() || activeRequest !== requestId) return false;

    loadProgress.value = 0.92;
    loadLabel.value = which === "splat" ? "SuperSplat 正在导入高斯…" : "SuperSplat 正在导入网格模型…";

    const name =
      path.split(/[\\/]/).pop() || (which === "splat" ? "splat.ply" : "mesh.ply");
    const job: Promise<void> =
      which === "splat" ? handle.loadSplat(name, buf) : handle.loadMesh(name, buf);
    await withTimeout(job, 300000, which === "splat" ? "SuperSplat 导入高斯超时" : "网格模型加载超时");
    if (!live() || activeRequest !== requestId) return false;

    loadProgress.value = 1;
    return true;
  } catch (e) {
    if (live() && activeRequest === requestId) {
      errorText.value = `${which === "mesh" ? "网格模型" : "高斯"}加载失败：${errorMessage(e)}`;
    }
    return false;
  }
}

/** 串行执行一次完整任务加载：重置旧场景 → 高斯 → 网格（如有） */
async function loadTask(mySession: number, fp: string) {
  if (disposed || mySession !== session) return;
  void fp;
  const t = task.value;
  if (!t) return;

  const targets: SrcKind[] = [];
  if (t.outputs.splat) targets.push("splat");
  if (t.options.mesh && t.outputs.mesh) targets.push("mesh");

  setLoadedTaskId("");
  try {
    if (targets.length === 0) {
      // 切到还没有产物的任务：把上一个任务留在视口里的高斯/网格清掉
      if (bridge) {
        try {
          await bridge.reset();
        } catch (e) {
          console.warn("[viewport] 清空场景失败", e);
        }
      }
      return;
    }

    const handle = await getBridge(mySession);
    if (!handle || disposed || mySession !== session) return;

    if (mySession === session) {
      loadLabel.value = "正在重置场景…";
      loadProgress.value = Math.max(loadProgress.value, 0.04);
    }
    try {
      await handle.reset();
    } catch (e) {
      console.warn("[viewport] 清空场景失败", e);
    }
    if (disposed || mySession !== session) return;

    let loadOk = true;
    for (const which of targets) {
      if (disposed || mySession !== session) return;
      const ok = await loadSource(which, mySession, handle);
      if (!ok) {
        loadOk = false;
        break;
      }
    }
    if (loadOk && !disposed && mySession === session) setLoadedTaskId(t.id);
  } finally {
    if (!disposed && mySession === session) resetLoading();
  }
}

/** 任务指纹变化（切任务 / 产物生成 / 出网格开关变化）时触发重新加载 */
function refreshSources(force = false) {
  const fp = fingerprintOf();
  if (!force && fp === lastFingerprint) return;
  lastFingerprint = fp;

  session += 1;
  const mySession = session;
  resetLoading();
  errorText.value = "";

  const t = task.value;
  const want = !!(t && (t.outputs.splat || (t.options.mesh && t.outputs.mesh)));
  if (want) {
    loading.value = true;
    loadingWhich.value = null;
    loadProgress.value = 0.02;
    loadLabel.value = "正在切换任务…";
  }

  chain = chain
    .then(() => loadTask(mySession, fp))
    .catch((e) => console.error("[viewport] 任务加载队列异常", e));
}

/** 出错后的重试：挂载失败则清空半初始化 DOM 重新挂载；否则清场后重新加载当前任务 */
function retry() {
  if (!bridge && hostRef.value) {
    hostRef.value.innerHTML = "";
    bootPromise = null;
  }
  refreshSources(true);
}

onMounted(() => {
  void onPreviewProgress((ev) => {
    if (!loading.value) return;
    if (ev.taskId !== task.value?.id || ev.which !== loadingWhich.value) return;
    if (ev.requestId !== activeRequest) return;
    // 后端读盘 / 解析阶段占 0%..90%，剩下交给 SuperSplat 导入 / 网格上传
    const p = Math.min(0.9, Math.max(0, ev.progress) * 0.9);
    loadProgress.value = Math.max(loadProgress.value, p);
    if (ev.label) loadLabel.value = ev.label;
  }).then((u) => {
    if (disposed) u?.();
    else stopProgress = u;
  });
  refreshSources();
});

watch(
  () => fingerprintOf(),
  () => {
    if (disposed) return;
    refreshSources();
  },
);

onBeforeUnmount(() => {
  disposed = true;
  session += 1;
  stopProgress?.();
  stopProgress = null;
  resetLoading();
});
</script>

<template>
  <section class="viewport vp-supersplat" :class="{ 'vp-loading-active': loading }">
    <!-- SuperSplat 编辑器源码直接挂载到这个宿主容器里 -->
    <div id="ss-host" ref="hostRef" class="vp-ss-host" />

    <!-- 加载进度：读盘 + 交给同进程 SuperSplat 导入 -->
    <div v-if="loading" class="vp-loading">
      <div class="vp-loading-row">
        <span>{{ loadLabel || "正在加载…" }}</span>
        <b>{{ loadPct }}%</b>
      </div>
      <div class="vp-load-track">
        <i :style="{ width: `${loadPct}%` }" />
      </div>
    </div>

    <!-- 错误 -->
    <div v-if="errorText" class="vp-ss-error">
      <div>{{ errorText }}</div>
      <button class="vp-ss-btn" @click="retry">重试</button>
    </div>

    <!-- 没有产物时的轻提示（不挡 SuperSplat 自己的界面） -->
    <div v-if="!hasAnyOutput" class="vp-ss-empty">
      {{
        task
          ? task.status === "running"
            ? "流水线在跑，出产物后这里自动加载到 SuperSplat"
            : "还没有产物：先运行流水线出高斯 / 网格"
          : "选择或新建一个任务，产物出来后会在这里用 SuperSplat 打开"
      }}
    </div>
  </section>
</template>

<style scoped>
.vp-supersplat {
  position: relative;
  min-height: 0;
  min-width: 0;
  background: #141414;
}

/* z-index: 0 + relative 建立独立层叠上下文，把 SuperSplat 内部的 10/1000 层级关在视口里 */
.vp-ss-host {
  position: absolute;
  inset: 0;
  z-index: 0;
  overflow: hidden;
  background: #141414;
}

/* 宿主加载期间只显示上面的 .vp-loading，隐藏 SuperSplat 自带的进度弹窗/转圈，避免出现两条加载条 */
.vp-loading-active :deep(#progress-container),
.vp-loading-active :deep(#spinner-container) {
  display: none !important;
}

.vp-ss-btn {
  height: 26px;
  padding: 0 10px;
  border-radius: 5px;
  border: 1px solid rgb(255 255 255 / 12%);
  background: rgb(255 255 255 / 4%);
  color: #cfc8c2;
  font-size: 11px;
  cursor: pointer;
  white-space: nowrap;
}

.vp-ss-btn:hover:not(:disabled) {
  border-color: rgb(255 102 0 / 55%);
  color: #fff;
}

.vp-ss-error {
  position: absolute;
  left: 50%;
  top: 50%;
  transform: translate(-50%, -50%);
  z-index: 8;
  max-width: min(520px, 72%);
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
  border-radius: 8px;
  border: 1px solid rgb(255 102 0 / 45%);
  background: rgb(24 24 24 / 95%);
  color: #ffb27d;
  font-size: 12px;
  line-height: 1.6;
}

.vp-ss-empty {
  position: absolute;
  left: 50%;
  bottom: 56px;
  transform: translateX(-50%);
  z-index: 4;
  max-width: 70%;
  padding: 6px 12px;
  border-radius: 6px;
  background: rgb(20 20 20 / 78%);
  color: #a39a94;
  font-size: 11.5px;
  text-align: center;
  pointer-events: none;
}
</style>