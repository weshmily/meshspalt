<div align="center">
  <h1>MeshSplat</h1>
  <p><b>Windows 桌面端三维重建工具 · 照片 / 视频 / 点云 → 高斯模型 + 三角网格 + Cesium 3D Tiles</b></p>
  <p><sub>本地算力跑完整条流水线，素材不出本机</sub></p>
  <p>
    <a href="#环境要求"><img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6?logo=windows11&logoColor=white" alt="Platform" /></a>
    <a href="#环境要求"><img src="https://img.shields.io/badge/GPU-NVIDIA%20RTX-76B900?logo=nvidia&logoColor=white" alt="GPU" /></a>
    <a href="https://tauri.app"><img src="https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white" alt="Tauri 2" /></a>
    <a href="https://vuejs.org"><img src="https://img.shields.io/badge/Vue-3-4FC08D?logo=vuedotjs&logoColor=white" alt="Vue 3" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-FF6600.svg" alt="License" /></a>
    <a href="#开源许可"><img src="https://img.shields.io/badge/2DGS-%E9%9D%9E%E5%95%86%E7%94%A8-e0a33e.svg" alt="2DGS" /></a>
  </p>
  <p>
    <a href="https://weareshmily.top/meshsplat/"><b>官网</b></a>
    &nbsp;·&nbsp;
    <a href="https://pan.quark.cn/s/690ee275c9a2">夸克网盘下载</a>
    &nbsp;·&nbsp;
    <a href="https://pan.baidu.com/s/1UXEgYAeK8Uwss0Oam1xPeQ?pwd=4v5w">百度网盘下载</a>
  </p>
</div>

把现场绕拍的照片、视频或已有的影像 + 稠密点云丢进来，MeshSplat 走完七个阶段，直接产出 **高斯模型 PLY、三角网格、Cesium 3D Tiles**，并在内置的源码级 SuperSplat 视口里查看、编辑、导出。

- **一条链路到底** —— 抽帧、位姿、训练、出网格、切片、验收报告都在同一个应用里，不用在多套工具之间导数据。
- **按目标选引擎** —— 只要高斯就用 OOOBrush，要网格再切 2DGS，不为用不上的能力付算力。
- **产物直接上云** —— 高斯与网格可以合并成一套 3D Tiles，导出前按需切片，丢给 Cesium 就能流式加载。

---

## 下载安装

| 渠道 | 地址 | 说明 |
| --- | --- | --- |
| 官网 | <https://weareshmily.top/meshsplat/> | 功能演示、截图与更新说明 |
| 夸克网盘 | <https://pan.quark.cn/s/690ee275c9a2> | 安装包 `MeshSplat-0.2.0-win-x64-setup.exe` |
| 百度网盘 | <https://pan.baidu.com/s/1UXEgYAeK8Uwss0Oam1xPeQ?pwd=4v5w> | 同上，提取码 `4v5w` |

两个网盘渠道任选其一，安装包完全相同。安装后首次启动需指定工程根目录；`engines/` 已随安装包打包，无需另外准备。

---

## 目录

