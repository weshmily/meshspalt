param(
  [string]$Runtime = '',
  [string]$OutDir = '',
  [switch]$Force
)
$build = Join-Path $PSScriptRoot '..\build'
if (-not $Runtime) { $Runtime = Join-Path $build 'runtime\engines' }
if (-not $OutDir) { $OutDir = Join-Path $build 'dist' }
# 把裁剪好的 build\runtime\engines 预先压成 engines.7z + 7zr.exe，放到 build\dist\，
# 供 tauri.conf.json 的 bundle.resources 打进 NSIS 安装包（Tauri 原生安装器）。
# 为什么要预压缩：NSIS 安装包压缩数据有 2 GB 硬上限，直接让 NSIS 压缩 4.65 GB 运行时
# 会撞上限（makensis 报 error mmapping file ... is out of range）；预压成 ~1.7 GB 的
# engines.7z 后，NSIS 用 compression=none 装它（不再二次压缩），总大小 ~1.76 GB < 2 GB。
# 7za.exe（x64，打包用）与 7zr.exe（x86，安装包内解压用）都来自 7-Zip 26.04：
#   7zr.exe  : https://www.7-zip.org/a/7zr.exe
#   x64 7za  : https://www.7-zip.org/a/7z2604-extra.7z（解出的 x64\7za.exe）
$ErrorActionPreference = 'Stop'
$tools = Join-Path $build 'work\tools'
$packer = Join-Path $tools '7zextra\x64\7za.exe'
$extractor = Join-Path $tools '7zr.exe'
foreach ($f in @($packer, $extractor)) {
  if (-not (Test-Path -LiteralPath $f)) { throw "缺少 7-Zip 工具：$f（见 docs\PACKAGING.md）" }
}
if (-not (Test-Path -LiteralPath (Join-Path $Runtime 'gauss\env\python.exe'))) { throw "runtime 不完整：$Runtime" }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$out = Join-Path $OutDir 'engines.7z'
$stamp = Join-Path $build 'runtime\manifest.json'
if ((Test-Path -LiteralPath $out) -and -not $Force -and (Test-Path -LiteralPath $stamp)) {
  if ((Get-Item -LiteralPath $out).LastWriteTime -ge (Get-Item -LiteralPath $stamp).LastWriteTime) {
    Copy-Item -LiteralPath $extractor -Destination (Join-Path $OutDir '7zr.exe') -Force
    "engines.7z 已是最新（$([math]::Round((Get-Item -LiteralPath $out).Length/1MB,1)) MB），跳过压缩"
    exit 0
  }
}
if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Force }
$sw = [Diagnostics.Stopwatch]::StartNew()
Push-Location (Split-Path -Parent $Runtime)
try {
  # -mx=9 + 64m 字典 + solid：4.65 GB → 约 1.7 GB；-mmt=16 多线程，约几分钟
  & $packer a -t7z $out 'engines' '-m0=lzma2:d=64m:fb=273' -mx=9 -ms=on -mmt=16 -bso0 -bsp0 -y
  $code = $LASTEXITCODE
} finally { Pop-Location }
if ($code -ne 0) { throw "7za 压缩失败（退出码 $code）" }
Copy-Item -LiteralPath $extractor -Destination (Join-Path $OutDir '7zr.exe') -Force
$size = (Get-Item -LiteralPath $out).Length
[pscustomobject]@{ Archive = $out; SizeMB = [math]::Round($size / 1MB, 1); Seconds = [math]::Round($sw.Elapsed.TotalSeconds) }