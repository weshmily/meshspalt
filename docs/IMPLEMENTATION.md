# MeshSplat（历史实施笔记，归档）

> 本文是早期详细 README 的归档，保留参数、实验数据和实现细节供查阅。
> 其中部分命令、路径和待办可能已过时；当前使用与打包说明请以仓库根 `README.md` 和 `docs/PACKAGING.md` 为准。

桌面端：现场素材（照片 / 视频 / 影像+点云）→ 高斯模型 + 三角网格 + Cesium 3D Tiles。
详细设计与参数见仓库根目录 `../../图片转高斯模型与网格提取操作手册.md`（第 11~13 节）。

## 技术栈

- 后端：Rust + Tauri 2（`src-tauri`）
- 前端：Vue 3 + TypeScript + Vite（`src`）
- 视口：源码级集成 SuperSplat v3.10.2（源码在 `src/supersplat/`，由 `src/supersplat-loader.mjs` 懒加载挂载，非 iframe；高斯渲染/编辑/选择/删除全部走 SuperSplat 原生逻辑；网格模型由 `MeshModel` 用 PlayCanvas 绘制，不引入 three.js）
- 包管理：pnpm 单包项目（根目录 `package.json` 管理全部依赖，无 workspace 子包）
- 复用：`../model-editor-rs` 的 `core`（减面、图集、glb、meshopt、LAS）—— **目前是"参考"，还没真接**：
  `Cargo.toml` 里没有 `me-core` 依赖，`glb.rs` / 图集 / 减面都是本项目自己的实现；
  LAS 读取也还没接（见下面「影像 + 点云（fused）路线」）
- 配色：跟 `model-editor-rs` 一套（`#181818` / `#202020` / `#f60`），12px 字号、4px 圆角

## 目录

目录结构对齐 ooosplat / Tauri 官方惯例：应用本体直接放在仓库根（`src` + `src-tauri`），只有一个交付目录 `release\`。

```
src/                  前端（Vue 3 + TypeScript + Vite）：App / components / ipc / stores
  shared/             前后端共用的 IPC 类型与常量（与 Rust 的 camelCase 对齐）
src/supersplat/       SuperSplat v3.10.2 源码级集成（与项目同构建，由 src/supersplat-loader.mjs 懒加载挂载；含 MeshModel、host-bridge 等改造）
public/supersplat/    SuperSplat 运行时静态资源（static/：locales、webp/gsaf wasm 等，按绝对路径引用）
src-tauri/            Rust 后端、Tauri 配置、图标、capabilities、NSIS 安装钩子（windows/hooks.nsh）
public/               前端静态资源
engines/              开发期随包引擎（不进 git）：ffmpeg / COLMAP / 2DGS / OOOBrush / 切片器，详见 engines/README.md
scripts/              构建、打包、校验脚本（prune-runtime / validate-runtime / pack-engines / build-installer / publish-setup / 冒烟 / CUDA 扩展）
docs/PACKAGING.md     安装包与运行时裁剪说明
build/                [gitignore] 构建中间产物：work（引擎暂存、7-Zip 工具、冒烟）、runtime（裁剪后的运行时）
release/              [gitignore] 唯一交付目录：MeshSplat-<版本>-win-x64-setup.exe + .sha256
src-tauri/target/     [gitignore] Cargo 编译缓存（由 Tauri 管理，不用手动看）
```

## 开发

在仓库根目录（`mesh-splat\`）直接执行：

```bash
pnpm install
pnpm dev            # 只起前端，浏览器打开 http://127.0.0.1:5178（无 IPC，仅看界面）
pnpm app            # 起 Tauri 窗口（真正带 Rust 后端），等同 pnpm tauri:dev
pnpm tauri:dev      # 同上
pnpm typecheck      # vue-tsc 类型检查
pnpm build          # 前端类型检查 + 打包到 dist/
pnpm tauri:build    # 出 NSIS 安装包，并自动发布到 release\MeshSplat-<版本>-win-x64-setup.exe（+ .sha256）
pnpm package:win    # 全流程：裁剪运行时 → 校验 → 预压 engines.7z → tauri build → 发布到 release\（详见 docs/PACKAGING.md）
```

说明：1420、1460 在部分 Windows 上会落进 Hyper-V 端口保留段（占用时 Vite 报 `EACCES: permission denied`），vite 固定用 **5178**，`tauri.conf.json` 的 `devUrl` 同步为 `http://127.0.0.1:5178`。

### 命令行批处理（无界面）

```bash
mesh-splat.exe --run "D:\素材\换流站" --quality fast --name 换流站
mesh-splat.exe --task 20261221-141424_site   # 复用已有任务，只跑没完成的阶段
mesh-splat.exe --reshoot 20261221-141424_site --run "D:\素材\补拍照片" [--condition good|appearance|geometry] [--camera-same] [--root 工程根]
mesh-splat.exe --no-mesh --no-tiles          # 只要高斯，不跑网格/切片
mesh-splat.exe --ply2glb out\mesh.ply out\mesh.glb   # 只转格式，不起界面
mesh-splat.exe --mspts out\splat_3d.ply out\splat.mspts   # 只导预览二进制（排查用）
# --quality: fast | balanced | fine   （默认 fast）
```

跑完七个阶段自动退出，阶段变化打到 stdout，产物路径最后一并打印。适合夜间批处理 / 自测 / CI。
任务工程默认落在 `%LOCALAPPDATA%\com.meshsplat.desktop\projects\<时间戳_名字>`，
界面上「新建任务 → 工程目录」可以改到别的盘，存进 `app_config_dir\settings.json`。