- [下载安装](#下载安装)
- [功能概览](#功能概览)
- [七阶段流水线](#七阶段流水线)
- [训练引擎](#训练引擎)
- [输入与输出](#输入与输出)
- [环境要求](#环境要求)
- [快速开始（开发）](#快速开始开发)
- [接入引擎](#接入引擎)
- [打包安装包](#打包安装包)
- [目录结构](#目录结构)
- [文档索引](#文档索引)
- [开源许可](#开源许可)
- [约定](#约定)

---

## 功能概览

| | 能力 | 说明 |
| :--: | --- | --- |
| ⚙️ | **七阶段流水线** | 素材分析 → 抽帧 → 位姿解算（COLMAP）→ 训练 → 出网格 → 切片 → 报告，支持断点续跑、单阶段重跑、随时取消 |
| 🧠 | **训练按需选引擎** | 不出网格走 OOOBrush（只出高斯），要网格走 2DGS（surfel + TSDF） |
| 🌐 | **全景视频输入** | 支持单段已拼接、单目、完整 360×180 的 2:1 ERP MP4；自动识别 `Spherical equirectangular` 元数据，2:1 但无元数据时在新建任务里手动确认 |
| 🖥️ | **中间视口** | 源码级集成 SuperSplat v3.10.2（PlayCanvas，不用 iframe、不引入 three.js）；网格由自研 `MeshModel` 用 PlayCanvas 绘制，支持选择 / 删除 / 显隐 / 改名，导出统一走宿主逻辑 |
| 📦 | **多格式导出** | 高斯 PLY（含视口编辑结果，分块流式写盘）、网格 PLY、网格 GLB、3D Tiles 切片（导出前按需切片） |
| 🗂️ | **任务管理** | 多任务列表、手动选工程根目录；已完成任务可「重新生成」（可选质量档位 / 训练器 / 是否出网格 / 训练参数）或「补拍」 |
| ⌨️ | **命令行批处理** | `--run` / `--task` / `--reshoot` 等参数，无界面也能跑流水线 |

> 全景输入的边界：COLMAP 用 `EQUIRECTANGULAR` 解球面位姿，再展开为 6 个 92° FOV 针孔面给 OOOBrush / 2DGS 训练。**不支持**双鱼眼（INSV）、双目、VR180、裁切或旋转球面、图片全景与全景补拍。

## 七阶段流水线

```mermaid
flowchart LR
    A["素材分析<br/>analyze"] --> B["抽帧<br/>frames"] --> C["位姿解算<br/>colmap"] --> D["训练<br/>train"] --> E["出网格<br/>mesh"] --> F["切片<br/>tiles"] --> G["验收报告<br/>report"]
```

| 阶段 | 做什么 | 产物 |
| --- | --- | --- |
| `analyze` | 扫描图片 / 视频 / 点云，判定纯照片或影像 + 点云 | `project.json` stats |
| `frames` | FFprobe 探测、FFmpeg 按档位精确抽帧 | `work/frames/` |
| `colmap` | COLMAP 特征 / 匹配 / 稀疏重建 / 去畸变 | `work/colmap/undistorted/` |
| `train` | 2DGS 或 OOOBrush 训练（按是否出网格自动选） | `work/train/.../point_cloud.ply` |
| `mesh` | 纯照片走 TSDF（2DGS）；影像 + 点云走 Poisson | `out/mesh.ply` |
| `tiles` | 高斯切片（2D→3D 补 `scale_2` + tiler），可合并网格 | `out/tiles/...` |
| `report` | Markdown 验收报告 | `out/report.md` |

详细参数、算法说明与踩坑记录见 [`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md)（内容较早但保留细节）；当前行为以本 README 与源码为准。

## 训练引擎

| 对比项 | OOOBrush | 2DGS |
| --- | --- | --- |
| 适用目标 | 只要高斯模型，快速出结果 | 需要三角网格，做剖切、量测、切片 |
| 重建方式 | 高斯泼溅训练，直接产出点云 PLY | surfel + TSDF 融合，产出网格 |
| 版本 | OOOBrush 1.3.0（headless） | 官方 2D-GS + CUDA 扩展 |
| 许可 | Apache-2.0 | Inria / MPII **非商用**研究许可 |

## 输入与输出

| 方向 | 支持 |
| --- | --- |
| **输入** | 照片序列 · 视频 / 2:1 ERP 全景视频 · 影像 + 稠密点云 |
| **输出** | 高斯模型 PLY · 三角网格 PLY · 网格 GLB · Cesium 3D Tiles |

## 环境要求

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 / 11 x64 |
| 显卡 | NVIDIA RTX 系列（训练与 TSDF 走 CUDA） |
| 开发环境 | Node.js · pnpm · Rust |
| 引擎运行时 | 白名单裁剪后约 **4.65 GB** |

## 快速开始（开发）

在仓库根目录 `mesh-splat\` 执行：

```powershell
pnpm install
pnpm app               # 启动 Tauri 桌面窗口（真正带 Rust 后端）
pnpm dev               # 只起前端界面，浏览器看 UI，无 IPC
pnpm typecheck         # 前端类型检查
pnpm typecheck:supersplat
pnpm build             # 前端类型检查 + 打包到 dist/
```

## 接入引擎

`engines/` 目录**不进 git**，需要本地准备：

```text
engines/
├─ ffmpeg/bin/                 ffmpeg.exe / ffprobe.exe
├─ colmap/                     COLMAP 4.2.1 CUDA 版 + 词袋树
├─ brush/brush-cli.exe         OOOBrush 1.3.0（Apache-2.0）
├─ tiler/tiler.exe             gotiler 切片器
└─ gauss/                      独立 Python 3.10 + torch 2.7.1+cu128 + 2DGS
```

探测路径、版本和目录说明见 [`engines/README.md`](engines/README.md)。**缺失引擎不会让应用崩溃**，顶部引擎状态会提示未就绪。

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
| `scripts/train-smoke.ps1` / `mesh-tiles-smoke.ps1` | 运行时 + COLMAP 数据集 | 可选真实训练 / 出网格 / 切片冒烟 |
| `scripts/pack-engines.ps1` | `build\runtime\engines` → `build\dist\engines.7z` | 预压避免 NSIS 2 GB 上限；已是最新则跳过 |
| `scripts/build-installer.ps1` | 以上全部 + `pnpm tauri build` | 一键全流程，`pnpm package:win` 调它 |
| `scripts/publish-setup.ps1` | `src-tauri\target\release\bundle\nsis\*setup.exe` → `release\` | 统一发布安装包和 SHA256 |

> 只改前端 / Rust 代码、不动引擎时，如果 `build\dist\engines.7z` 已存在，可用 `pnpm tauri:build` 快速重打包；否则请跑 `pnpm package:win`。

已发布的 **v0.2.0** 安装包见 [下载安装](#下载安装)。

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

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [`docs/PACKAGING.md`](docs/PACKAGING.md) | 安装包构建顺序、前置条件、校验与排错 |
| [`docs/OPEN_SOURCE.md`](docs/OPEN_SOURCE.md) | 开源可行性评估、第三方许可证清单和待办 |
| [`docs/CODE_STYLE.md`](docs/CODE_STYLE.md) | 代码规范、模块职责和重构建议 |
| [`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md) | 历史实施笔记（参数、实验数据、视口改造细节） |
| [`engines/README.md`](engines/README.md) | 外部引擎依赖、安装路径与版本 |
| [`src/supersplat/UPSTREAM.md`](src/supersplat/UPSTREAM.md) | SuperSplat 上游版本和改动清单 |

## 开源许可

本项目采用 **GNU Affero General Public License v3.0（AGPL-3.0）** 免费开源，许可证全文见根目录 [`LICENSE`](LICENSE)。

- 本仓库自身的应用代码按 AGPL-3.0 发布；修改后再分发或提供网络服务时，需要按 AGPL-3.0 公开对应源码。
- `engines/` 第三方引擎不随源码仓库分发，按 [`engines/README.md`](engines/README.md) 自行准备，并遵守各自许可证（FFmpeg GPLv3、COLMAP BSD-3、OOOBrush Apache-2.0、gotiler AGPL-3.0）。
- 分发安装包时还需保留各第三方组件的 LICENSE、版权声明和源码获取方式，详见 [`docs/OPEN_SOURCE.md`](docs/OPEN_SOURCE.md)。

> [!WARNING]
> **2DGS 使用 Inria / MPII 非商用研究许可，不得用于商业用途。** 如需商业发行安装包，须先向 Inria 获取授权，或替换为可商用的训练器。

## 约定

- 界面文案、注释用中文；代码标识符用英文。
- 前端 Vue 3 + TypeScript + Pinia；后端 Rust + Tauri 2；IPC 字段统一 camelCase。
- 视口不引入 three.js；网格用 PlayCanvas 绘制。
- 不要把本机绝对路径、个人素材路径写进脚本或文档；脚本参数化。
- 打包 / 引擎 / 文档变更同步更新 `docs/PACKAGING.md` 与 `engines/README.md`。

<div align="center">
  <sub>Windows 10/11 x64 · NVIDIA RTX · AGPL-3.0</sub>
</div>

