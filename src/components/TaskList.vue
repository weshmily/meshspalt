<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { useTaskStore } from "@/stores/tasks";
import { errText, getSettings, inTauri, pickDirectory, scanSource, setProjectsRoot } from "@/ipc";
import {
  QUALITY_DEFAULTS,
  QUALITY_HINTS,
  QUALITY_LABELS,
  trainerIterations,
  humanSize,
  trainerMakesMesh,
  type Quality,
  type ScanInfo,
  type Task,
  type Trainer,
  type VideoProjection,
} from "@/shared";

const store = useTaskStore();

const showNew = ref(false);
const draftName = ref("");
const draftQuality = ref<Quality>("balanced");
const draftDir = ref("");
const draftMesh = ref(false);
/** 默认直接显示档位值；清空仍表示使用档位默认，只有不同的值才写 overrides */
const draftIters = ref<number | null>(
    trainerIterations("balanced", "brush"),
  );
const draftSide = ref<number | null>(
    QUALITY_DEFAULTS.balanced.longSide || null,
  );
/** 训练器：默认 OOOBrush（只出泼溅）；需要网格时手动切 2DGS 再勾出网格 */
const draftTrainer = ref<Trainer>("brush");
/** OOOBrush 只能出泼溅，出网格直接锁死并取消勾选（2DGS 是唯一能出网格的训练器） */
const meshLocked = computed(
  () => !trainerMakesMesh(draftTrainer.value),
);
watch(draftTrainer, (t) => {
  if (!trainerMakesMesh(t)) draftMesh.value = false;
  syncDraftDefaults();
});
const showAdvanced = ref(false);
const projectsRoot = ref("");
const scanning = ref(false);
const scan = ref<ScanInfo | null>(null);
/** 新建时的视频投影：扫描到已确认 ERP 默认全景；2:1 无元数据时让用户点选 */
const draftProjection = ref<VideoProjection>("perspective");
const formError = ref("");
const creating = ref(false);

const canCreate = computed(
  () => draftDir.value.length > 0 && !!scan.value && !creating.value,
);

async function pickDir() {
  if (!inTauri()) {
    formError.value = "浏览器预览里没有目录选择，用 pnpm app 起桌面端";
    return;
  }
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    directory: true,
    multiple: false,
    title: "选素材目录（照片 / 视频 / 点云）",
  });
  if (typeof picked === "string") {
    draftDir.value = picked;
    await doScan(picked);
  }
}

async function doScan(path: string) {
  scanning.value = true;
  formError.value = "";
  scan.value = null;
  try {
    scan.value = await scanSource(path);
    const p = scan.value.panorama;
    draftProjection.value =
      p?.eligible && p.confirmedErp && !p.requiresChoice
        ? "equirectangular"
        : "perspective";
    if (!draftName.value.trim()) {
      draftName.value = path.split(/[\\/]/).filter(Boolean).pop() ?? "";
    }
  } catch (e) {
    formError.value = errText(e);
  } finally {
    scanning.value = false;
  }
}

function syncDraftDefaults() {
  draftIters.value = trainerIterations(draftQuality.value, draftTrainer.value);
  // 精细档 longSide=0 表示交给后端按显存/源图自动决定，输入框留空
  draftSide.value = QUALITY_DEFAULTS[draftQuality.value].longSide || null;
}

function selectQuality(quality: Quality) {
  draftQuality.value = quality;
  syncDraftDefaults();
}

function selectTrainer() {
  syncDraftDefaults();
}

function openNew() {
  draftName.value = "";
  draftDir.value = "";
  draftQuality.value = "balanced";
  draftTrainer.value = "brush";
  draftMesh.value = false;
  draftProjection.value = "perspective";
  showAdvanced.value = false;
  scan.value = null;
  formError.value = "";
  syncDraftDefaults();
  showNew.value = true;
  void loadRoot();
}

async function loadRoot() {
  if (!inTauri()) return;
  try {
    projectsRoot.value = (await getSettings()).projectsRoot;
  } catch {
    projectsRoot.value = "";
  }
}

/** 换工程根：以后新建的任务都落在这个目录下 */
async function pickRoot() {
  if (!inTauri()) {
    formError.value = "浏览器预览里没有目录选择，用 pnpm app 起桌面端";
    return;
  }
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    directory: true,
    multiple: false,
    title: "选工程目录（每个任务的 work / out 都建在这里）",
  });
  if (typeof picked !== "string") return;
  try {
    projectsRoot.value = await setProjectsRoot(picked);
    await store.refresh();
  } catch (e) {
    formError.value = errText(e);
  }
}

