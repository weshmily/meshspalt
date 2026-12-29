param(
  [switch]$SkipRuntimeValidation,
  [switch]$IncludeTrainingSmoke,
  [string]$Dataset = ''
)
# 若勾选 -IncludeTrainingSmoke，必须显式传入冒烟用的 COLMAP 数据集目录（images/ + sparse/0/）
if ($IncludeTrainingSmoke -and -not $Dataset) {
  throw '使用 -IncludeTrainingSmoke 时必须提供 -Dataset <COLMAP 去畸变数据集目录>'
}
# 一键构建 Tauri 原生 NSIS 安装包（单个 setup.exe）：
#   1) prune-runtime.ps1      build\work\engines -> build\runtime\engines（精简）
#   2) validate-runtime.ps1   独立 Python / CUDA / 训练器 import / ffmpeg / COLMAP GPU / tiler
#   3) 可选 -IncludeTrainingSmoke：三个训练器 10 迭代 + 2DGS TSDF + shim + tiler 切片
#   4) pack-engines.ps1       build\runtime\engines -> build\dist\engines.7z（~1.7 GB，已有且最新则跳过）
#   5) pnpm tauri build       Tauri 官方 bundle（NSIS）：exe + engines.7z + 7zr.exe
#                             -> src-tauri\target\release\bundle\nsis\MeshSplat_0.2.0_x64-setup.exe
#   6) publish-setup.ps1      把产物发布到仓库根目录 release\MeshSplat-0.2.0-win-x64-setup.exe 并写 .sha256
# 全仓库唯一的交付目录是 <仓库根>\release\；src-tauri\target\release 只是 Cargo 的编译目录，不用管。
# 为什么要预压缩：NSIS 压缩数据有 2 GB 上限，直接塞 4.65 GB 运行时会在 makensis 撞限；
# engines.7z 预压到 ~1.7 GB 后由 NSIS 以 compression=none 装进安装包，
# 安装时由 windows\hooks.nsh 的 POSTINSTALL 钩子用包内 7zr.exe 解压到 $INSTDIR\engines。
# 工具：7-Zip 26.04 的 7zr.exe（解压）与 x64 7za.exe（压缩）放在 build\work\tools（见 docs\PACKAGING.md）。
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
# 先把 pnpm 解析成绝对路径：子脚本会临时改 $env:PATH，不能依赖后续再查 PATH
$pnpmCommand = Get-Command pnpm.cmd -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $pnpmCommand) { $pnpmCommand = Get-Command pnpm -ErrorAction SilentlyContinue | Select-Object -First 1 }
if (-not $pnpmCommand) { throw '找不到 pnpm，请先安装 Node.js 并确保 pnpm 在 PATH 中' }
$pnpm = $pnpmCommand.Source
& (Join-Path $PSScriptRoot 'prune-runtime.ps1') -Repo $repo
if ($LASTEXITCODE -ne 0) { throw 'Runtime pruning failed' }
if (-not $SkipRuntimeValidation) {
  & (Join-Path $PSScriptRoot 'validate-runtime.ps1') -IncludeColmapSmoke
  if ($LASTEXITCODE -ne 0) { throw 'Runtime validation failed' }
}
if ($IncludeTrainingSmoke) {
  & (Join-Path $PSScriptRoot 'train-smoke.ps1') -Dataset $Dataset
  if ($LASTEXITCODE -ne 0) { throw 'Training smoke failed' }
  & (Join-Path $PSScriptRoot 'mesh-tiles-smoke.ps1') -Dataset $Dataset
  if ($LASTEXITCODE -ne 0) { throw 'Mesh/tiles smoke failed' }
}
& (Join-Path $PSScriptRoot 'pack-engines.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Engine packing failed' }

Push-Location $repo
try { & $pnpm tauri build } finally { Pop-Location }
if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS build failed' }
& (Join-Path $PSScriptRoot 'publish-setup.ps1')
if ($LASTEXITCODE -ne 0) { throw 'Publishing NSIS installer failed' }