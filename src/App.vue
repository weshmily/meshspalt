<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from "vue";
import TaskList from "@/components/TaskList.vue";
import TaskDetail from "@/components/TaskDetail.vue";
import Viewport from "@/components/Viewport.vue";
import AboutDialog from "@/components/AboutDialog.vue";
import {
  appendEditedSplatChunk,
  beginEditedSplatExport,
  cancelEditedSplatExport,
  errText,
  exportFileArtifact,
  inTauri,
  pickDirectory,
  probeEngines,
} from "@/ipc";
import { useTaskStore } from "@/stores/tasks";
import { QUALITY_LABELS, type EngineStatus } from "@/shared";

const store = useTaskStore();
const engines = ref<EngineStatus[]>([]);

const qualityLabel = computed(() =>
  store.current ? QUALITY_LABELS[store.current.quality] : "",
);

const current = computed(() => store.current);

const toast = ref("");
let toastTimer = 0;
function say(msg: string) {
  toast.value = msg;
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (toast.value = ""), 2600);
}

async function pickDir() {
  if (!inTauri()) {
    say("浏览器预览里没法选目录，用 pnpm app 起桌面端");
    return;
  }
  const picked = await pickDirectory("打开已有工程（选工程目录，里面要有 project.json）");
  if (!picked) return;
  try {
    const list = await store.openExisting(picked);
    say(list.length > 1 ? `已打开 ${list.length} 个工程` : `已打开工程：${list[0]?.name ?? ""}`);
  } catch (e) {
    say(errText(e));
  }
}

const showAbout = ref(false);
const aboutBtn = ref<HTMLButtonElement | null>(null);

function closeAbout() {
  showAbout.value = false;
  void nextTick(() => aboutBtn.value?.focus());
}

// ---------------- 导出 ----------------
const showExport = ref(false);
const exporting = ref("");
const exportProgress = ref<number | null>(null);
const exportText = ref("");
const slicing = ref(false);
const slicingTaskId = ref("");
const slicingLabel = ref("");
const sliceTaskObj = computed(() =>
  slicingTaskId.value
    ? store.tasks.find((t) => t.id === slicingTaskId.value) ?? current.value
    : null,
);
const sliceStage = computed(
  () => sliceTaskObj.value?.stages.find((s) => s.key === "tiles") ?? null,
);
const sliceProgress = computed(() => {
  if (!slicing.value) return null;
  const p = sliceStage.value?.progress;
  return typeof p === "number" ? Math.max(0, Math.min(1, p)) : null;
});
const sliceText = computed(
  () => sliceStage.value?.detail || slicingLabel.value || "正在切片…",
);

// 导出 / 切片共用同一个全局进度条
const overlayProgress = computed(() =>
  slicing.value ? sliceProgress.value : exportProgress.value,
);
const overlayText = computed(() => (slicing.value ? sliceText.value : exportText.value));
const overlayPct = computed(() =>
  overlayProgress.value === null ? "" : `${Math.round(overlayProgress.value * 100)}%`,
);

/** 从高斯 PLY 文件头（首块）估算最终文件总字节数，用来算导出进度百分比 */
function parsePlyExpectedTotal(chunk: Uint8Array): number | null {
  const text = new TextDecoder("latin1").decode(chunk.subarray(0, Math.min(chunk.length, 16384)));
  const endIdx = text.indexOf("end_header");
  if (endIdx < 0) return null;
  const newline = text.indexOf("\n", endIdx);
  const headerEnd = newline < 0 ? text.length : newline + 1;
  let vertices = 0;
  let stride = 0;
  for (const rawLine of text.slice(0, endIdx).split(/\r?\n/)) {
    const line = rawLine.trim();
    const vm = line.match(/^element\s+vertex\s+(\d+)/);
    if (vm) vertices = Number(vm[1]);
    const pm = line.match(/^property\s+(\w+)/);
    if (pm) {
      stride +=
        pm[1] === "double" ? 8 : pm[1] === "char" || pm[1] === "uchar" ? 1 : pm[1] === "short" || pm[1] === "ushort" ? 2 : 4;
    }
  }
  if (!vertices || !stride) return null;
  return headerEnd + vertices * stride;
}

