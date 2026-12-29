# MeshSplat Windows 安装包构建与发布

## 目标产物

- 唯一交付目录：仓库根 `release\`
- 文件名：`MeshSplat-<版本>-win-x64-setup.exe` + 同名 `.sha256`
- 目标环境：Windows 10 / 11 x64，NVIDIA RTX 20/30/40/50 系（编译了 sm_75/80/86/89/90/100/120 与 sm_120 PTX）
- 安装后自带：`mesh-splat.exe`、独立 Python 3.10.21 + PyTorch 2.7.1+cu128 + CUDA 12.8、2DGS、OOOBrush、COLMAP、FFmpeg/FFprobe、gotiler 切片器。客户只需 NVIDIA 显卡驱动。
- 安装包结构：Tauri 原生 NSIS + 预压缩 `engines.7z`（约 1.67 GB）+ `7zr.exe`，安装时由 `windows\hooks.nsh` 的 `POSTINSTALL` 解压到 `$INSTDIR\engines`。

> 为什么预压缩：NSIS 压缩数据有 2 GB 硬上限；运行时裁剪后约 4.65 GB / 19060 文件，直接让 makensis 压缩会报 `Internal compiler error #12345: error mmapping file ... is out of range`。预压后 NSIS 配置 `compression: "none"`，不再二次压缩。

## 前置条件

1. **工具**：Node.js、pnpm、Rust 工具链（MSVC）、PowerShell 7。如果前端/Rust 依赖有变化，先 `pnpm install`。
2. **引擎**：
   - 开发用引擎在仓库 `engines\`（约 6.5 GB，不进 git，说明见 `engines/README.md`）。
   - 打包暂存引擎在 `build\work\engines\`（由你准备；`prune-runtime.ps1` 只读这里，不读仓库根 `engines\`）。
3. **7-Zip 工具**放在 `build\work\tools\`：
   - `7zr.exe`（仅安装时解压）：<https://www.7-zip.org/a/7zr.exe>
   - `7zextra\x64\7za.exe`（打包压缩）：<https://www.7-zip.org/a/7zr.exe> 对应的 7-Zip 26.04 extra 包 `https://www.7-zip.org/a/7z2604-extra.7z` 解压得到
4. **仅重编 CUDA 扩展时需要**：Visual Studio 2022（含 MSVC C++ 工具）、`uv`（PATH 或 `UV` 环境变量）、`build\work\engines\gauss` 里的完整环境（`env`、`submodules`、`cuda`）。

## 构建顺序（核心）

`scripts\build-installer.ps1` 是唯一入口，按下面顺序执行；`pnpm package:win` 等价于调用它：

