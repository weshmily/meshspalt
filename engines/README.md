# engines —— 外部引擎依赖清单、安装路径与版本

本目录存放 MeshSplat 运行所需的第三方引擎。`engines/` 已被 `.gitignore` 忽略，**不提交二进制**；克隆源码后按本文准备。

探测器 `src-tauri/src/engines.rs` 按下列相对路径查找：

- 环境变量 `MESHSPLAT_ENGINES` 指定的目录（优先级最高）
- 正式安装包：`<安装目录>/resources/engines/`
- 便携目录：`<exe 同级>/resources/engines/` 或 `<exe 同级>/engines/`
- 开发期：仓库根 `engines/`

> 版本基准：以下版本是 `scripts/validate-runtime.ps1` 校验的打包运行时版本（来自 `build/work/engines` → `build/runtime/engines`）。仓库根 `engines/` 是开发目录，可能保留旧版环境；本地跑训练/切片时请先用文末命令核对实际版本。

## 1. 必需组件

| 包 / 组件 | 版本 | 安装路径（相对 `engines/`） | 来源 / 说明 | 许可证 |
| --- | --- | --- | --- | --- |
| FFmpeg / FFprobe | `9.1-essentials_build-www.gyan.dev` | `ffmpeg/bin/ffmpeg.exe`、`ffmpeg/bin/ffprobe.exe` | gyan.dev Windows ffmpeg essentials 构建；不需要 `ffplay.exe` | GPLv3（该构建启用 GPL） |
| COLMAP | `4.2.1`（`bd1fcf6`，CUDA，profile `4.2.1-runtime.3`） | `colmap/bin/colmap.exe`、`colmap/bin/*.dll`、`colmap/lib/colmap/vocab_tree_faiss_flickr100K_words256K.bin`、`colmap/licenses/` | Windows x64 CUDA 版；词袋树用于视频闭环检测，不能省略 | BSD-3-Clause（随包附第三方许可） |
| CPython | `3.10.21`（python-build-standalone，windows x86_64） | `gauss/py/cpython-3.10.21-windows-x86_64-none/` | 独立 Python 解释器，由 uv `0.12.9` 安装 | PSF License |
| Python 虚拟环境 | 由 `uv 0.12.9` 创建 | `gauss/env/` | 开发环境探 `gauss/env/Scripts/python.exe`；裁剪后的运行时使用 `gauss/env/python.exe`，两者都识别 | 见各 Python 包许可证 |
| PyTorch / torchvision | `torch 2.7.1+cu128`、`torchvision 0.22.1+cu128`、CUDA `12.8` | `gauss/env/Lib/site-packages/` | 2DGS 训练与出网格依赖；`torch/lib` 内含 CUDA 运行库 | BSD-3-Clause + NVIDIA CUDA EULA |
| 2DGS | 官方 2D-GS 仓库 + CUDA 扩展 `simple_knn 1.0.0`、`diff_surfel_rasterization 0.0.1`、`fused_ssim 0.0.0` | `gauss/2d-gaussian-splatting/`（含 `train.py`、`render.py`）；扩展在 `site-packages` | 出网格训练器，启动脚本为 `train.py` / `render.py` | **Inria/MPII 非商用研究许可**（`LICENSE.md`） |
| 2D→3D / 点云转网格脚本 | 本仓库自带 | `gauss/shim/splat_2d_to_3d.py`、`gauss/shim/mesh_from_cloud.py` | 2DGS 输出转换与点云 Poisson 出网格 | 随本仓库 AGPL-3.0 |
| OOOBrush | `brush-cli 1.0.0`（OOOBrush `ooo-v1.3.0` headless，commit `3a4cc1ab`） | `brush/brush-cli.exe`、`brush/LICENSE`、`brush/BUILDINFO.json`、`brush/SHA256SUMS` | 不出网格时的默认训练器 | Apache-2.0 |
| gotiler 切片器 | `3.2.0`（commit `ae9df3875bbd65a3f2fdd1296bb4be667d511331`） | `tiler/tiler.exe`、`tiler/share/`（PROJ 数据）、`tiler/LICENSE.md`、`tiler/THIRD-PARTY-LICENSES.md` | 高斯 / 3D Tiles 切片；本机从 `%LOCALAPPDATA%\Programs\gotiler` 复制，并保留 `share/` | AGPL-3.0 |

## 2. Python 依赖（`build/work/engines` 基准）

安装位置：`engines/gauss/env/Lib/site-packages/`。以下为本项目直接使用/校验的包，完整传递依赖以 `*.dist-info` 为准。

| 包 | 版本 | 用途 |
| --- | --- | --- |
| python | 3.10.21 | 运行时解释器 |
| torch | 2.7.1+cu128 | 2DGS / 点云处理 |
| torchvision | 0.22.1+cu128 | 2DGS 依赖 |
| numpy | 1.26.4 | 数值计算 |
| scipy | 1.15.3 | 2DGS / 点云处理 |
| open3d | 0.18.0 | TSDF 融合、网格后处理 |
| opencv-python | 4.11.0.86 | 图像读写 |
| scikit-image | 0.21.0 | 图像处理 |
| pillow | 12.3.0 | 图像 I/O |
| plyfile | 1.1.3 | PLY 读写 |
| trimesh | 4.3.2 | 网格处理 |
| matplotlib | 3.10.9 | 可视化 / 报告 |
| mediapy | 1.1.2 | 2DGS 可视化 |
| lpips | 0.1.4 | 2DGS 图像评估 |
| tqdm | 4.66.2 | 进度条 |
| tensorboard | 2.22.0 | 训练日志 |
| setuptools | 75.8.0 | CUDA 扩展构建兼容（84 版移除 `pkg_resources`） |
| simple_knn | 1.0.0 | 2DGS 本地 CUDA 扩展 |
| diff_surfel_rasterization | 0.0.1 | 2DGS 本地 CUDA 扩展 |
| fused_ssim | 0.0.0 | 2DGS 本地 CUDA 扩展 |