> **目录名只留 ASCII**：任务目录里的中文会被 `sanitize()` 丢掉（`冒烟3` → 目录尾部为空时用 `task`），
> 因为 Open3D 的 rply 用 ANSI `fopen` 写 PLY，路径含中文一律 `RPly: Unable to create file`，
> 而融合网格正是核心产物。任务的中文名字完整保存在 `project.json` 的 `name` 里，界面上照常显示。

## 流水线（七阶段）

| 阶段 | 做什么 | 关键产物 |
| --- | --- | --- |
| 分析 | 递归扫素材（图片/视频/点云，跳过 work、out、node_modules），判定纯照片 / 影像+点云 | `project.json` 里的 stats |
| 抽帧 | 先 FFprobe 读分辨率/fps/时长/alpha（并用 FFprobe 数实际帧数）；按 OOOSplat Quality v2 用 6/8/12 fps（保底 30 帧、补帧池 9/12/15 fps）算出精确源帧索引，写 `select='if(eq(n,pivot),1,…)'` 过滤脚本交给 FFmpeg 逐帧直取（`-/filter:v`，`setpts=N/TB`，`lanczos` 精确缩到工作尺寸 1600/1920/…），按源帧号命名 `vidXX_0000000123.jpg`；含 alpha 输出 RGBA PNG | `work/frames/img_00001.jpg…` 或 `vidXX_0000000000.png` |
| 位姿解算 | 透明素材按 OOOSplat：图片透明稿黑底预乘 RGB + 灰度 alpha Mask，视频透明稿原 RGB + 128 阈值二值 Mask（统一 `--ImageReader.mask_path`，不对透明图合成白底）；不透明素材缩工作长边存 JPEG。COLMAP 4.2 提特征（`SIMPLE_RADIAL` + `single_camera` + 档位 `max_image_size` 1200/1600/3200 与 `max_num_features` 4096/8192/16384，显式 GPU/CPU）→ 图片一律全对匹配、视频顺序匹配（overlap 10，找得到内置词袋树就开闭环检测）→ mapper（精细 + 透明遮罩允许 two-view tracks，取注册最多的模型）→ `image_undistorter`（`copy_policy=copy`、`max_scale=1`、工作长边上限）；透明素材再用同一相机去畸变原图与 Mask，合成 RGBA 训练图 | `work/colmap/undistorted/sparse/0` |
| 训练 | **按需换引擎**：要网格走 2DGS `train.py`（MeshSplat 自己的 TSDF 流程不变），只要高斯走 **OOOBrush** `brush-cli.exe`（对齐 OOOSplat 自动优化开启的 `brushProfiles`） | `work/train/point_cloud/iteration_N/point_cloud.ply` |
| 出网格 | 纯照片走 `render.py` TSDF 融合（`fuse_post.ply`）；影像+点云走 Poisson（`shim/mesh_from_cloud.py`） | `out/mesh.ply` |
| 切片 | 2D→3D 补 `scale_2` 后 `tiler splats`；有点云再 `tiler pcloud`；勾了出网格则额外合一套 `merged` | `out/tiles/splat/tileset.json`、`out/tiles/merged/tileset.json`、`out/splat_3d.ply` |
| 报告 | Markdown：素材、指标（帧数/注册数/迭代/PSNR）、产物清单、验收清单 | `out/report.md` |

`出网格` / `切片` 是可选阶段：新建任务时勾，或跑完后在顶栏补勾再点「重新生成」。
不勾就整段跳过（阶段状态记 `skipped`），核心链路只留 分析→抽帧→位姿→训练→报告。

### 训练参数（迭代数 / 长边可以被手改）

新建任务里「质量档位」右边有个 **训练参数…**，展开能填两个数（留空 = 按档位走）：

| 项 | 作用 | 夹取范围 | 档位默认（快速 / 均衡 / 精细） |
| --- | --- | --- | --- |
| 迭代数 | 2DGS 传 `train.py --iterations`，OOOBrush 传 `--total-train-iters`；不手填时按训练器取默认（2DGS 快速 15k / 均衡 20k / 精细 30k；OOOBrush 快速 8k / 均衡 15k / 精细 30k） | 2000 ~ 60000 | 15k或8k / **20k或15k** / 30k |
| 训练长边 | 覆盖该档的工作分辨率上限：视频抽帧目标尺寸、COLMAP 预处理/去畸变训练图尺寸和特征图 `max_image_size`、OOOBrush `--max-resolution`；2DGS 走 `-r` | 640 ~ 4096 | 1600 / **1920** / 0=按显存自动（highLow 3200 · highStandard 3840 · highLarge 源图） |

参数对齐 OOOSplat 自动优化开启（`planner_enabled=true`）：抽帧 6/6/8/12 与补帧池 9/12/15 fps；工作长边 fast 1600 / balanced 1920 / 精细按显存；SFM `max_image_size` 1200/1600/3200、特征数 4096/8192/16384；OOOBrush profile：

| 档位 | profile | 默认步数 | max-splats | 增密 threshold / fraction / stop | max-resolution |
| --- | --- | --- | --- | --- | --- |
| 快速 | fast | 8000 | 500,000 | 0.0022 / 0.11 / 7000 | 1600 |
| 均衡 | balanced | 15000 | 1,000,000 | 0.002 / 0.12 / 13000 | 1920 |
| 精细 | highLow（显存 < 8 GB / 读不到） | 30000 | 1,200,000 | 0.0018 / 0.13 / 21000 | 3200 |
| 精细 | highStandard（≥ 8 GB） | 30000 | 1,500,000 | 0.0016 / 0.14 / 23000 | 3840 |
| 精细 | highLarge（≥ 12 GB） | 30000 | 4,000,000 | 0.0015 / 0.15 / 24000 | 源图长边 |