async function submitNew() {
  if (!canCreate.value) return;
  creating.value = true;
  formError.value = "";
  try {
    const defaults = QUALITY_DEFAULTS[draftQuality.value];
    const defaultIters = trainerIterations(draftQuality.value, draftTrainer.value);
    await store.create({
      name: draftName.value,
      sourceDir: draftDir.value,
      quality: draftQuality.value,
      options: { mesh: meshLocked.value ? false : draftMesh.value, tiles: false },
      projection: draftProjection.value,
      overrides: {
        iterations:
          draftIters.value === defaultIters
            ? undefined
            : (draftIters.value ?? undefined),
        longSide:
          (draftSide.value ?? 0) === defaults.longSide ? undefined : (draftSide.value ?? undefined),
        trainer: draftTrainer.value,
      },
    });
    showNew.value = false;
  } catch (e) {
    formError.value = errText(e);
  } finally {
    creating.value = false;
  }
}

function modeLabel(t: Task): string {
  return t.mode === "fused" ? "影像+点云" : "纯照片";
}

function timeLabel(ts: number): string {
  const d = new Date(ts);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

function progressLabel(t: Task): string {
  if (t.status === "running") {
    const s = t.stages.find((x) => x.status === "running");
    if (!s) return "进行中";
    return s.progress === null ? s.label : `${s.label} ${Math.round(s.progress * 100)}%`;
  }
  if (t.status === "done") return "已完成";
  if (t.status === "failed") return "失败";
  if (t.status === "paused") return "已暂停";
  return "草稿";
}

const listError = ref("");

/** 打开磁盘上已有工程（完成的或跑到一半的都可以继续） */
async function openExisting() {
  listError.value = "";
  if (!inTauri()) {
    listError.value = "浏览器预览里没法打开本地工程，用 pnpm app 起桌面端";
    return;
  }
  const picked = await pickDirectory("打开已有工程（选工程目录，里面要有 project.json）");
  if (!picked) return;
  try {
    await store.openExisting(picked);
  } catch (e) {
    listError.value = errText(e);
  }
}

/** 把"删除但保留文件"的任务放回列表 */
async function restore(id: string) {
  listError.value = "";
  try {
    await store.restore(id);
  } catch (e) {
    listError.value = errText(e);
  }
}

/** 删除：列表条目上的垃圾桶入口，先问再动手 */
const delTarget = ref<Task | null>(null);
const delFiles = ref(false);
const deleting = ref(false);

function askDelete(t: Task) {
  listError.value = "";
  delTarget.value = t;
  // 已经在「已删除」里的任务再藏一次没意义，默认勾上真删
  delFiles.value = t.hidden;
}

/** 正在跑的任务也能删，删之前先把这一句说清楚 */
const delRunning = computed(() => delTarget.value?.status === "running");

async function confirmDelete() {
  const t = delTarget.value;
  if (!t || deleting.value) return;
  deleting.value = true;
  listError.value = "";
  try {
    await store.remove(t.id, delFiles.value);
    delTarget.value = null;
  } catch (e) {
    listError.value = errText(e);
  } finally {
    deleting.value = false;
  }
}
</script>

<template>
  <aside class="panel right">
    <div class="panel-head">
      <span>任务</span>
      <div class="head-actions">
        <button
          class="btn ghost sm"
          title="打开磁盘上已有工程（已完成或跑到一半的都能继续）"
          @click="openExisting"
        >
          打开工程
        </button>
        <span class="head-sep" />
        <button class="btn ghost sm" @click="openNew">+ 新建</button>
      </div>
    </div>

    <div class="panel-body flush">
      <div v-if="store.visibleTasks.length === 0" class="empty">
        还没有任务<br />
        点右上角「新建」，选一组素材开始
      </div>

      <div v-else class="task-list">
        <div
          v-for="t in store.visibleTasks"
          :key="t.id"
          class="task-item"
          :class="{ active: t.id === store.currentId, hidden: t.hidden }"
          @click="store.select(t.id)"
        >
          <span class="status-dot" :class="t.status" />
          <div class="meta">
            <div class="name" :title="t.name">{{ t.name }}</div>
            <div class="sub">
              <span>{{ modeLabel(t) }}</span>
              <span>{{ QUALITY_LABELS[t.quality] }}</span>
              <span>{{ timeLabel(t.createdAt) }}</span>
            </div>
            <div class="sub progress-line">
              {{ progressLabel(t) }}
              <span v-if="t.hidden" class="hidden-tag">已删除</span>
            </div>
          </div>
          <button
            v-if="t.hidden"
            class="mini"
            title="放回任务列表（文件一直都在）"
            @click.stop="restore(t.id)"
          >
            恢复
          </button>
          <button
            class="mini del"
            :title="t.status === 'running' ? '删除这个任务（会先停掉正在跑的阶段）' : '删除这个任务（可选是否连本地文件一起删）'"
            @click.stop="askDelete(t)"
          >
            删除
          </button>
        </div>
      </div>

      <div v-if="listError" class="error-box">{{ listError }}</div>
    </div>

    <div v-if="store.hiddenCount > 0" class="panel-foot">
      <button class="btn ghost sm" @click="store.toggleHidden()">
        {{ store.showHidden ? "收起已删除" : `显示已删除 (${store.hiddenCount})` }}
      </button>
    </div>

    <div v-if="delTarget" class="modal-mask" @click.self="delTarget = null">
      <div class="modal">
        <h3>删除任务</h3>
        <div class="body">
          <div class="del-name">{{ delTarget.name }}</div>
          <div v-if="delRunning" class="del-hint warn">
            这个任务正在跑，删除会先停掉当前阶段（引擎进程会被结束）。已经跑完的阶段留下的产物照常保留或随目录一起删。
          </div>
          <div class="del-hint">
            默认只从任务列表里移除，工程目录和产物都留着，随时能在列表底部「显示已删除」里恢复。
          </div>
          <label class="check">
            <input v-model="delFiles" type="checkbox" />
            <span>同时删除本地文件（整个工程目录，不可恢复）</span>
          </label>
          <div class="del-path" :class="{ danger: delFiles }">{{ delTarget.projectDir }}</div>
          <div class="hint-text">
            原始素材目录不受影响：{{ delTarget.sourceDir }}
          </div>
        </div>
        <div class="foot">
          <button class="btn" @click="delTarget = null">取消</button>
          <button
            class="btn"
            :class="{ danger: delFiles }"
            :disabled="deleting"
            @click="confirmDelete"
          >
            {{ deleting ? "处理中…" : delFiles ? "删除任务和文件" : delRunning ? "停止并删除" : "删除任务" }}
          </button>
        </div>
      </div>
    </div>

    <div v-if="showNew" class="modal-mask" @click.self="showNew = false">
      <div class="modal">
        <h3>新建任务</h3>
        <div class="body">
          <div class="field">
            <label>素材目录</label>
            <div class="dir-row">
              <div class="dir-path" :class="{ empty: !draftDir }" :title="draftDir">
                {{ draftDir || "还没选目录" }}
              </div>
              <button class="btn sm" @click="pickDir">选择…</button>
            </div>
          </div>

          <div v-if="scanning" class="scan-hint">正在扫描素材…</div>
          <div v-else-if="scan" class="scan-card">
            <div class="scan-line">
              图片 <b>{{ scan.stats.images }}</b> · 视频
              <b>{{ scan.stats.videos }}</b> · 点云 <b>{{ scan.stats.clouds }}</b>
              · {{ humanSize(scan.stats.totalBytes) }}
            </div>
            <div class="scan-line dim">
              自动判定：{{ scan.mode === "fused" ? "影像 + 点云（点云定几何）" : "纯照片" }}
            </div>
            <div v-if="scan.sample.length" class="scan-sample">
              {{ scan.sample.join(" · ") }}
            </div>
            <template v-if="scan.panorama">
              <div class="scan-line dim pano-title">
                视频投影：{{ scan.panorama.fileName }}
                <template v-if="scan.panorama.confirmedErp && scan.panorama.eligible">
                  · 检测到 360×180 等距柱状全景元数据
                </template>
                <template v-else-if="scan.panorama.unsupported">
                  · 当前 2:1 视频不支持全景处理
                </template>
                <template v-else-if="scan.panorama.requiresChoice">
                  · 2:1 画幅，请确认真实投影
                </template>
              </div>
              <div v-if="scan.panorama.eligible" class="seg seg-fill pano-seg">
                <button
                  type="button"
                  class="seg-btn"
                  :class="{ active: draftProjection === 'perspective' }"
                  @click="draftProjection = 'perspective'"
                >
                  普通视频
                </button>
                <button
                  type="button"
                  class="seg-btn"
                  :class="{ active: draftProjection === 'equirectangular' }"
                  @click="draftProjection = 'equirectangular'"
                >
                  全景视频（360×180 ERP）
                </button>
              </div>
              <div
                class="scan-pano-hint"
                :class="{ warn: scan.panorama.unsupported }"
              >
                {{ scan.panorama.reason }}
              </div>
            </template>
          </div>

          <div class="field">
            <label>任务名</label>
            <input v-model="draftName" placeholder="例如：换流变本体 1221" />
          </div>

          <div class="field">
            <label for="trainer-select">训练器</label>
            <select id="trainer-select" v-model="draftTrainer" @change="selectTrainer">
              <option value="brush">OOOBrush（只出泼溅，不能出网格）</option>
              <option value="2dgs">2DGS（surfel，能出网格）</option>
            </select>
          </div>

          <div class="field">
            <label>
              质量档位
              <button
                class="link-toggle"
                type="button"
                @click="showAdvanced = !showAdvanced"
              >
                {{ showAdvanced ? "收起训练参数" : "训练参数…" }}
              </button>
            </label>
            <div class="seg seg-fill">
              <button
                v-for="q in (['fast', 'balanced', 'fine'] as Quality[])"
                :key="q"
                class="seg-btn"
                :class="{ active: draftQuality === q }"
                @click="selectQuality(q)"
              >
                {{ QUALITY_LABELS[q] }}
              </button>
            </div>
            <div class="hint-text">{{ QUALITY_HINTS[draftQuality] }}</div>
          </div>

          <div class="field">
            <label>产物</label>
            <div class="checks">
              <label class="check" :class="{ disabled: meshLocked }">
                <input v-model="draftMesh" type="checkbox" :disabled="meshLocked" />
                <span>出网格（TSDF 融合，几十秒到几分钟）</span>
              </label>
            </div>
            <div class="hint-text">
              <template v-if="meshLocked">
                当前选的 OOOBrush 只能出泼溅，出网格已锁定；3D Tiles 切片改为导出时按需执行。
              </template>
              <template v-else>不勾就不跑出网格，事后也能在顶栏补勾</template>
            </div>
          </div>

          <div v-if="showAdvanced" class="field adv">
            <div class="adv-row">
              <label>迭代数</label>
              <input
                v-model.number="draftIters"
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
                v-model.number="draftSide"
                type="number"
                min="640"
                max="4096"
                step="80"
                placeholder="留空 = 档位默认（精细档按显存自动）"
              />
              <span class="adv-unit">px</span>
            </div>
            <div class="hint-text">
              训练器默认 OOOBrush，出网格默认不勾选。需要网格时把训练器切到 2DGS 再勾「出网格」；
              切回 OOOBrush 会自动取消并锁住「出网格」。
            </div>
            <div class="hint-text">
              高斯流程对齐 OOOSplat 自动优化：三档抽帧 6/8/12 fps（保底 30 帧），COLMAP 特征图 1200/1600/3200、
              特征数 4096/8192/16384；OOOBrush 快速 fast 8k（增密 0.0022/0.11/7000，上限 50 万点）、
              均衡 balanced 15k（0.002/0.12/13000，100 万点）、精细 30k 按显存选 highLarge / highStandard / highLow
              （0.0015~0.0018 / 0.13~0.15 / 21000~24000，上限 120~400 万点），显存不足自动降级。
              出网格仍由 2DGS 的 TSDF 完成。手填长边会同时覆盖抽帧/去畸变工作尺寸、Brush 训练尺寸和 COLMAP 特征图尺寸。
              透明 PNG / 带 alpha 的视频会自动走 RGBA + Mask 训练，不再合成白底。
            </div>
          </div>

          <div class="field">
            <label>工程目录</label>
            <div class="dir-row">
              <div class="dir-path" :title="projectsRoot">
                {{ projectsRoot || "默认位置" }}
              </div>
              <button class="btn sm" @click="pickRoot">更改…</button>
            </div>
            <div class="hint-text">每个任务的 work / out 建在这个目录下，换位置只影响之后新建的</div>
          </div>

          <div v-if="formError" class="error-box">{{ formError }}</div>
        </div>
        <div class="foot">
          <button class="btn" @click="showNew = false">取消</button>
          <button class="btn primary" :disabled="!canCreate" @click="submitNew">
            {{ creating ? "创建中…" : "创建任务" }}
          </button>
        </div>
      </div>
    </div>
  </aside>
</template>
