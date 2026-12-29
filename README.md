# MeshSplat

Windows 桌面端三维重建工具：把现场照片 / 视频 / 影像+点云，一键处理成 **高斯模型（PLY）+ 三角网格 + Cesium 3D Tiles**，并在内置的源码级 SuperSplat 视口里查看、编辑和导出。

> 面向 Windows 10/11 x64 + NVIDIA RTX 显卡；开发环境需要 Node.js / pnpm / Rust。

## 功能概览

- **七阶段流水线**：素材分析 → 抽帧 → 位姿解算（COLMAP）→ 训练 → 出网格 → 切片 → 报告，支持断点续跑、单阶段重跑、取消。
- **训练按需选引擎**：不出网格用 OOOBrush（只出高斯），要网格用 2DGS（surfel + TSDF）。
- **全景视频输入（对齐 OOOSplat）**：支持单段已拼接、单目、完整 360×180 的 2:1 ERP MP4；自动识别 `Spherical equirectangular` 元数据，2:1 但无元数据时在新建任务里手动确认。COLMAP 用 `EQUIRECTANGULAR` 解球面位姿，再展开为 6 个 92° FOV 针孔面给 OOOBrush / 2DGS 训练；不支持双鱼眼（INSV）、双目、VR180、裁切/旋转球面、图片全景与全景补拍。
- **中间视口**：源码级集成 SuperSplat v3.10.2（PlayCanvas，不用 iframe、不引入 three.js），网格由自研 `MeshModel` 用 PlayCanvas 绘制；支持选择/删除/显隐/改名，导出统一走宿主逻辑。
- **导出**：高斯 PLY（含 SuperSplat 编辑后的结果，分块流式写盘）、网格 PLY、网格 GLB、3D Tiles 切片（导出前按需切片）。
- **任务管理**：多任务列表、手动选工程根目录、已完成任务可「重新生成」（可选质量档位/训练器/是否出网格/训练参数）或「补拍」。
- **命令行批处理**：`--run` / `--task` / `--reshoot` 等参数无界面跑流水线。

## 快速开始（开发）

在仓库根目录 `mesh-splat\` 执行：

```powershell
pnpm install
pnpm app            # 启动 Tauri 桌面窗口（真正带 Rust 后端）
pnpm dev            # 只起前端界面，浏览器看 UI，无 IPC
pnpm typecheck      # 前端类型检查
pnpm typecheck:supersplat
pnpm build          # 前端类型检查 + 打包到 dist/
```

### 接入引擎

`engines/` 目录不进 git，需要本地准备：

```text
engines/
├─ ffmpeg/bin/                 ffmpeg.exe / ffprobe.exe
├─ colmap/                     COLMAP 4.2.1 CUDA 版 + 词袋树
├─ brush/brush-cli.exe         OOOBrush 1.3.0（Apache-2.0）
├─ tiler/tiler.exe             gotiler 切片器
└─ gauss/                      独立 Python 3.10 + torch 2.7.1+cu128 + 2DGS
```

探测路径、版本和目录说明见 [`engines/README.md`](engines/README.md)。缺失引擎不会让应用崩溃，顶部引擎状态会提示未就绪。

## 打包安装包

完整说明见 **[`docs/PACKAGING.md`](docs/PACKAGING.md)**，这里只记顺序：

```powershell
# 0. 准备 build\work\engines（完整暂存环境）和 build\work\tools（7zr.exe + 7za.exe）
# 1. 若改了 CUDA 扩展源码，先重编：scripts\build-cuda-extensions.cmd
# 2. 一条命令完成：裁剪 → 校验 → 可选冒烟 → 预压 engines.7z → NSIS → 发布
pnpm package:win
# 产物：release\MeshSplat-<版本>-win-x64-setup.exe + .sha256
```

各脚本职责：

| 脚本 | 输入 → 输出 | 说明 |
| --- | --- | --- |
| `scripts/stage-engines.ps1` | `engines\` → 指定目录 | 复制精简运行期；**不用于**重编 CUDA 扩展 |
| `scripts/prune-runtime.ps1` | `build\work\engines` → `build\runtime\engines` | 白名单裁剪（约 4.65 GB） |
| `scripts/validate-runtime.ps1` | 运行时目录 | 独立 Python / CUDA / 原生引擎体检 |
| `scripts/train-smoke.ps1` / `mesh-tiles-smoke.ps1` | 运行时 + COLMAP 数据集 | 可选真实训练/出网格/切片冒烟 |
| `scripts/pack-engines.ps1` | `build\runtime\engines` → `build\dist\engines.7z` | 预压避免 NSIS 2 GB 上限；已是最新则跳过 |
| `scripts/build-installer.ps1` | 以上全部 + `pnpm tauri build` | 一键全流程，`pnpm package:win` 调它 |
| `scripts/publish-setup.ps1` | `src-tauri\target\release\bundle\nsis\*setup.exe` → `release\` | 统一发布安装包和 SHA256 |

> 只改前端 / Rust 代码、不动引擎时，如果 `build\dist\engines.7z` 已存在，可用 `pnpm tauri:build` 快速重打包；否则请跑 `pnpm package:win`。

## 目录结构

```text
src/                  前端：App.vue / components / stores / ipc / shared
src/supersplat/       SuperSplat v3.10.2 源码级集成与宿主桥接
public/supersplat/    SuperSplat 运行时静态资源（locales、wasm 等）
src-tauri/            Rust 后端、Tauri 配置、NSIS 钩子（windows/hooks.nsh）
engines/              本地引擎（不进 git，见 engines/README.md）
scripts/              打包、校验、冒烟、CUDA 扩展编译脚本
docs/                 打包、开源评估、代码规范、详细实施笔记
build/                [gitignore] 构建暂存、裁剪运行时、7z 工具
release/              [gitignore] 唯一安装包交付目录
```

## 流水线与产物

| 阶段 | 做什么 | 产物 |
| --- | --- | --- |
| analyze | 扫描图片/视频/点云，判定纯照片或影像+点云 | `project.json` stats |
| frames | FFprobe 探测、FFmpeg 按档位精确抽帧 | `work/frames/` |
| colmap | COLMAP 特征/匹配/稀疏重建/去畸变 | `work/colmap/undistorted/` |
| train | 2DGS 或 OOOBrush 训练（按是否出网格自动选） | `work/train/.../point_cloud.ply` |
| mesh | 纯照片 TSDF（2DGS）；影像+点云走 Poisson | `out/mesh.ply` |
| tiles | 高斯切片（2D→3D 补 scale_2 + tiler），可合并网格 | `out/tiles/...` |
| report | Markdown 验收报告 | `out/report.md` |

详细参数、算法说明、踩坑记录见归档 [`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md)（内容较早但保留细节）；当前行为以本 README 与源码为准。