`max-splats` 按 OOOSplat `splat_budget` 动态计算（不再固定用 profile 默认值）：`round(系数 * sqrt(2462476*0.063362106 * 有效像素 * tracked / observations))`，Fast/Balanced/High 系数 0.2/0.3/0.4，再套显存保护（每 1 GiB 50 万），保证不低于 SFM 初始点数，补拍热启动时也不低于原高斯点数（`dataset/init.ply`）；解析失败才退回 profile 默认值。精细档显存不足按 highLarge → highStandard → highLow → highEmergency（2000）自动降级重试（快速/均衡无降级）。COLMAP mapper 全局 BA 触发频率按 OOOSplat `baPolicyVersion=5` 设为 1.30/1.30；COLMAP 换成 OOOSplat 锁定定制版 `colmap-4.2.1-runtime.3`（CUDA + Caspar），按 OOOSplat `select_for_mapper` 策略：NVIDIA GPU 可用且数据库关键点、验证匹配均 ≥ 200 万时走「局部 Ceres + 全局 Caspar GPU（gpu_index=0）」，小数据集走 Ceres；Caspar 失败会自动清掉残缺模型回退 Ceres 重跑。三者 `sh_degree=3`、`-r 1`。透明 PNG / 带 alpha 视频不再合成白底：训练图保留 RGBA，训练 loss 同时用 alpha mask 屏蔽 render 与 GT 背景（2DGS 额外 mask 法向/畸变正则），避免透明底产生一圈白色/橙色“花边”。

词袋树来自 OOOSplat COLMAP 运行时（`engines/colmap/lib/colmap/vocab_tree_faiss_flickr100K_words256K.bin`，72 MB，SHA256 与 OOOSplat `colmap-runtime.json` 一致）；视频顺序匹配会自动启用 `loop_detection=1`（period 10 / num_images 50）。平滑训练仍会从 1000、3000、7000、15000 和最终迭代写检查点，续训逻辑不变（OOOBrush 本身无续训检查点）。

`Plan::for_task(task)` 负责把档位默认值和手填值合起来（`planner.rs`），手填值会 clamp，
0 或负数按"没填"处理（防止一个笔误把任务跑废）。project.json 里存成 `overrides: { iterations, longSide }`，
老工程没有这个字段也能正常读；详情面板会显示「手改参数」那一行，方便事后对账。

精细档默认不再使用原始像素：5614×4058 原图在 16 GB 显存上会溢出到共享显存，实测慢到约 4 分钟/迭代；
1920 长边保留 30000 次训练，作为默认配置，仍可在「训练参数…」里手动提高。

训练在 1000、3000、7000、15000 和最终迭代写 `work/train/chkpnt*.pth`，采用临时文件写完后原子改名。
训练阶段重跑时自动选择最近的完整检查点，通过 `--start_checkpoint` 续训；只有达到目标迭代数的 PLY 才作为最终结果复用。
界面进度最多 10 秒刷新一次，单次迭代超过 10 秒时逐次刷新，不再等满 1% 才更新。

### 训练器：出网格走 2DGS，不出网格走 OOOBrush

| 训练器 | 位置 | 什么时候用 | 能不能出网格 |
| --- | --- | --- | --- |
| **2DGS**（`2dgs`） | `engines/gauss/2d-gaussian-splatting` | 勾了「出网格」或手选 | ✅ 有可靠法向场，进 TSDF |
| **OOOBrush**（`brush`） | `engines/brush/brush-cli.exe`（Apache-2.0，OOOBrush `ooo-v1.3.0`） | 不勾出网格且装了 OOOBrush，或手选 | ❌ 3DGS 椭球表示，没有可靠法向 |

自动规则在 `engines::pick_trainer()`，一句话：**手选优先；否则看勾没勾出网格 —— 勾了 2DGS，没勾就 OOOBrush，
OOOBrush 没装退回 2DGS**。新建任务的「高级项 → 训练器」可以手选（自动 / 2DGS / OOOBrush），
手选会写进 `overrides.trainer`；实际用了哪个记在 `metrics.trainer`，详情面板与 `out/report.md` 都会显示。
老工程里的 `3dgs` / `fastgs` 训练器记录在读取时会归到 OOOBrush，不会让旧 `project.json` 打不开。

三道守卫，避免"选了出网格的训练器组合却出不来东西"：

- 新建任务时手选 OOOBrush 又勾着「出网格」，`create_task` 直接拒（提示切 2DGS 或取消勾选）；
- 跑到出网格阶段，如果实际训练器不支持（例如老工程 `overrides` 是后来才手改的），`stage_mesh` 报
  「这次训练用的是 X，它没有可用的法向场，出不了网格…」并让阶段失败，而不是糊一个空网格；
- fused（影像+点云）路线的 Poisson 出网格不依赖 2DGS 法向，所以不受上面那条限制。

参数差异（`pipeline::stage_train`）：