const exports = computed(() => {
  const t = current.value;
  const o = t?.outputs;
  const meshOn = !!t?.options.mesh;
  const meshBlocked = "当前任务没勾选出网格，不能导出";
  return [
    {
      kind: "splat",
      label: "高斯 ply",
      hint: "导出当前视口里编辑后的高斯（含删除、变换等改动）",
      ready: !!o?.splat,
      note: "还没生成这个产物",
    },
    {
      kind: "mesh_ply",
      label: "网格 ply",
      hint: "Open3D 融合的三角网格，带顶点色",
      ready: meshOn && !!o?.mesh,
      note: meshOn ? "还没生成这个产物" : meshBlocked,
    },
    {
      kind: "mesh_glb",
      label: "网格 glb",
      hint: "Y-up、已补法线，可直接进 Blender / Cesium",
      ready: meshOn && !!o?.mesh,
      note: meshOn ? "还没生成这个产物" : meshBlocked,
    },
    {
      kind: "tiles",
      label: "切片 · 只高斯",
      hint: "选择目录后自动切片，导出纯高斯 tileset",
      ready: !!o?.splat,
      note: o?.splat ? "还没生成这个产物" : "还没有高斯产物，先完成训练",
    },
    {
      kind: "tiles_merged",
      label: "切片 · 高斯+网格合一",
      hint: "选择目录后自动切片并合并，导出一个 tileset.json",
      ready: meshOn && !!o?.mesh,
      note: !meshOn ? meshBlocked : o?.mesh ? "还没生成这个产物" : "还没有网格产物",
    },
  ];
});