## 文档索引

- [`docs/PACKAGING.md`](docs/PACKAGING.md)：安装包构建顺序、前置条件、校验与排错。
- [`docs/OPEN_SOURCE.md`](docs/OPEN_SOURCE.md)：开源可行性评估、第三方许可证清单和待办。
- [`docs/CODE_STYLE.md`](docs/CODE_STYLE.md)：代码规范、模块职责和重构建议。
- [`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md)：历史实施笔记（参数、实验数据、视口改造细节）。
- [`engines/README.md`](engines/README.md)：外部引擎依赖、安装路径与版本。
- [`src/supersplat/UPSTREAM.md`](src/supersplat/UPSTREAM.md)：SuperSplat 上游版本和改动清单。

## 开源许可

本项目采用 **GNU Affero General Public License v3.0（AGPL-3.0）** 免费开源，许可证全文见根目录 [`LICENSE`](LICENSE)。

- 本仓库自身的应用代码按 AGPL-3.0 发布；修改后再分发或提供网络服务时，需要按 AGPL-3.0 公开对应源码。
- `engines/` 第三方引擎不随源码仓库分发，按 [`engines/README.md`](engines/README.md) 自行准备，并遵守各自许可证（FFmpeg GPLv3、COLMAP BSD-3、OOOBrush Apache-2.0、gotiler AGPL-3.0）。
- **2DGS 使用 Inria/MPII 非商用研究许可**：不得用于商业用途；如需商业发行安装包，需先向 Inria 获取授权或替换为可商用训练器。
- 分发安装包时还需保留各第三方组件的 LICENSE、版权声明和源码获取方式，详见 [`docs/OPEN_SOURCE.md`](docs/OPEN_SOURCE.md)。

## 约定

- 界面文案、注释用中文；代码标识符用英文。
- 前端 Vue 3 + TypeScript + Pinia；后端 Rust + Tauri 2；IPC 字段统一 camelCase。
- 视口不引入 three.js；网格用 PlayCanvas 绘制。
- 不要把本机绝对路径、个人素材路径写进脚本或文档；脚本参数化。
- 打包/引擎/文档变更同步更新 `docs/PACKAGING.md` 与 `engines/README.md`。