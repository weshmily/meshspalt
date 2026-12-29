import { createApp } from "vue";
import { createPinia } from "pinia";
import App from "./App.vue";
import "./style.css";

// 桌面端最怕"白屏但什么都不说"，把启动期异常直接画到页面上
const showFatal = (title: string, detail: string) => {
  const el = document.createElement("pre");
  el.style.cssText =
    "margin:0;padding:24px;color:#f66;background:#181818;font:13px/1.6 ui-monospace,Consolas,monospace;white-space:pre-wrap;height:100vh;overflow:auto";
  el.textContent = `【MeshSplat 启动失败】${title}\n\n${detail}\n\n把这段贴给开发者，或到工程目录看 work/logs。`;
  document.body.innerHTML = "";
  document.body.appendChild(el);
};

window.addEventListener("error", (e) => {
  showFatal(e.message || "脚本错误", e.error?.stack ?? String(e.filename ?? ""));
});
window.addEventListener("unhandledrejection", (e) => {
  const r = e.reason;
  showFatal("未处理的 Promise 异常", r?.stack ?? String(r));
});

try {
  createApp(App).use(createPinia()).mount("#app");
} catch (e) {
  showFatal("挂载失败", (e as Error)?.stack ?? String(e));
}