- **2DGS** 走 `engines/gauss/env` 便携 Python：`train.py -s <dataset> -m <model> --iterations N -r <resolution> --sh_degree 3`，支持检查点续训；透明素材的 alpha mask 同时乘到 render/GT 及法向、畸变正则。
- **OOOBrush** 直接调 `brush-cli.exe`：`--total-train-iters N --max-resolution L --refine-every 200 --max-splats M --growth-grad-threshold T --growth-select-fraction F --growth-stop-iter S --export-every N --export-path work/train/brush --export-name final.ply.tmp <dataset>`（不显式传 `--sh-degree`，用 OOOBrush 默认 SH3），参数对齐 OOOSplat 自动优化 `brushProfiles`；Windows 单 N 卡额外设 `CUBECL_WGPU_DEFAULT_DEVICE=DiscreteGpu(0)`、`DISABLE_LAYER_AMD_SWITCHABLE_GRAPHICS_1=1`，`RUST_LOG` 含 `cubecl_wgpu/burn_wgpu`。透明 RGBA 图直接由 Brush 按 alpha 读取，训练结束把 `final.ply.tmp` 复制到 `work/train/point_cloud/iteration_N/point_cloud.ply`。OOOBrush 无续训检查点，重跑即从零训练。

实测（树莓 90 张 RGBA 图，fast 档，迭代 2000）：抽帧/全对匹配/去畸变注册 90/90，`work/colmap/undistorted/images` 为 RGBA；OOOBrush profile fast（max-resolution 1600、max-splats 500000、增密 0.0022/0.11/7000）跑通，`out/splat.ply` 4.9 MB，任务 `done`。
黑神话悟空视频（IMG_7571.mov，1420 帧 / 47.33 s）实测：Quality v2 精确命中 284 帧（源帧号 0、3、10…），工作尺寸 1600×900，顺序匹配登记 284/284，OOOBrush profile fast 产出 38.3 MB，任务 `done`。

### 补拍训练（追加素材继续训练，原任务不动）

已完成的任务详情里点「补拍」：选一个新素材目录（照片 / 视频），系统新建一个独立的派生任务（名字 `<原名>-补拍`），原任务及其 `work/`、`out/` 完全不变。补拍支持三种策略（对应 OOOSplat 补拍条件）：

| 原模型情况 | 位姿解算 | 高斯训练 |
| --- | --- | --- |
| 原模型整体正常，补充细节（默认） | 增量注册：复用原数据库 + 原稀疏模型，只给新帧提特征、词袋跨新旧匹配，`mapper --input_path 原模型 --Mapper.fix_existing_frames 1` 固定旧位姿/内参，追加新帧到原坐标系 | 把原 `out/splat.ply` 冻结为 `init.ply` 热启动（仅 OOOBrush；2DGS 自动冷启动），按当前档位正常重训 |
| 结构正常但效果不满意 | 同上增量注册 | 从头训练高斯 |
| 明显变形或错位 | 全量重建（旧帧 + 补拍帧一起重跑 COLMAP） | 从头训练 |

细节：

- **抽帧**：旧帧硬链接/复制进新工程，补拍照片按 `sup01_img_00001` / 视频按 `sup01_vid01_<源帧号>` 追加；视频同样走 Quality v2 精确源帧索引、FFprobe、lanczos 工作尺寸；新素材带 alpha 时自动转 PNG 并补白 mask。
- **相机**：勾「同一台相机 / 同一拍摄设置」且原模型只有一个相机时，新帧提特征复用原 `existing_camera_id`；否则每张新图各自建相机。原模型多相机时自动回退各自建相机。
- **自动退路**：增量所需快照缺失、增量 mapper 失败或新拍图 0 张注册时，自动退回全量重建（清掉原高斯热启动）；日志会写明原因。补拍任务如果中途取消/失败，重跑保留已冻结快照，断点继续。
- **补拍目录** 目前每次追加一个目录；需要再加可对补拍任务再点一次补拍。
- 实测（树莓 90 张 RGBA 原任务 + 6 张补拍）：增量注册 96/96（新补拍 6/6），OOOBrush 载入原高斯 21,862 点、动态预算 376,468，任务 `done`，原任务未改。

> 与 OOOSplat 源码的已知差异：未接 OOOSplat 的注册率低自动桥接补帧（Bridge）、材质遮罩分段与 MoGe 几何辅助（其 Beta 默认关闭）；补拍已接增量重建 + 三档策略 + 原高斯初始化 + 全量回退，但不做 OOOSplat 补拍 V2 的多源/相机分组等扩展。其余图片/视频 → 位姿 → OOOBrush 主链路参数按源码对齐。

> OOOBrush 来自 `https://github.com/ooolabdev/OOOBrush`（Apache-2.0），用的是官方发布包里的 headless `brush-cli.exe`；
> 我们没改它的源码，只在 `pipeline.rs` 里按 OOOSplat 的参数调用。它靠 wgpu 跑在 Vulkan / D3D12 上，不需要编译 CUDA 扩展。

### 影像 + 点云（fused）路线

素材目录里同时有图片（或视频）和点云时，`material::scan` 会把任务判成 `fused`，出网格阶段改走
**点云 Poisson**（`engines/gauss/shim/mesh_from_cloud.py`），照片那条 TSDF 分支不走：

| 环节 | 照片 | 点云 |
| --- | --- | --- |
| 抽帧 / 位姿 / 训练 | 全走，位姿用 COLMAP | 不参与（没当位姿约束） |
| 出网格 | 不参与 | Poisson：降采样 → 去噪 → 法线定向 → 重建 → 裁低密度 → 平滑 → 搬顶点色 |
| 切片 | `tiler splats` | `tiler pcloud` 再切一套 |

分工就一句：**点云定几何，照片定外观**。`planner.rs` 里 `cloud_voxel` / `poisson_depth` 是三档参数
（快速 5 cm / 9，均衡 3 cm / 10，精细 1.5 cm / 11）。

读点云用的是 Open3D，所以格式边界很清楚：