## 3. 仅打包 / 重编时需要的工具

| 工具 | 版本 | 安装路径 | 说明 |
| --- | --- | --- | --- |
| 7-Zip | 26.04 | `build/work/tools/7zr.exe`、`build/work/tools/7zextra/x64/7za.exe` | 仅安装包预压缩/解压使用，不在 `engines/` 内；来源见 `docs/PACKAGING.md` |
| uv | 0.12.9（本机） | 加入 PATH，或通过 `UV` 环境变量指定 | 仅重建 Python 环境时使用 |
| CUDA Toolkit / VS2022 C++ | CUDA 12.8、MSVC v143 | 系统安装 | 仅重编 2DGS 的 CUDA 扩展时使用，运行时不带开发工具链 |

## 4. 目录结构

```
engines/
├─ ffmpeg/bin/                         ffmpeg.exe / ffprobe.exe（ffplay 已删）
├─ colmap/
│  ├─ bin/                             colmap.exe + 依赖 DLL
│  ├─ lib/colmap/                      vocab_tree_faiss_flickr100K_words256K.bin
│  └─ licenses/                        第三方许可声明
├─ tiler/
│  ├─ tiler.exe                        gotiler 3.2.0
│  ├─ share/                           PROJ 数据
│  ├─ LICENSE.md                       AGPL-3.0
│  └─ THIRD-PARTY-LICENSES.md
├─ brush/
│  ├─ brush-cli.exe                    OOOBrush headless CLI 1.0.0
│  ├─ LICENSE / BUILDINFO.json / SHA256SUMS
└─ gauss/
   ├─ py/cpython-3.10.21-windows-x86_64-none/   独立 CPython 3.10.21
   ├─ env/                             venv（含 torch 2.7.1+cu128 等）
   ├─ 2d-gaussian-splatting/           官方 2DGS 源码
   └─ shim/                            2D→3D 与点云转网格脚本
```

## 5. 安装与核对

1. 将上表组件按对应相对路径放入 `engines/`；安装包构建则放入 `build/work/engines/`，后续由 `scripts/prune-runtime.ps1` 裁成 `build/runtime/engines/`。
2. 运行体检（不依赖个人素材，自动生成 COLMAP 冒烟测试图）：

```powershell
pwsh -NoProfile -File scripts/validate-runtime.ps1 -IncludeColmapSmoke
```

3. 手动查看当前版本（开发目录）：

```powershell
& engines\ffmpeg\bin\ffmpeg.exe -version | Select-Object -First 1
& engines\colmap\bin\colmap.exe --version | Select-Object -First 1
& engines\tiler\tiler.exe version
& engines\brush\brush-cli.exe --version
& engines\gauss\env\Scripts\python.exe -c "import sys,torch,torchvision; print(sys.version.split()[0], torch.__version__, torchvision.__version__, torch.version.cuda)"
```

> 注意：当前仓库根 `engines/gauss/env` 若仍是旧开发环境（torch 2.1.2+cu121），只能用于旧测试；打包与训练基准以 `build/work/engines` / `build/runtime/engines` 的 `torch 2.7.1+cu128` 为准，建议用同一套环境重建或直接以 `build/work/engines` 作为开发目录。

## 6. 训练入口

```powershell
$root = (Resolve-Path .).Path
$py = Join-Path $root 'engines\gauss\env\Scripts\python.exe'
Set-Location (Join-Path $root 'engines\gauss\2d-gaussian-splatting')
& $py train.py -s <数据集目录> -m <输出目录> --iterations 7000
```

数据集目录形如 `images/` + `sparse/0/`（COLMAP 去畸变产物），或带 `depths/` 做深度监督。

## 7. 重编 CUDA 扩展

随包 `engines/gauss` 只保留运行期内容，不含私有 CUDA 12.8 工具链、扩展源码子模块和编译脚本。需要重编时使用 `build/work/engines` 的完整构建环境，执行 `scripts/build-cuda-extensions.cmd`（只编 `simple-knn` 与 `diff-surfel-rasterization`），不要把源码/工具链再塞回随包 `engines/`。依赖细节：`setuptools` 保持 `75.8.0`；`diff-surfel-rasterization` 的 `third_party/glm` 子模块若拉取失败需手动补。

## 8. 打包注意

`gauss` 目录约 4.0 GB（主要是 venv 里的 torch CUDA 运行库）；出安装包时由 `scripts/prune-runtime.ps1` 走白名单裁剪（约 4.65 GB→安装包），7z 最大压缩后约 1.6 GB。详细步骤见 `docs/PACKAGING.md`。