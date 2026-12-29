# 开源许可与第三方组件说明

> 当前决定：本项目整体采用 **GNU Affero General Public License v3.0（AGPL-3.0）** 免费开源，许可证全文见仓库根目录 [`LICENSE`](../LICENSE)。`engines/` 第三方引擎不随源码仓库分发，依赖清单、安装路径与版本见 [`engines/README.md`](../engines/README.md)。
>
> 仍需注意：**2DGS 使用 Inria/MPII 非商用研究许可**，不能用于商业用途；如未来需要商业发行，须先获得授权或替换为可商用训练器。本文是工程盘点，不构成法律意见。

## 1. 许可结论

| 范围 | 当前状态 | 说明 |
| --- | --- | --- |
| 本仓库应用源码 | **AGPL-3.0** | 可免费使用、修改、分发；分发或提供网络服务时须按 AGPL-3.0 公开对应源码并保留许可声明 |
| `engines/` 第三方引擎 | 不随本仓库分发 | 由用户按 `engines/README.md` 自行准备，遵守各自许可证 |
| 随安装包分发引擎 | 需按组件逐项合规 | gotiler（AGPL-3.0）与 FFmpeg（GPLv3）需提供对应源码/构建脚本和许可；2DGS 仅限非商用研究/评估 |

## 2. 外部引擎许可证

| 组件 | 版本 | 许可证 | 合规要点 |
| --- | --- | --- | --- |
| FFmpeg / FFprobe | 9.1 essentials（gyan.dev） | GPLv3（该构建） | 分发二进制需附许可证、版权声明及对应源码/获取方式 |
| COLMAP | 4.2.1 CUDA | BSD-3-Clause | 保留 `engines/colmap/licenses/` 与版权声明 |
| CPython | 3.10.21 | PSF License | 保留 Python 许可证 |
| PyTorch / torchvision | 2.7.1+cu128 / 0.22.1+cu128 | BSD-3-Clause | 保留 `dist-info` 中的 LICENSE；CUDA 运行库另受 NVIDIA EULA 约束 |
| 2DGS | 官方 2D-GS + CUDA 扩展 | Inria/MPII 非商用研究许可 | 仅允许非商业研究/评估；再分发须附完整 `LICENSE.md`；商用需联系 Inria 授权或替换 |
| OOOBrush (`brush-cli`) | 1.0.0（OOOBrush v1.3.0 headless） | Apache-2.0 | 保留 `engines/brush/LICENSE`、`BUILDINFO.json`、`SHA256SUMS` |
| gotiler | 3.2.0 | AGPL-3.0 | 与项目整体 AGPL-3.0 一致；分发时需提供对应源码并保留 `THIRD-PARTY-LICENSES.md` |
| 7-Zip 工具 | 26.04 | LGPL-2.1+ | 仅打包/安装过程使用，附许可证 |

## 3. 前端与框架依赖

| 组件 | 许可证 | 备注 |
| --- | --- | --- |
| SuperSplat v3.10.2（`src/supersplat/`） | MIT | 保留 `src/supersplat/LICENSE`、`UPSTREAM.md` 并在第三方声明中标注修改 |
| PlayCanvas Engine / PCUI / splat-transform | MIT | 保留版权声明 |
| Vue / Pinia / Vite / TypeScript / vue-tsc | MIT / Apache-2.0 | 常规前端依赖 |
| Tauri 2 及官方插件 | Apache-2.0 OR MIT | 常规桌面框架 |
| mediabunny | MPL-2.0 | 保留声明；修改其文件需公开对应文件 |
| i18next 系列 | MIT | — |
| ~~three / @types/three~~ | MIT | 当前源码已无引用，已从 `package.json` 和锁文件移除 |
| Rust crates | MIT / Apache-2.0 / BSD | 发布时可用 `cargo-about` 生成清单 |

## 4. 分发安装包时的义务

1. 随发布提供根 `LICENSE`（AGPL-3.0）和完整第三方声明（版本、许可证、上游链接、修改说明）。
2. 提供 gotiler、FFmpeg 等 AGPL/GPL 组件的对应源码或可获取源码的明确方式，并保留上游 LICENSE/THIRD-PARTY 文件。
3. 保留 Python 包的 `*.dist-info`、COLMAP 的 `licenses/`、NVIDIA CUDA 许可声明，不要裁掉。
4. 2DGS 仅可用于非商业研究和评估；商业发行前须取得 Inria 授权或替换。
5. 应用界面需提供开源许可与源码获取入口（AGPL 合规建议）。

## 5. 未完成项

- [ ] 增加 `THIRD_PARTY_NOTICES.md`，汇总全部组件版本、许可证和源码链接。
- [ ] 安装包内保留并展示第三方许可，提供源码获取方式。
- [ ] 统一版本号（`package.json` 0.1.0 与 `tauri.conf.json` 0.2.0 不一致）。
- [ ] 拆分超长文件：`pipeline.rs`、`main.rs`、`style.css`，参见 `docs/CODE_STYLE.md`。
- [ ] 若将来商业发行：联系 Inria 获取 2DGS 授权并评估 FFmpeg/运行库分发方案。