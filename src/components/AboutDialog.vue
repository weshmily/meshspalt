<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref } from "vue";
import { OPEN_SOURCE_GROUPS } from "@/openSource";

const emit = defineEmits<{ close: [] }>();
const closeBtn = ref<HTMLButtonElement | null>(null);

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.preventDefault();
    emit("close");
  }
}

onMounted(() => {
  window.addEventListener("keydown", onKeydown);
  void nextTick(() => closeBtn.value?.focus());
});
onBeforeUnmount(() => window.removeEventListener("keydown", onKeydown));
</script>

<template>
  <Teleport to="body">
    <div class="modal-mask about-mask" @click.self="emit('close')">
      <div
        class="modal about-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="about-title"
      >
        <div class="about-head">
          <div>
            <h3 id="about-title">关于 MeshSplat</h3>
            <div class="about-sub">图片 / 视频 → 高斯泼溅 + 三角网格 + Cesium 3D Tiles</div>
          </div>
          <button
            ref="closeBtn"
            class="about-close"
            type="button"
            aria-label="关闭关于窗口"
            title="关闭（Esc）"
            @click="emit('close')"
          >
            ×
          </button>
        </div>

        <div class="about-body">
          <p class="about-intro">
            MeshSplat 使用了下面这些开源项目与引擎。版本按当前前端锁文件、Cargo.lock 与随包运行时整理，
            许可证以各项目官方仓库和安装目录 engines 内的 LICENSE 文件为准。
          </p>

          <section v-for="group in OPEN_SOURCE_GROUPS" :key="group.title" class="oss-group">
            <h4>{{ group.title }}</h4>
            <div class="oss-list">
              <div v-for="item in group.items" :key="item.name" class="oss-row">
                <div class="oss-name">
                  <div class="oss-name-line">
                    <b>{{ item.name }}</b>
                    <em v-if="item.version">{{ item.version }}</em>
                  </div>
                  <span class="oss-source" :title="item.source">
                    {{ item.source.replace(/^https?:\/\//, "") }}
                  </span>
                </div>
                <div class="oss-role">{{ item.role }}</div>
                <span class="oss-license">{{ item.license }}</span>
              </div>
            </div>
          </section>

          <p class="about-note">
            MeshSplat 自身代码按 AGPL-3.0 发布，详见仓库根 LICENSE。Tauri / 前端 / Rust 的传递依赖同样为开源组件（MIT、Apache-2.0、BSD 等），
            完整依赖树见 package.json、pnpm-lock.yaml、Cargo.lock；engines 不随源码仓库分发，第三方引擎及其许可文本需按 engines/README.md 准备。
          </p>
        </div>

        <div class="about-foot">
          <button class="btn" type="button" @click="emit('close')">关闭</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>