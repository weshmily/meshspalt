<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import { useTaskStore } from "@/stores/tasks";
import { errText, inTauri, openPath, readReport, scanSource } from "@/ipc";
import {
  OPTIONAL_STAGES,
  QUALITY_DEFAULTS,
  QUALITY_HINTS,
  QUALITY_LABELS,
  RESHOOT_CONDITIONS,
  TRAINER_LABELS,
  autoTrainer,
  humanSize,
  trainerIterations,
  trainerMakesMesh,
  type EngineStatus,
  type Quality,
  type ReshootCondition,
  type ScanInfo,
  type StageState,
  type Trainer,
} from "@/shared";

const props = defineProps<{ engines: EngineStatus[] }>();
const emit = defineEmits<{ reprobe: [EngineStatus[]] }>();

const store = useTaskStore();
const task = computed(() => store.current);

const busy = ref(false);
const errorText = ref("");
const logBox = ref<HTMLDivElement | null>(null);

const missing = computed(() => props.engines.filter((e) => !e.found));

/** 出网格 / 切片在顶栏当开关，左侧只列核心阶段 */
const coreStages = computed(
  () => task.value?.stages.filter((s) => !OPTIONAL_STAGES.includes(s.key)) ?? [],
);

const hasDone = computed(
  () => task.value?.stages.some((s) => s.status === "done") ?? false,
);

const primaryLabel = computed(() => {
  const t = task.value;
  if (!t) return "";
  if (t.status === "done") return "重新生成";
  return hasDone.value ? "继续生成" : "开始生成";
});

/** 新建任务时手改的训练参数，空着就不显示这一行 */
const overrideText = computed(() => {
  const o = task.value?.overrides;
  if (!o) return "";
  const parts: string[] = [];
  if (o.iterations) parts.push(`${o.iterations} 迭代`);
  if (o.longSide) parts.push(`长边 ${o.longSide}`);
  return parts.join(" · ");
});

/** 训练器：跑过的按实际记录显示，还没跑就按「要不要网格」预告一下 */
const trainerText = computed(() => {
  const t = task.value;
  if (!t) return "";
  const used = t.metrics.trainer;
  if (used) return TRAINER_LABELS[used as keyof typeof TRAINER_LABELS] ?? used;
  const picked = t.overrides?.trainer;
  if (picked) return `${TRAINER_LABELS[picked]}（手选）`;
  return t.options.mesh ? "2DGS（要网格）" : "OOOBrush（不出网格）";
});

const canStart = computed(() => {
  const t = task.value;
  if (!t) return false;
  return t.status !== "running";
});

function pctText(s: StageState): string {
  if (s.status === "done") return "完成";
  if (s.progress === null) return s.status === "running" ? "" : "";
  return `${Math.round(s.progress * 100)}%`;
}

function statusText(s: StageState): string {
  if (s.status === "failed") return "失败";
  if (s.status === "done") return "完成";
  if (s.status === "running") return "进行中";
  if (s.status === "skipped") return "跳过";
  return "等待";
}

async function act(fn: () => Promise<void>) {
  if (busy.value) return;
  busy.value = true;
  errorText.value = "";
  try {
    await fn();
  } catch (e) {
    errorText.value = errText(e);
  } finally {
    busy.value = false;
  }
}

const start = () => task.value && act(() => store.start(task.value!.id));
const cancel = () => task.value && act(() => store.cancel(task.value!.id));

/** 重新生成：先弹窗选质量档位 / 训练器 / 是否出网格，确认后再清空旧产物重跑 */
const regenOpen = ref(false);
const regenQuality = ref<Quality>("balanced");
const regenTrainer = ref<Trainer>("brush");
const regenMesh = ref(false);
const regenIters = ref<number | null>(null);
const regenSide = ref<number | null>(null);
const showRegenAdvanced = ref(false);
const regenBusy = ref(false);
const regenError = ref("");
const regenMeshLocked = computed(() => !trainerMakesMesh(regenTrainer.value));

function syncRegenDefaults() {
  regenIters.value = trainerIterations(regenQuality.value, regenTrainer.value);
  regenSide.value = QUALITY_DEFAULTS[regenQuality.value].longSide || null;
}

function selectRegenQuality(q: Quality) {
  regenQuality.value = q;
  syncRegenDefaults();
}

function selectRegenTrainer() {
  if (!trainerMakesMesh(regenTrainer.value)) regenMesh.value = false;
  syncRegenDefaults();
}