| 扩展名 | 状态 |
| --- | --- |
| `ply` / `pcd` / `xyz` / `pts` | 能直接读，带 RGB 时网格自动带顶点色 |
| `las` / `laz` / `e57` | **读不了**。扫描阶段认得出、会触发 fused，但到出网格必失败，脚本会提示"请先转 ply" |

`pick_cloud` 的优先级是 `ply → pcd/xyz → 其他`；LAS 想直读要接 `me-core` 的 `las::parse`
（1.0~1.4、fmt 0/1/2/3/6/7/8 都支持），再落一份 ply，同时把局部原点偏移记进 `project.json`——
UTM 百万级坐标直接进 Poisson 会因 float32 精度崩掉。LAZ 是压缩流，得另外上 laz-perf。

还没做的三件（别当成已实现）：点云没有喂给 2DGS 当深度先验、mesh 没有影像纹理烘焙（只有顶点色）、
大坐标归零要手工。用户向的完整说明见操作手册第 12.8 节。

### 合并 tileset（高斯 + 网格）

`out/tiles/merged/tileset.json` 是可以直接丢进 Cesium 的那一个入口：

- root 上挂切片器给高斯 tileset 的那个 ECEF `transform`，网格瓦片因此和高斯同一个变换；
- 高斯那几个瓦片内联成 root 的第一个孩子（`../splat/data/*.glb`，保留 LOD 层次与 `REPLACE`）；
- 网格 `mesh.glb` 是第二个孩子，一整块当单瓦片（还没做八面体切片，大网格首屏重）。

网格坐标要跟高斯对上必须两步都做对，`out/tiles/merged/align.json` 记着实际用的平移：

1. `(x, y, z) → (x, -z, y)`，即绕 X 轴 -90°（行列式 +1，绕序不动），跟切片器一致；
2. 再整体平移 `shift`，取"两边瓦片 aabb 中心之差"。切片器写瓦片时会把点挪到它自己的原点，
   比较时必须都用瓦片**局部**坐标 —— 高斯瓦片根节点上的旋转矩阵已经被 tileset 的 root transform
   抵掉了，不能重复算一次（算错会正好差 90°）。

Open3D 的 TSDF 网格**不写法线**，导出 glb 前会按面积加权平均补一套顶点法线，
否则在 Cesium / three.js 里只能看到平光。

要点：

- 2DGS 存的是 **2D 高斯**（只有 `scale_0/1`），gotiler 会直接拒收，所以切片前先跑
  `engines/gauss/shim/splat_2d_to_3d.py` 补一个很薄的 `scale_2`，产物另存为 `out/splat_3d.ply`，
  原始 `point_cloud.ply` 不动。
- COLMAP 4.x 的 `image_undistorter` 把结果摊在 `undistorted/sparse` 下（没有 `0` 子目录），
  2DGS 只认 `sparse/0`，流水线里统一挪一层。
- 透明 PNG / 带 alpha 视频：COLMAP 只读 RGB 不看 alpha，透明区常藏着脏 RGB 会把位姿解崩（树莓 90 图只注册 2~3 张）。
  现按 OOOSplat：COLMAP 用黑底预乘 RGB + Mask（`--ImageReader.mask_path`，mask 文件命名 `<图片名>.png`）；去畸变后
  再分别去畸变原始 RGB 与 Mask，合成 RGBA 训练图，由各训练器的 alpha-mask loss 屏蔽背景。COLMAP 4.2.1 的
  `image_undistorter` 读 RGBA/灰度 PNG 会崩（0xC0000409），所以额外两遍先去畸变前统一转成 RGB PNG。
  普通不透明素材仍走 JPEG，无 alpha 时完全不启用 mask loss。
- FastGS 的多视图剪枝 `sampling_cameras` 改为 `min(10, 相机数)` 随机采样，不再假设至少有 10 个视角；
  训练失败会从子进程尾部提取真实异常行（OOM / Python traceback）写进阶段错误，而不是只给“显存不够”。
- 断点续跑按 `project.json` 的阶段状态走，已 done 的阶段直接复用；单阶段可 `↻` 重跑。
- 取消会 `taskkill /T /F` 杀整棵进程树，否则显存被占住，下次直接 OOM。
- `render.py` 不会自己建 `train/ours_<iter>/`，流水线在调用前先 `create_dir_all`，
  否则 Open3D 只打一句 `RPly: Unable to create file` 就假装存完了，最后报"没找到融合结果"。
- 子进程统一注入 `MPLBACKEND=Agg`：2DGS 的 `utils/general_utils.py` 用了 matplotlib 已删掉的
  `fig.canvas.tostring_rgb()`，且默认 Tk 后端在无界面环境里会崩。
- 训练 / 融合失败时会把子进程最后 60 行写进 `work/logs/<阶段>.log`，定位问题先看日志尾。

### 出网格的内存账（真实杆塔数据踩过的坑）

TSDF 的内存是按体素走的，**跟场景尺度强相关**。同一套参数换到真实数据上直接翻车：

| 体素 | 90 图 / 165 万高斯（场景半径 7.98 m） | 结果 |
| --- | --- | --- |
| 5 mm | 第 60 帧左右就吃到 44 GB，`MemoryError: bad allocation` | 爆（64 GB 机器） |
| 8 mm | 撑到 90% 仍在涨，整机可用内存只剩 0.8 GB | 危险 |
| 15 mm | 跑完约 1~2 分钟，峰值 20 GB 以内，产出 372 万顶点 / 700 万三角（183 MB） | 可用 |
| 30 mm | 几十秒跑完，7.6 GB，42 万顶点（18 MB） | 可用但偏糊 |

