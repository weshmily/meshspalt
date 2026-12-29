# 代码规范与可读性约定

目标：新人和作者隔几个月回来，能在 10 分钟内看懂项目怎么跑、怎么打包、改哪块。规范不追求形式，优先保证命名直白、注释说明「为什么」、文档和脚本一致。

## 1. 语言与命名

- 界面文案、注释、日志、错误提示用**中文**；代码标识符（变量/函数/类型/文件）用**英文**。
- 面向用户的错误尽量写成「哪里错了 + 怎么办」的一句话，例如：`OOOBrush 出不了网格（没有可靠法向）。要么取消勾选「出网格」，要么把训练器换成 2DGS。`
- 前后端 IPC 类型统一 **camelCase**（Rust 侧 `#[serde(rename_all = "camelCase")]`），改字段两边同步，见 `src/shared/index.ts` 与 `src-tauri/src/model.rs`。
- 不要用 `tmp` / `data2` / `foo` 这类无名变量；临时变量也写清含义。

## 2. 目录与模块职责

| 位置 | 职责 |
| --- | --- |
| `src/App.vue` | 顶栏、任务/详情/视口三栏布局、导出菜单与全局进度遮罩 |
| `src/components/TaskList.vue` | 任务列表、新建任务弹窗、删除确认、打开工程 |
| `src/components/TaskDetail.vue` | 阶段进度、日志、开始/继续/重新生成弹窗、补拍弹窗、报告弹窗 |
| `src/components/Viewport.vue` | 挂载 SuperSplat、任务切换加载串行化、进度与错误态 |
| `src/stores/tasks.ts` | Pinia 任务状态、IPC 调用封装、事件订阅 |
| `src/ipc/index.ts` | 所有 Tauri `invoke` 的唯一出口 |
| `src/shared/index.ts` | 前后端共用类型与常量（阶段、质量档位、UI 映射） |
| `src/supersplat/` | 上游 SuperSplat v3.10.2 源码级集成 + 宿主桥接；改动记到 `UPSTREAM.md` |
| `src-tauri/src/main.rs` | Tauri 命令注册、应用状态、命令行入口 |
| `src-tauri/src/model.rs` | 任务数据模型与阶段定义（唯一数据契约） |
| `src-tauri/src/pipeline.rs` | 七阶段流水线实现、阶段日志/进度/取消/缓存清理 |
| `src-tauri/src/planner.rs` | 质量档位默认值、训练参数与显存/预算策略 |
| `src-tauri/src/engines.rs` | 引擎探测、启动、训练器选择与就绪校验 |
| `src-tauri/src/runner.rs` | 子进程运行、进度解析、超时/取消/进程树清理 |
| `src-tauri/src/project.rs` | `project.json` 读写、阶段状态、日志文件 |
| `scripts/` | 只做构建/验证/打包；参数化，禁止硬编码个人路径 |
| `docs/` | 打包、开源、规范、历史实施笔记 |

## 3. 代码写法约定

- **注释写原因**：例如为什么不能用 NSIS 直接压、为什么清缓存才能重新生成、为什么去掉 cuDNN 子库；不要逐行翻译代码。
- **错误处理**：Rust 命令返回 `Result<_, String>`，错误信息给中文原因；前端用 `errText(e)` 转成可展示文本，不直接 `alert`。
- **异步 UI**：耗时操作必须给明确 busy 状态，禁用按钮并显示进度/「准备中…」，失败写回弹窗或页面错误框。
- **事件与状态**：后端通过 `task://update` / `task://log` 推送，前端更新 Pinia；不要靠定时轮询任务状态。
- **脚本**：PowerShell 统一 `$ErrorActionPreference = 'Stop'`，外部命令检查 `$LASTEXITCODE`；参数有默认值时也要允许显式覆盖；不要写死某个人的用户名/盘符。
- **文档**：命令、脚本、路径改名时同步更新 README / `docs/PACKAGING.md` / `engines/README.md`；新增脚本要在打包文档的职责表里出现。

## 4. 现有体量与重构建议（不阻塞功能）

当前几个文件偏大，后续新功能尽量按职责拆，避免继续堆：

| 文件 | 规模 | 建议 |
| --- | --- | --- |
| `src-tauri/src/pipeline.rs` | ~5400 行 | 按阶段拆为 `pipeline/{mod,analyze,frames,colmap,train,mesh,tiles,report,reshoot,support}.rs`；公共的 `Ctx`/路径/日志先留在 `mod.rs` |
| `src-tauri/src/main.rs` | ~1700 行 | 命令按领域拆 `commands/{task,export,project,engines}.rs`；保留薄注册层 |
| `src/style.css` | ~2300 行 | 拆成 `styles/{base,layout,modal,viewport,components}.css` 或按组件配合 CSS Modules/Scoped |
| `src/supersplat/` | 上游副本 | 保持「尽量少改上游、改动集中记录在 `UPSTREAM.md`」，新增宿主能力优先放 `host-bridge.ts` / `mesh-model.ts` |

重构注意：一次只动一块、先补类型检查或最小回归；打包链路相关的脚本改动完成前先解析语法并在本机跑一次 `pnpm typecheck` / `cargo check`。

## 5. 提交与开源卫生

- 不提交 `engines/*` 二进制、`build/`、`release/`、`src-tauri/target/`、`dist/`、个人路径/日志/截图。
- 不引入未登记的依赖；新增依赖确认许可证并更新 `docs/OPEN_SOURCE.md` 的清单。
- 新增第三方源码或二进制，必须同时保留 LICENSE 并在文档注明版本、上游链接、是否修改。
- 功能提交建议按小步：`feat: ...`、`fix: ...`、`docs: ...`、`chore(packaging): ...`。