function openRegenerate() {
  const t = task.value;
  if (!t) return;
  const used = t.metrics.trainer;
  const picked: Trainer =
    t.overrides?.trainer ??
    (used === "2dgs" ? "2dgs" : used ? "brush" : autoTrainer(t.options));
  regenQuality.value = t.quality;
  regenTrainer.value = picked;
  regenMesh.value = !!t.options.mesh && trainerMakesMesh(picked);
  regenIters.value = t.overrides?.iterations ?? trainerIterations(t.quality, picked);
  regenSide.value =
    t.overrides?.longSide ?? (QUALITY_DEFAULTS[t.quality].longSide || null);
  showRegenAdvanced.value = false;
  regenError.value = "";
  regenOpen.value = true;
}

async function submitRegenerate() {
  const t = task.value;
  if (!t || regenBusy.value) return;
  regenBusy.value = true;
  regenError.value = "";
  try {
    const quality = regenQuality.value;
    const trainer = regenTrainer.value;
    const defaults = QUALITY_DEFAULTS[quality];
    const defaultIters = trainerIterations(quality, trainer);
    await store.regenerate(t.id, {
      quality,
      options: {
        mesh: regenMeshLocked.value ? false : regenMesh.value,
        tiles: false,
      },
      overrides: {
        iterations:
          regenIters.value === defaultIters ? undefined : (regenIters.value ?? undefined),
        longSide:
          (regenSide.value ?? 0) === defaults.longSide
            ? undefined
            : (regenSide.value ?? undefined),
        trainer,
      },
    });
    regenOpen.value = false;
  } catch (e) {
    regenError.value = errText(e);
  } finally {
    regenBusy.value = false;
  }
}
const retryStage = (key: string) =>
  task.value && act(() => store.retry(task.value!.id, key));
const openProject = () =>
  task.value && act(() => openPath(task.value!.projectDir));
const openSource = () => task.value && act(() => openPath(task.value!.sourceDir));

/** 任务报告：应用内看 markdown 原文，不依赖系统拿什么打开 .md */
const reportOpen = ref(false);
const reportLoading = ref(false);
const reportText = ref("");
const reportError = ref("");

async function openReport() {
  const t = task.value;
  if (!t || !t.outputs.report) return;
  reportOpen.value = true;
  reportLoading.value = true;
  reportText.value = "";
  reportError.value = "";
  try {
    reportText.value = await readReport(t.id);
  } catch (e) {
    reportError.value = errText(e);
  } finally {
    reportLoading.value = false;
  }
}

async function openReportDir() {
  const p = task.value?.outputs.report;
  if (!p) return;
  try {
    await openPath(p);
  } catch (e) {
    reportError.value = errText(e);
  }
}

/** 补拍：在已完成任务上追加新素材，新建独立派生任务，原任务不动 */
const reshootOpen = ref(false);
const reshootDir = ref("");
const reshootCondition = ref<ReshootCondition>("good");
const reshootCameraSame = ref(false);
const reshootScan = ref<ScanInfo | null>(null);
const reshootScanning = ref(false);
const reshootError = ref("");
const reshootBusy = ref(false);

const canOpenReshoot = computed(
  () => !!task.value && task.value.status === "done" && !!task.value.outputs?.splat,
);

const sourceTrainer = computed(() => {
  const t = task.value;
  if (!t) return "2dgs";
  return t.metrics.trainer ?? t.overrides?.trainer ?? (t.options.mesh ? "2dgs" : "brush");
});
const sourceIsBrush = computed(() => sourceTrainer.value === "brush");

function openReshoot() {
  reshootDir.value = "";
  reshootCondition.value = "good";
  reshootCameraSame.value = false;
  reshootScan.value = null;
  reshootError.value = "";
  reshootOpen.value = true;
}

async function pickReshootDir() {
  if (!inTauri()) {
    reshootError.value = "浏览器预览里没有目录选择，用桌面端打开";
    return;
  }
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    directory: true,
    multiple: false,
    title: "选补拍素材目录（新增照片 / 视频）",
  });
  if (typeof picked !== "string") return;
  reshootDir.value = picked;
  reshootScanning.value = true;
  reshootError.value = "";
  reshootScan.value = null;
  try {
    reshootScan.value = await scanSource(picked);
  } catch (e) {
    reshootError.value = errText(e);
  } finally {
    reshootScanning.value = false;
  }
}