所以体素不再写死，改成 `adaptive_voxel()` 按高斯点云对角线折算（快速 1800 / 均衡 3000 /
精细 4200 米对角线给 1 米体素，并夹在档位底线与 4 cm / 2 cm / 1.2 cm 上限之间），
再叠一层保险：这一轮如果判到 OOM，就按 ×2、×3.5 自动放宽体素重试，日志里会写清第几次放宽。

配套的两条进程兜底（`runner.rs`）：

- **崩溃即收尸**：输出里出现 `MemoryError` / `bad allocation` / `Traceback` 时，给 20 秒让它把话说完
  就 `taskkill /T /F`。实测 Open3D 爆内存后进程会攥着 30 GB 不退，不主动收就把整机拖死。
- **卡死判据**：`Spec::idle_timeout`，出网格这一段设 20 分钟没有任何输出就判定卡死并终止。
- **退出清场**：`runner` 维护活着的引擎 pid 表，`RunEvent::Exit` 时统一杀干净
  （`runner::kill_all_live()`），否则关掉界面后 python 还在后台吃内存，下次开 app 直接撞 OOM。

## 中间视口：源码级集成 SuperSplat

中间视口不再使用自研 `src/viewer`，也不再通过 iframe 加载独立构建产物：SuperSplat v3.10.2 源码已搬进
`src/supersplat/`，由 `Viewport.vue` 通过 `src/supersplat-loader.mjs` 懒加载 `mountSuperSplat(host)` 直接挂到
`#ss-host` 容器，和宿主共用同一 Vue/Vite 构建与同一 DOM/WebGPU 上下文。`vite.config.ts` 对
`src/supersplat` 与 `@playcanvas/pcui` 的 CSS 加 `#app-container` 或 `.ss-menu-host` 作用域前缀（`vite.config.ts` 的 `scopeSuperSplatCss`），避免 `.panel` 等通用类污染宿主布局，同时保证移入顶栏的菜单仍沿用上游样式。
高斯和网格模型都作为 SuperSplat 场景元素加载：高斯走官方 import 链路，网格模型由 `MeshModel` 元素用
PlayCanvas `Mesh / MeshInstance` 绘制（不引入 three.js 等其它渲染引擎），两者共用同一相机、深度缓冲和场景管理器。
SuperSplat 源码 MIT 协议，见 `src/supersplat/LICENSE`。

### 改动点（`src/supersplat/` 内）

- `src/supersplat/host-bridge.ts`：同进程直接 API 桥接（非 postMessage）。
  - `registerHostBridge(events, scene)` 返回 `HostBridge`：`loadSplat`（ArrayBuffer 走官方 `import` 链路）、
    `loadMesh`（文件名 + MSPT 二进制构造 `MeshModel`）、`reset`（清场/回正相机/清场景名）、`setVisible`、`focus`、`meshFocus`；
    失败直接 throw 给 Vue 层展示错误卡片，不再跨窗口传状态。
  - 桥接句柄挂到 `window.__meshsplatBridge`，供调试/自动化检查 `splats/mesh/scene/editor/events`。
- `src/supersplat/main.ts` / `index.ts`：改为 `mountSuperSplat(container)`，不再自执行 `main`/替换 `document.body`，
  移除 URL 参数、iframe API、launchQueue；静态资源统一走绝对路径 `/supersplat/static/...`（locales、webp wasm、gsaf）。
- `src/supersplat/mesh-model.ts`：`MeshModel extends Element`（`ElementType.model`），挂到 `scene.contentRoot` / `worldLayer`。
  - 三角面分支：后端预览二进制 `flags bit1` 带 u32 三角面索引时，建 PlayCanvas `Mesh`（位置、u8 RGBA 顶点色、索引），
    自定义 WGSL 用屏幕空间导数算面法线做简单方向光；三角网格与高斯共享深度，能互相遮挡。
  - 无面数据时自动退回实例化公告板点云。
  - 实现 `worldBound` / `serialize`，参与场景包围盒、渲染刷新和场景管理器；支持显隐、改名、移除。
- `src/supersplat/ui/splat-list.ts`：场景管理器列表除高斯外也监听 `ElementType.model`，显示网格行（名称默认取产物文件名 `mesh.ply`），
  眼睛图标独立开关网格/高斯显隐，垃圾桶移除，双击改名。
- `src/supersplat/ui/editor.ts`：构造器接受宿主的 `container`；favicon/按钮 blur/contextmenu/手势/画布聚焦等监听全部挂在
  `appContainer.dom` 而不是 `document`，避免干扰宿主界面。
- `src/supersplat/shortcuts.ts`：新增 `shortcutsEditorActive`，全局快捷键（Delete/空格等）只在 `#ss-host` 内聚焦或最近点击事件位于
  `#ss-host` 时响应，防止在宿主任务列表里误删高斯。
- `src/supersplat/ui/menu.ts`：去掉点 logo 跳转 superspl.at 与折叠按钮（菜单已合并进宿主顶栏）；移除 SuperSplat 自带的「导出 / 重新导出 / 发布」菜单项与 `Ctrl+Shift+E` 导出快捷键；整个「帮助」菜单及其中内容（视频教程、用户指南、键盘快捷键、Discord、论坛、GitHub、报告问题、关于）一并移除。
- `src/supersplat/ui/editor.ts`：构造器接受宿主的 `container`；`#ss-menu-slot` 存在时把 `#menu` DOM 移进宿主顶栏 `.ss-menu-host`（否则兜底留在视口左上角），移除右下角 `SUPERSPLAT v3.x` 标签、SuperSplat 自带关于弹窗与快捷键帮助弹窗；favicon/按钮 blur/contextmenu/手势/画布聚焦等监听全部挂在
  `appContainer.dom` 而不是 `document`，避免干扰宿主界面。