| 顺序 | 脚本 / 命令 | 输入 → 输出 | 可否跳过 |
| --- | --- | --- | --- |
| 0 | 准备暂存环境 | `engines\` → `build\work\engines\` | 只需准备一次，见下方两种方式 |
| 1 | `scripts\prune-runtime.ps1` | `build\work\engines` → `build\runtime\engines` + `manifest.json` | 不能；每次全删重建 |
| 2 | `scripts\validate-runtime.ps1 -IncludeColmapSmoke` | 校验运行时 | 可 `-SkipRuntimeValidation`（不推荐） |
| 3 | 可选冒烟：`train-smoke.ps1 -Dataset <dir>`、`mesh-tiles-smoke.ps1 -Dataset <dir>` | 运行时 + COLMAP 数据集 | 默认跳过，`-IncludeTrainingSmoke` 时必跑 |
| 4 | `scripts\pack-engines.ps1` | `build\runtime\engines` → `build\dist\engines.7z` + `7zr.exe` | 若压缩包比 `manifest.json` 新会自动跳过；可 `-Force` |
| 5 | `pnpm tauri build` | `dist\` 前端 + Rust release + `build\dist\engines.7z` → `src-tauri\target\release\bundle\nsis\MeshSplat_<版本>_x64-setup.exe` | 不能 |
| 6 | `scripts\publish-setup.ps1` | NSIS 产物 → `release\MeshSplat-<版本>-win-x64-setup.exe` + `.sha256` | 不能 |

一条命令（推荐）：

```powershell
cd <仓库根>\mesh-splat
pnpm package:win
# 或带真实冒烟（需自己指定一个 COLMAP 去畸变数据集：images/ + sparse/0/）：
pwsh -NoProfile -File scripts\build-installer.ps1 -IncludeTrainingSmoke -Dataset 'D:\data\my_colmap_undistorted'
```

### 第 0 步：`build\work\engines` 怎么准备

`build\work\engines` 是独立于仓库 `engines\` 的打包暂存目录，两种准备方式：

- **日常打包（不改 CUDA 扩展，最常见）**：从现成 `engines\` 复制精简运行期即可：
  ```powershell
  pwsh -NoProfile -File scripts\stage-engines.ps1 -Dest build\work\engines
  ```
  该副本不含 `gauss\cuda`、torch 头文件/`.lib`，不能再用来重编扩展。
- **需要重编 2DGS CUDA 扩展**：准备一份**完整**副本（包含 `gauss\cuda`、`gauss\env\Lib\site-packages\torch\include`、`.lib`、`gauss\2d-gaussian-splatting\submodules`），然后：
  ```powershell
  scripts\build-cuda-extensions.cmd
  ```
  - 脚本用 ASCII junction（默认 `C:\ms_pack`，可用 `MS_PACK_ASCII` 改）指向 `build\work\engines\gauss`，避免 nvcc 中文路径失败。
  - 只重编并校验 `simple-knn`、`diff-surfel-rasterization` 两个 2DGS 扩展；架构列表 `7.5;8.0;8.6;8.9;9.0;10.0;12.0+PTX`。
  - 脚本自动找 `uv`（PATH 或 `UV` 环境变量）与 Visual Studio 2022 的 `vcvars64.bat`。

### 第 2 步：`validate-runtime.ps1` 检查什么

- 独立 Python 前缀、torch `2.7.1+cu128` / CUDA 12.8、GPU matmul、`simple_knn` / `diff_surfel_rasterization` / `fused_ssim` / open3d / cv2 / mediapy / tensorboard 等 import。
- ffmpeg / ffprobe / colmap / tiler / brush-cli 版本。
- `-IncludeColmapSmoke`：默认用运行时自带 ffmpeg 生成两张 640×480 测试图，跑 COLMAP GPU SIFT 特征提取并断言特征数 > 0；也可传 `-ColmapImagesDir <目录>`（里面放 `img_00001.jpg` / `img_00002.jpg`）使用真实图片。

### 第 3 步：冒烟脚本（可选）

- `train-smoke.ps1 -Dataset <COLMAP 去畸变目录>`：2DGS / OOOBrush 10 迭代真实训练，产出 `point_cloud.ply` / `chkpnt*.pth`。
- `mesh-tiles-smoke.ps1 -Dataset <COLMAP 去畸变目录>`：2DGS 训练 → `render.py` TSDF（故意走中文路径）→ `shim` → `tiler` 切片。
- 两个脚本的 `-Dataset` 都是必填参数，不再内置个人路径；目录需含 `sparse\0\cameras.bin`。

### 快速重打包（只改应用代码）

改完 Vue / Rust / 文档后，如果 `build\dist\engines.7z` 和 `build\dist\7zr.exe` 已经存在：

```powershell
pnpm tauri:build   # 只做 tauri build + publish-setup，不重新裁剪/压缩引擎
```

若 `build\dist` 被清掉或引擎有更新，必须重新跑完整顺序 `pnpm package:win`。

## 裁剪范围与边界

- 不进入安装包：ffplay、COLMAP 测试入口与 ONNX CUDA Provider、示例资产、评测脚本、`.git`、CUDA 源码/头文件/`.lib`、编译缓存、PyTorch 测试、`__pycache__`。
- Python site-packages 白名单复制（torch/torchvision、open3d、cv2、scipy、skimage、trimesh、mediapy、tensorboard、2DGS 扩展等）。
- torch/lib 去掉 6 个按需动态加载的 CUDA 库（见 `prune-runtime.ps1` 的 `$dropCudaLibs`）：cuDNN 4 个子库、cusolverMg、nvrtc64_120_0.alt。训练链不跑 cuDNN 卷积；若以后新增依赖，需加回。
- 最终 `gauss/env` 是独立 Python（不含 `pyvenv.cfg`、不引用开发机路径）。
- 原始 `engines\` 永不删除；`build\work`、`build\runtime` 可随时重建。
- 中文路径：Open3D 的 PLY 读写走窄字符接口，流水线任务目录只保留 ASCII 名；`render.py` / `mesh_from_cloud.py` 已加 ASCII 临时目录中转。

## 验证记录（本机 RTX 4090 Laptop 16 GB，Windows）

- `prune-runtime.ps1`：runtime 4.65 GB / 19060 文件。
- `validate-runtime.ps1 -IncludeColmapSmoke`：`RUNTIME_VALIDATION_OK`。
- `train-smoke.ps1`：2DGS / OOOBrush 小规模训练通过。
- `mesh-tiles-smoke.ps1`：中文路径出网格 + 切片通过（`MESH_AND_TILES_SMOKE_OK`）。
- 安装包：Tauri NSIS 2.13.1 产出约 1.68 GiB；静默安装 `/S /D=<可写目录>` 后 `--probe-engines` 7/7 就绪，卸载干净。
- 未验证：其他显卡实机、完全干净无开发环境系统、安装版 GUI 里跑完整真实任务。安装向导显示体积约 1.7 GB，实际安装后约 4.7 GB。

## 常见问题

| 现象 | 原因 / 处理 |
| --- | --- |
| `Missing staging engines: ...build\work\engines` | 第 0 步没做；按上面的方式准备 `build\work\engines` |
| 缺少 7-Zip 工具 `...build\work\tools\...` | 按前置条件下载 `7zr.exe` 与 `7za.exe` |
| `tauri build` 找不到 `../build/dist/engines.7z` | 直接跑了 `pnpm tauri:build`；先 `pack-engines.ps1` 或完整跑 `pnpm package:win` |
| makensis `error mmapping file ... out of range` | 没走预压缩或归档超过 2 GB；恢复 `compression: "none"` + `engines.7z` 流程 |
| 冒烟报缺 `-Dataset` | 两个冒烟脚本必须显式给 COLMAP 去畸变目录 |
| 重编扩展找不到 `uv` / `vcvars64.bat` | 把 uv 加入 PATH 或设 `UV`；安装 VS 2022 C++ 桌面开发组件 |

## 许可证提醒

当前随包引擎里 **gotiler 是 AGPL-3.0、2DGS 是 Inria 非商用研究许可、FFmpeg 是 GPLv3 构建**。内部使用或自用没问题，但对外分发安装包 / 商用前必须按 [`OPEN_SOURCE.md`](OPEN_SOURCE.md) 处理许可证义务。