# SuperSplat 源码（集成进 MeshSplat）

- 上游项目：https://github.com/playcanvas/supersplat
- 上游版本：v3.10.2（SuperSplat v3.10.2 / SplatTransform v3.13.1 / PlayCanvas Engine v2.24.3 / PCUI v6.2.0）
- 许可证：MIT，见同目录 `LICENSE`（Copyright (c) 2023 PlayCanvas Ltd）

本目录是 SuperSplat 编辑器的**源码级集成**副本：直接由 MeshSplat 的 Vite 构建并挂载到 `Viewport.vue` 的
`#ss-host` 容器中，不再单独 `npm run build`、不再通过 iframe 或 `public/supersplat/index.*` 加载。
运行时静态资源（locales、webp/gsaf wasm）位于 `public/supersplat/static/`，通过绝对路径 `/supersplat/static/...` 引用。

## 相对上游的主要改动

1. **挂载方式**：`main.ts` 导出 `mountSuperSplat(container)`，`index.ts` 改为导出入口；去掉独立页面启动、
   URL 参数、launchQueue、iframe 通信 API；移除 `version.json` 的 rollup 插件依赖，直接提供静态 `version.json`。
2. **同进程宿主机桥接**：重写 `host-bridge.ts`，通过 `registerHostBridge(events, scene)` 暴露
   `loadSplat / loadMesh / reset / setVisible / focus / meshFocus`，挂到 `window.__meshsplatBridge`。
3. **网格模型支持**：新增 `mesh-model.ts`，用 PlayCanvas `Mesh / MeshInstance` 绘制三角网格（`ElementType.model`），
   与高斯共享相机/深度缓冲，并接入 `scene.clear()`、场景管理器列表（`ui/splat-list.ts`）的显隐、改名、删除。
4. **宿主隔离**：`ui/editor.ts`、`ui/menu.ts`、`ui/scss/style.scss`、`ui/scss/drop-overlay.scss` 把原本挂在
   `document` / `body` / `html` 上的监听与样式限定到 `#app-container`；`shortcuts.ts` 仅在编辑器激活时响应全局快捷键。
   `vite.config.ts` 额外把 SuperSplat 与 PCUI 的 CSS 规则统一加上 `#app-container` 前缀，避免 `.panel` 等通用类名污染宿主界面。
5. **静态路径**：`ui/localization.ts`、`io/read/gsaf-decoder.ts`、`main.ts`（webp wasm）改为 `/supersplat/static/...` 绝对路径。
6. **构建兼容**：Vite 插件把 `.svg` 导入转成 data URI（还原上游 rollup-plugin-image 行为）；28 个 TS 文件补齐
   type-only 导入/导出修饰符以适配 Vite/esbuild 的类型擦除；`render.ts` 两个 `renderImpl` 显式标注 `Promise<boolean>` 以通过 TS 5.7 检查。
7. **图标/样式资源**：`ui/icons/*.svg` 仍按上游相对路径导入，由 Vite 插件内联。
8. **顶栏合并与精简**：`ui/editor.ts` 检测到宿主 `#ss-menu-slot` 时把 `#menu` 移进宿主顶栏（`.ss-menu-host`），
   与 MeshSplat 工具栏同行；`vite.config.ts` 的样式作用域改为 `:is(#app-container, .ss-menu-host)`。去掉 SuperSplat
   自带的悬浮顶栏 home/logo/折叠按钮、右下角 `SUPERSPLAT v3.x` 标签、整个「帮助」菜单（视频教程/用户指南/键盘快捷键/
   Discord/论坛/GitHub/报告问题/关于）及快捷键帮助弹窗，以及菜单里的「导出 / 重新导出 / 发布」与 `Ctrl+Shift+E`
   导出快捷键；导出统一走 MeshSplat 顶栏的导出逻辑。`shortcuts.ts` 把 `#ss-menu-slot` 也算作编辑器活跃区域。

改动记录同步见仓库根 `README.md` 的「中间视口：源码级集成 SuperSplat」。