- `src/supersplat/shortcuts.ts`：新增 `shortcutsEditorActive`，全局快捷键（Delete/空格等）只在 `#ss-host` 或合并后的 `#ss-menu-slot` 内聚焦或最近点击事件位于其中时响应，防止在宿主任务列表里误删高斯。
- `src/supersplat/ui/scss/style.scss` / `drop-overlay.scss`：全局样式（`*`、html/body 重置、滚动条、fixed 浮层）限定到 `#app-container`，
  宽度/高度 100%，浮层改 absolute，随宿主视口尺寸自适应。
- `src/supersplat/version.json`：版本号 3.10.2（替代 rollup 注入）。
- 28 个 TS 文件补了 type-only 导入/导出修饰符，以兼容 Vite/esbuild 的 `verbatimModuleSyntax` 跨文件类型擦除。

### 后端预览格式

`src-tauri/src/preview.rs` 的 MSPT v1 扩展：40 字节头（magic/version/count/flags/aabb[6]）
+ `count` 个 f32 xyz + 可选 u8 rgb；当 `flags & 2` 时尾部追加 `u32` 三角面索引（`mesh.indices`）。
坐标仍是后端 `(x, -z, y)`，`MeshModel` 里换到 SuperSplat 世界坐标 `(-x, -z, -y)`。

### 前端 Viewport.vue 行为

- 视口只挂载一次 SuperSplat（懒加载独立 chunk，`mountSuperSplat(host)`），切换任务不销毁整个编辑器，只调 `handle.reset()`
  清场后串行 `loadSplat → loadMesh`；按任务指纹 `id + splat + (出网格? mesh:'')` 触发，并用会话代数作废旧加载，
  快速连点切换任务不会串台（旧会话结果被丢弃，不会覆盖当前场景）。
- 顶栏合并：宿主工具条（`打开工程`、`导出`）与 SuperSplat 菜单（`文件 / 编辑 / 选择 / 渲染`）在同一行；SuperSplat 原悬浮顶栏、帮助菜单与右下角版本号已去掉。顶栏不再放「出网格」开关（出网格在建任务/任务配置里决定）；导出统一使用 MeshSplat 自己的导出菜单与逻辑（高斯 ply / 网格 ply / 网格 glb / 切片），SuperSplat 的导出、发布、关于入口已移除。
- 打开任务默认同时加载高斯和网格：先导高斯，勾选了出网格且有 `mesh` 时接着导网格模型；
  `previewPoints` 读盘进度映射到加载进度条 0–90%，进入 SuperSplat 导入阶段 92%→100%，期间显示加载进度遮罩。
- 视口不再放「高斯 / 网格 / 重新加载」浮动切换条，显隐统一交给 SuperSplat 的场景管理器；
  加载失败显示居中错误卡片（带重试，挂载失败时重置 host 后重新 boot），无产物显示空态提示。
- 改 `src/supersplat/` 源码后直接由 Vite dev / `pnpm build` 热更新和打包，无需再单独构建、复制 `public/supersplat/index.*`。
  类型检查分两套：`pnpm typecheck`（宿主 vue-tsc）与 `pnpm typecheck:supersplat`（`tsc -p src/supersplat/tsconfig.json --noEmit`）。

### 视口白屏怎么查

- 先看是否卡在加载 90% 之前：那是 Tauri `previewPoints` 读盘/生成 MSPT 失败，错误卡片会显示原因。
- 若加载完成但画面空：检查 WebView2 是否支持 WebGPU（SuperSplat 只走 WebGPU，不支持时控制台会报
  `navigator.gpu` 不存在或 device 创建失败）。无头/远程调试可用
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9243` 打开 CDP 看 console。
- 真实案例：出网格阶段 Open3D OOM 后 python 进程残留占 30 GB 内存，导致 WebView2 合成层整个白掉（不止 canvas）；
  修好 OOM 收尸（`runner::kill_all_live()`）后恢复。这类问题先查内存和残留进程，不是视口代码。
### 任务列表：删除与多任务切换

任务列表是「一个工程根目录下的所有任务」，不限制条数，点哪条就把哪条的高斯/网格读进视口，
详情栏、阶段、日志、产物一起跟着换 —— 同时看几个任务就是来回点，不需要先关掉上一个。

删除入口在**右侧列表的每条任务上**（鼠标移上去条目右端浮出 `删除`），点开两步确认：

- **默认只从列表里移除**，磁盘一个字节不动：把 `project.json` 的 `hidden` 置 `true`，
  列表按 `store.visibleTasks` 过滤掉。列表底部随后出现 `显示已删除 (N)`，点开后该项灰化 +
  删除线 + `已删除` 标签 + `恢复` 小按钮（`restore_task` 把 `hidden` 写回 `false`）。
- **勾上「同时删除本地文件」才真删**，这时弹窗里的工程目录路径变红、按钮文案变成
  `删除任务和文件`，确认后 `project::delete` 直接 `remove_dir_all` 整个 `<工程根>/<id>`；
  `project.json` 坏掉读不出来的半截目录也能删，不会把用户卡在一条废任务上。
- 两种方式都**不碰 `sourceDir` 原始素材目录**（弹窗里明写这条）。
- 已经在「显示已删除」里露出来的行，除了 `恢复` 还常驻一个 `删除` —— 那是彻底清盘的入口，
  点开时「同时删除本地文件」默认就勾上了（再藏一次没意义）。
- **正在跑的任务也能删**。删除按钮不再灰，点开弹窗顶部多一条橙色提示「会先停掉当前阶段」，
  按钮文案变 `停止并删除`。后端 `stop_before_delete` 做三件事：给 `state.running` 里的取消标志置位
  （`runner` 120 ms 内 `kill_tree` 把 python / COLMAP / ffmpeg 连同子进程一起收尸）→ **等流水线线程把自己
  从 `running` 表里摘掉**（最多 60 s，超时返回「任务还在收尾，过几秒再删一次」）→ 才开始删/藏。
  等这一步是必须的：线程收尾时还会写一遍 `project.json`，目录先删就会留下幽灵目录。
  已经跑完的阶段产物照常保留（不勾删文件时甚至还能 `恢复` 后从下一阶段续跑）。
- 前端 `store` 里有个 `purged` 集合：连文件删掉的 id 会被记住，迟到的 `task://update` 不会把这条任务
  又塞回列表。