function defaultExportName(taskName: string, kind: string): { name: string; ext: string } {
  const base = (taskName || "meshsplat").replace(/[<>:"/\\|?*]/g, "_").trim() || "meshsplat";
  if (kind === "mesh_glb") return { name: `${base}-mesh.glb`, ext: ".glb" };
  if (kind === "mesh_ply") return { name: `${base}-mesh.ply`, ext: ".ply" };
  return { name: `${base}-splat.ply`, ext: ".ply" };
}

async function runExport(kind: string, label: string) {
  const t = current.value;
  if (!t) return;
  showExport.value = false;
  if (!inTauri()) {
    say("浏览器预览里没法导出，用 pnpm app 起桌面端");
    return;
  }
  const dialog = await import("@tauri-apps/plugin-dialog");
  const isTiles = kind === "tiles" || kind === "tiles_merged";
  let picked: string | null = null;
  let ext = "";
  if (isTiles) {
    picked = await dialog.open({
      directory: true,
      multiple: false,
      title: `导出「${label}」到哪个目录`,
    });
  } else {
    const def = defaultExportName(t.name, kind);
    ext = def.ext;
    picked = await dialog.save({
      title: `导出「${label}」`,
      defaultPath: def.name,
      filters: [
        {
          name: ext === ".glb" ? "GLB 模型" : "PLY 文件",
          extensions: [ext.slice(1)],
        },
      ],
    });
    if (typeof picked === "string" && picked && !picked.toLowerCase().endsWith(ext)) {
      picked += ext;
    }
  }
  if (typeof picked !== "string" || !picked) return;
  exporting.value = label;
  exportProgress.value = null;
  exportText.value = `正在导出「${label}」…`;
  try {
    let out: string;
    if (isTiles) {
      slicingLabel.value = kind === "tiles" ? "正在切片（高斯 3D Tiles）…" : "正在切片（高斯 + 网格）…";
      slicingTaskId.value = t.id;
      slicing.value = true;
      try {
        await store.slice(t.id);
      } finally {
        slicing.value = false;
        slicingTaskId.value = "";
      }
      out = await store.exportTo(t.id, kind, picked);
    } else if (kind === "splat") {
      // 高斯 ply 导出当前 SuperSplat 场景里编辑后的结果（删除/变换等改动都会带上）
      // 视口还没挂载时退回后端原始产物拷贝
      const handle = (
        window as unknown as {
          __meshsplatBridge?: {
            splats?: unknown[];
            exportSplatPly?: (
              onChunk: (chunk: Uint8Array) => Promise<void>
            ) => Promise<number>;
          };
        }
      ).__meshsplatBridge;
      if (
        handle?.exportSplatPly &&
        (handle.splats?.length ?? 0) > 0 &&
        (window as unknown as Record<string, unknown>).__meshsplatLoadedTaskId === t.id
      ) {
        // 流式导出：逐块写到磁盘，避免大模型一次性在内存里拼出整份 PLY 导致卡死
        await beginEditedSplatExport(t.id, picked);
        try {
          let written = 0;
          let expectedTotal: number | null = null;
          await handle.exportSplatPly(async (chunk) => {
            if (expectedTotal === null) expectedTotal = parsePlyExpectedTotal(chunk);
            written = await appendEditedSplatChunk(picked, chunk);
            exportText.value = `正在导出「${label}」 · ${(written / 1048576).toFixed(1)} MB`;
            if (expectedTotal && expectedTotal > 0) {
              exportProgress.value = Math.min(1, written / expectedTotal);
            }
          });
        } catch (e) {
          await cancelEditedSplatExport(picked).catch(() => {});
          throw e;
        }
        out = picked;
      } else {
        out = await exportFileArtifact(t.id, kind, picked);
      }
    } else {
      out = await exportFileArtifact(t.id, kind, picked);
    }
    say(`已导出：${out}`);
  } catch (e) {
    say(errText(e));
  } finally {
    exporting.value = "";
    exportProgress.value = null;
    exportText.value = "";
  }
}

function closeExport(e: MouseEvent) {
  const el = e.target as HTMLElement | null;
  if (!el?.closest(".menu-wrap")) showExport.value = false;
}

const enginesText = computed(() =>
  engines.value.length === 0
    ? "引擎未检测"
    : engines.value
        .map((e) => `${e.label}${e.version ? " " + e.version : " 未检测"}`)
        .join(" · "),
);

onMounted(async () => {
  engines.value = await probeEngines();
  await store.boot();
  // 命令行批处理、另一个窗口建的任务，靠这个轮询捞进来
  window.setInterval(() => {
    void store.refresh().catch(() => undefined);
  }, 4000);
  document.addEventListener("click", closeExport);
});

onBeforeUnmount(() => {
  document.removeEventListener("click", closeExport);
  window.clearTimeout(toastTimer);
});
</script>

<template>
  <div class="app">
    <header class="topbar">
      <div class="brand">
        <span class="brand-mark">MS</span>
      </div>

      <div class="toolbar">
        <div class="tb-group">
          <button
            class="tbtn"
            title="打开磁盘上已有工程（已完成或跑到一半的都能继续）"
            @click="pickDir"
          >
            <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3">
              <path d="M2 4.2h4l1.2 1.6H14v6.4H2z" />
              <path d="M2 6h12" />
            </svg>
            打开工程
          </button>
        </div>
        <template v-if="current">
          <span class="sep" />
          <div class="tb-group">
            <div class="menu-wrap">
              <button class="tbtn" :disabled="!!exporting" @click.stop="showExport = !showExport">
                <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3">
                  <path d="M8 2v7.4M5.2 6.8 8 9.6l2.8-2.8M2.6 11.4v1.6h10.8v-1.6" />
                </svg>
                {{ exporting ? `导出 ${exporting}…` : "导出" }}
                <svg class="caret" viewBox="0 0 10 10" fill="currentColor">
                  <path d="M1 3.2h8L5 7.6z" />
                </svg>
              </button>
              <div v-if="showExport" class="menu">
                <button
                  v-for="x in exports"
                  :key="x.kind"
                  class="menu-item"
                  :disabled="!x.ready"
                  @click="runExport(x.kind, x.label)"
                >
                  <b>{{ x.label }}</b>
                  <span>{{ x.ready ? x.hint : x.note }}</span>
                </button>
              </div>
            </div>
          </div>
        </template>
      </div>

      <!-- SuperSplat 菜单（文件/编辑/选择/渲染）合并挂载到这里 -->
      <div id="ss-menu-slot" class="ss-menu-host"></div>

      <!-- 独立框放在「渲染」后面 -->
      <button
        ref="aboutBtn"
        class="about-btn"
        type="button"
        title="关于 MeshSplat 与使用的开源项目"
        @click="showAbout = true"
      >
        关于
      </button>

      <div v-if="current" class="task-tag" :title="current.projectDir">
        <span class="dot" />{{ current.name }} · {{ qualityLabel }}
      </div>

      <div class="topbar-spacer" />

      <div class="engines" :title="enginesText">
        <span v-for="e in engines" :key="e.id" class="eng" :class="e.found ? 'ok' : 'warn'">
          <span class="dot" />{{ e.label }}<em>{{ e.version ?? "未检测" }}</em>
        </span>
        <span v-if="engines.length === 0" class="eng warn"><span class="dot" />引擎未检测</span>
      </div>

      <div
        class="progress-track"
        :class="{ indet: store.runningProgress === null && current?.status === 'running' }"
        :style="{ visibility: current?.status === 'running' ? 'visible' : 'hidden' }"
      >
        <div
          class="fill"
          :style="{
            width: store.runningProgress === null ? '30%' : `${store.runningProgress * 100}%`,
          }"
        />
      </div>
    </header>

    <main class="workspace">
      <TaskDetail :engines="engines" @reprobe="engines = $event" />
      <Viewport />
      <TaskList />
    </main>

    <!-- 导出 / 切片时的全局进度条 -->
    <div v-if="slicing || exporting" class="vp-loading slice-loading">
      <div class="vp-loading-row">
        <span>{{ overlayText }}</span>
        <b>{{ overlayPct || "…" }}</b>
      </div>
      <div class="vp-load-track" :class="{ indet: overlayProgress === null }">
        <i
          :style="overlayProgress === null ? undefined : { width: `${overlayProgress * 100}%` }"
        />
      </div>
    </div>

    <div v-if="toast" class="toast">{{ toast }}</div>

    <AboutDialog v-if="showAbout" @close="closeAbout" />
  </div>
</template>