async function submitReshoot() {
  const t = task.value;
  if (!t || reshootBusy.value) return;
  if (!reshootDir.value) {
    reshootError.value = "先选择补拍素材目录";
    return;
  }
  reshootBusy.value = true;
  reshootError.value = "";
  try {
    const derived = await store.reshoot({
      sourceTaskId: t.id,
      supplementDir: reshootDir.value,
      condition: reshootCondition.value,
      cameraSame: reshootCondition.value === "geometry" ? false : reshootCameraSame.value,
    });
    reshootOpen.value = false;
    await store.start(derived.id);
  } catch (e) {
    reshootError.value = errText(e);
  } finally {
    reshootBusy.value = false;
  }
}

/** 删除挪到右侧任务列表的条目上了，这里只留开始 / 取消 / 工程目录 */

async function reprobe() {
  const { probeEngines } = await import("@/ipc");
  emit("reprobe", await probeEngines(true));
}

watch(
  () => store.logs.length,
  async () => {
    await nextTick();
    if (logBox.value) logBox.value.scrollTop = logBox.value.scrollHeight;
  },
);
</script>

<template>
  <aside class="panel left">
    <div class="panel-head">
      <span>详情</span>
      <span v-if="task" class="badge">{{ QUALITY_LABELS[task.quality] }}</span>
    </div>

    <div v-if="missing.length > 0" class="engine-alert">
      <span>{{ missing.map((m) => m.label).join(" / ") }} 未就绪</span>
      <button class="link" @click="reprobe">重新体检</button>
    </div>

    <div v-if="!task" class="detail-empty">
      <div>未选中任务</div>
      <div>右侧列表里点一个，或新建一个</div>
    </div>

    <template v-else>
      <div class="detail-title">
        <h2 :title="task.name">{{ task.name }}</h2>
        <span class="badge">{{ task.mode === "fused" ? "影像+点云" : "纯照片" }}</span>
        <span v-if="task.reshoot" class="badge reshoot-badge" :title="task.reshoot.supplementDir">
          补拍 · {{ task.reshoot.fallbackFull || task.reshoot.reconstruction === "full" ? "全量" : "增量" }}
        </span>
      </div>

      <div v-if="task.reshoot" class="reshoot-source" :title="task.reshoot.sourceProjectDir">
        基于「{{ task.reshoot.sourceName }}」+ 补拍目录
        <b>{{ task.reshoot.supplementDir.split(/[\\/]/).filter(Boolean).pop() || task.reshoot.supplementDir }}</b>
      </div>

      <div class="detail-meta">
        <button class="link" title="打开素材目录" @click="openSource">
          {{ task.sourceDir.split(/[\\/]/).pop() || task.sourceDir }}
        </button>
        <span class="sep" />
        <span>
          图 {{ task.stats.images }} · 视频 {{ task.stats.videos }} · 点云
          {{ task.stats.clouds }}
        </span>
        <span v-if="task.stats.totalBytes">· {{ humanSize(task.stats.totalBytes) }}</span>
      </div>

      <div class="panel-body compact">
        <div class="stage-list">
          <div
            v-for="s in coreStages"
            :key="s.key"
            class="stage"
            :class="s.status"
          >
            <span class="label">{{ s.label }}</span>
            <span class="stage-right">
              <span v-if="s.status === 'running' && s.progress === null" class="pct indet">···</span>
              <span v-else class="pct">{{ pctText(s) || statusText(s) }}</span>
              <button
                class="mini"
                title="从这一步重跑"
                :disabled="busy || task.status === 'running'"
                @click="retryStage(s.key)"
              >
                ↻
              </button>
            </span>
            <span class="bar"><i :style="{ width: `${(s.progress ?? 0) * 100}%` }" /></span>
            <span v-if="s.detail" class="stage-detail" :title="s.detail">{{ s.detail }}</span>
          </div>
        </div>

        <div class="metrics">
          <div class="metric">
            <span class="k">帧数</span>
            <span class="v">{{ task.stats.frames || "—" }}</span>
          </div>
          <div class="metric">
            <span class="k">注册</span>
            <span class="v">{{ task.metrics.registered ?? "—" }}</span>
          </div>
          <div class="metric">
            <span class="k">迭代</span>
            <span class="v">
              {{ task.metrics.iteration ?? "—" }}
              <em v-if="task.metrics.totalIterations">/{{ task.metrics.totalIterations }}</em>
            </span>
          </div>
          <div class="metric">
            <span class="k">PSNR</span>
            <span class="v">
              {{ task.metrics.psnr ? task.metrics.psnr.toFixed(2) : "—" }}
            </span>
          </div>
          <div v-if="overrideText" class="metric">
            <span class="k">手改参数</span>
            <span class="v" :title="overrideText">{{ overrideText }}</span>
          </div>
          <div class="metric">
            <span class="k">训练器</span>
            <span class="v" :title="trainerText">{{ trainerText }}</span>
          </div>
          <div class="metric">
            <span class="k">出网格</span>
            <span class="v">{{ task.options.mesh ? "已选" : "未选" }}</span>
          </div>
          <div class="metric">
            <span class="k">报告</span>
            <button
              class="v link report-link"
              :disabled="!task.outputs.report"
              :title="task.outputs.report ?? '还没生成报告'"
              @click="openReport"
            >
              {{ task.outputs.report ? "查看报告" : "未生成" }}
            </button>
          </div>
        </div>

        <div class="log-head">
          <span>日志</span>
          <span class="log-count">{{ store.logs.length }} 行</span>
        </div>
        <div ref="logBox" class="log">
          <div v-if="store.logs.length === 0" class="log-empty">还没有输出</div>
          <div v-for="(l, i) in store.logs" :key="i" class="log-line">{{ l }}</div>
        </div>
      </div>

      <div v-if="task.error" class="error-box" :title="task.error">{{ task.error }}</div>
      <div v-if="errorText" class="error-box">{{ errorText }}</div>

      <div class="detail-actions">
        <button
          v-if="task.status === 'running'"
          class="btn primary"
          :disabled="busy"
          @click="cancel"
        >
          取消
        </button>
        <button
          v-else
          class="btn primary"
          :disabled="busy || !canStart"
          @click="task.status === 'done' ? openRegenerate() : start()"
        >
          {{ primaryLabel }}
        </button>
        <button class="btn" :disabled="busy || !canOpenReshoot" :title="canOpenReshoot ? '追加新素材继续训练（新建独立任务，不改原任务）' : '原任务完成后才能补拍'" @click="openReshoot">
          补拍
        </button>
        <button class="btn" :disabled="busy" @click="openProject">工程目录</button>
      </div>
    </template>

    <Teleport to="body">
      <div v-if="reshootOpen && task" class="modal-mask" @click.self="reshootOpen = false">
        <div class="modal reshoot-modal">
          <h3>补拍训练</h3>
          <div class="body">
            <div class="reshoot-from">
              原任务：<b>{{ task.name }}</b>
              <span>（{{ QUALITY_LABELS[task.quality] }} · {{ trainerText }}）</span>
            </div>
            <div class="hint-text">
              补拍会新建一个独立任务：把原任务已抽好的帧和 COLMAP 模型冻结进新工程，再追加这里选的新照片 / 视频。
              原任务和它的产物都不会被修改。
            </div>

            <div class="field">
              <label>补拍素材目录</label>
              <div class="dir-row">
                <div class="dir-path" :class="{ empty: !reshootDir }" :title="reshootDir">
                  {{ reshootDir || "还没选目录" }}
                </div>
                <button class="btn sm" :disabled="reshootBusy" @click="pickReshootDir">选择…</button>
              </div>
            </div>

            <div v-if="reshootScanning" class="scan-hint">正在扫描补拍素材…</div>
            <div v-else-if="reshootScan" class="scan-card">
              <div class="scan-line">
                图片 <b>{{ reshootScan.stats.images }}</b> · 视频
                <b>{{ reshootScan.stats.videos }}</b> · {{ humanSize(reshootScan.stats.totalBytes) }}
              </div>
              <div v-if="reshootScan.stats.images + reshootScan.stats.videos === 0" class="scan-line warn">
                这个目录里没有照片或视频
              </div>
            </div>

            <div class="field">
              <label>原模型情况</label>
              <div class="reshoot-conds">
                <label
                  v-for="c in RESHOOT_CONDITIONS"
                  :key="c.value"
                  class="reshoot-cond"
                  :class="{ active: reshootCondition === c.value }"
                >
                  <input v-model="reshootCondition" type="radio" :value="c.value" />
                  <span>
                    <b>{{ c.label }}</b>
                    <em>{{ c.desc }}</em>
                  </span>
                </label>
              </div>
            </div>

            <label
              v-if="reshootCondition !== 'geometry'"
              class="check"
            >
              <input v-model="reshootCameraSame" type="checkbox" />
              <span>补拍素材与原素材是同一台相机 / 同一拍摄设置（增量注册时复用原相机内参）</span>
            </label>
            <div v-if="reshootCondition === 'good' && !sourceIsBrush" class="hint-text">
              原任务不是 OOOBrush（2DGS 无法用高斯热启动），补拍会增量注册后从头训练高斯。
            </div>

            <div v-if="reshootError" class="error-box">{{ reshootError }}</div>
          </div>
          <div class="foot">
            <button class="btn" :disabled="reshootBusy" @click="reshootOpen = false">取消</button>
            <button class="btn primary" :disabled="reshootBusy || !reshootDir" @click="submitReshoot">
              {{ reshootBusy ? "创建中…" : "创建并开始补拍" }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <Teleport to="body">
      <div
        v-if="regenOpen && task"
        class="modal-mask"
        @click.self="!regenBusy && (regenOpen = false)"
      >
        <div class="modal regen-modal">
          <h3>重新生成 · {{ task.name }}</h3>
          <div class="body">
            <div class="hint-text">
              会清空当前任务旧的抽帧、位姿、训练缓存和 out 产物，然后从头重跑；原始素材目录不会动。
            </div>

            <div class="field">
              <label>
                质量档位
                <button
                  class="link-toggle"
                  type="button"
                  @click="showRegenAdvanced = !showRegenAdvanced"
                >
                  {{ showRegenAdvanced ? "收起训练参数" : "训练参数…" }}
                </button>
              </label>
              <div class="seg seg-fill">
                <button
                  v-for="q in (['fast', 'balanced', 'fine'] as Quality[])"
                  :key="q"
                  class="seg-btn"
                  :class="{ active: regenQuality === q }"
                  @click="selectRegenQuality(q)"
                >
                  {{ QUALITY_LABELS[q] }}
                </button>
              </div>
              <div class="hint-text">{{ QUALITY_HINTS[regenQuality] }}</div>
            </div>

            <div class="field">
              <label for="regen-trainer">训练器</label>
              <select id="regen-trainer" v-model="regenTrainer" @change="selectRegenTrainer">
                <option value="brush">OOOBrush（只出泼溅，不能出网格）</option>
                <option value="2dgs">2DGS（surfel，能出网格）</option>
              </select>
            </div>

            <div class="field">
              <label>产物</label>
              <div class="checks">
                <label class="check" :class="{ disabled: regenMeshLocked }">
                  <input
                    v-model="regenMesh"
                    type="checkbox"
                    :disabled="regenMeshLocked"
                  />
                  <span>出网格（TSDF 融合，几十秒到几分钟）</span>
                </label>
              </div>
              <div class="hint-text">
                <template v-if="regenMeshLocked">
                  当前选的 OOOBrush 只能出泼溅，出网格已锁定；需要网格时把训练器切到 2DGS。
                </template>
                <template v-else>不勾就不跑出网格；3D Tiles 切片仍在导出时按需执行。</template>
              </div>
            </div>

            <div v-if="showRegenAdvanced" class="field adv">
              <div class="adv-row">
                <label>迭代数</label>
                <input
                  v-model.number="regenIters"
                  type="number"
                  min="2000"
                  max="60000"
                  step="1000"
                  placeholder="留空 = 档位默认"
                />
                <span class="adv-unit">次</span>
              </div>
              <div class="adv-row">
                <label>训练长边</label>
                <input
                  v-model.number="regenSide"
                  type="number"
                  min="640"
                  max="4096"
                  step="80"
                  placeholder="留空 = 档位默认（精细档按显存自动）"
                />
                <span class="adv-unit">px</span>
              </div>
              <div class="hint-text">
                训练器默认 OOOBrush；需要网格时切到 2DGS 再勾「出网格」，切回 OOOBrush 会自动取消并锁住「出网格」。
              </div>
            </div>

            <div v-if="regenError" class="error-box">{{ regenError }}</div>
          </div>
          <div class="foot">
            <button class="btn" :disabled="regenBusy" @click="regenOpen = false">取消</button>
            <button class="btn primary" :disabled="regenBusy" @click="submitRegenerate">
              {{ regenBusy ? "准备中…" : "清空并重新生成" }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <Teleport to="body">
      <div v-if="reportOpen && task" class="modal-mask" @click.self="reportOpen = false">
        <div class="modal report-modal">
          <h3>任务报告 · {{ task.name }}</h3>
          <div class="body">
            <div v-if="reportLoading" class="report-content loading">正在读取报告…</div>
            <div v-else-if="reportError" class="error-box">{{ reportError }}</div>
            <pre v-else class="report-content">{{ reportText }}</pre>
          </div>
          <div class="foot">
            <button class="btn" :disabled="!task.outputs.report" @click="openReportDir">
              打开所在目录
            </button>
            <button class="btn primary" @click="reportOpen = false">关闭</button>
          </div>
        </div>
      </div>
    </Teleport>
  </aside>
</template>