## 实测（合成数据 24 张 1280×960，fast 档）

| 阶段 | 结果 | 耗时量级 |
| --- | --- | --- |
| 分析 / 抽帧 | 24 张直接复用，8.5 MB | 秒级 |
| 位姿解算 | 注册 24/24，每张 5000~6000 特征点 | 1~2 分钟 |
| 训练 | 15000 迭代，9.8 MB | 4~5 分钟（RTX 级 CUDA） |
| 出网格 | TSDF 融合 → `mesh.ply` 74 MB，146.8 万顶点 / 294 万三角 | 半分钟 |
| 切片 | 41865 个高斯 → 3 个 glb（1 级 LOD），388 ms；合并 tileset 里网格 glb 72.8 MB（含法线） | 十几秒 |
| 报告 | `out/report.md` | 瞬时 |

视口实测：高斯 41,918 点、网格 146.8 万点都稳在 60 fps；框选 70 万点（CPU 投影，一次几十毫秒）；
删 30.6 万点后存 `mesh-edited.ply` 61.6 MB，1,161,801 顶点 / 2,324,776 面，面索引全在范围内、
无退化面、文件长度与头声明逐字节吻合。

真实数据（`M3E-power-tower-90`，90 张 DJI 输电杆塔照片，1.16 GB）尚未跑。

## 当前进度

- [x] 工程骨架：Tauri 2 + Vue 3 + TS + pnpm workspace
- [x] 三栏界面（详情 / 视口 / 任务列表）+ 橙黑配色 + 顶栏进度线与引擎体检 chip
- [x] IPC：`app_info` / `probe_engines` / `list_tasks` / `scan_source` / `create_task` /
      `start_task` / `cancel_task` / `retry_from` / `read_log` / `delete_task` / `open_path` /
      `get_settings` / `set_projects_root` / `set_task_options` / `export_artifact`
- [x] 四个引擎本机落地：ffmpeg 9.1、COLMAP 4.2.1(CUDA)、2DGS(2D-GS + torch 2.1.2+cu121)、切片器(gotiler)
- [x] 素材扫描（图片/视频/点云，深度 6，跳过工作目录）+ 自动判定模式
- [x] 七阶段流水线 + 事件推送 + 取消 + 断点续跑 + 单阶段重跑
- [x] **全链路实测跑通**（合成 24 张）：位姿 24/24 → 15000 迭代 → 网格 74 MB → 高斯 tileset → 合并 tileset → 报告
- [x] 高斯 3D Tiles 切片（2D→3D 转换 + SPZ / `KHR_gaussian_splatting`）
- [x] 点云 3D Tiles 切片（`tiler pcloud --crs local`）
- [x] 工程目录可自选（`settings.json`，新建弹窗里改）
- [x] 出网格 / 切片可选，开关放在顶栏；不勾就跳过
- [x] 导出：高斯 ply / 网格 ply / 网格 glb / 切片（只高斯）/ 切片（高斯+网格合一）
- [x] 顶栏去掉标题文字（走系统窗口标题）+ 橘底白 `MS` 图标（`icons/` 四张 png + ico）
- [x] 顶栏按 `model-editor-rs` 重做：`.tbtn` / `.sep` / `.menu` 描述式下拉 / `.task-tag` / `.engines` 一行引擎状态
- [x] 视口接 three.js：轨道相机 + 底网格 + 点精灵，高斯 / 网格可切，取景归位
- [x] 点编辑：框选 / 圆形笔刷（Shift 加选、Alt 减选）/ 删除 / 撤销 / 恢复全部 / 存 ply（保留原始属性、面重映射）
- [x] 高斯按真泼溅渲染（2DGS / 3DGS 分支 + SH1~4 + 实例四边形 + 16 位桶排序 + 线性 HDR），不再是点
- [x] 视口两个源（高斯 / 网格）各自独立开关，可同时显示
- [ ] 点编辑目前只写到工程的 `out/edited/`，还没做「另存为」选目录
- [ ] 网格切片：gotiler 只支持点云和高斯，**网格 3D Tiles 还没做**（自研八叉树 + QEM + glb 打包，约 1~2 周）
- [ ] 引擎打包瘦身（`engines/gauss` 现 5.6 GB，按 engines/README.md 压到 3 GB 内）
- [ ] `pnpm tauri:build` NSIS 打包未验证

## 约定

- Tauri CLI 装在 devDependencies，用 `pnpm exec tauri`，别装全局。
- 引擎路径一律用绝对路径拼，不靠模块解析。
- 进度通过 event 推送，前端不轮询；命令行模式下退化成读 `project.json` 打 stdout。
- 界面文案中文、代码注释中文、标识符英文。

