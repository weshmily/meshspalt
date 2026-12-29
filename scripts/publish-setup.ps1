# 把 `pnpm tauri:build` 刚产出的 NSIS 安装包，统一发布到仓库根目录的 `release\`。
# 全仓库只有这一个交付目录：release\MeshSplat-<版本>-win-x64-setup.exe（+ .sha256）。
# （src-tauri\target\ 是 Cargo 的编译缓存，bundle\nsis\ 里的原始产物只作中间文件。）
param(
  [string]$BundleDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$conf = Get-Content (Join-Path $root 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json
$ver = $conf.version
if (-not $BundleDir) { $BundleDir = Join-Path $root 'src-tauri\target\release\bundle\nsis' }
$setup = Get-ChildItem -LiteralPath $BundleDir -File -Filter '*setup.exe' -ErrorAction SilentlyContinue |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $setup) { throw "没有找到 NSIS 安装包：$BundleDir（先确认 tauri.conf.json 的 bundle.active=true 且 targets 含 nsis）" }
$outDir = Join-Path $root 'release'
New-Item -ItemType Directory -Path $outDir -Force | Out-Null
$target = Join-Path $outDir "MeshSplat-$ver-win-x64-setup.exe"
Copy-Item -LiteralPath $setup.FullName -Destination $target -Force
$hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
$hash | Set-Content -LiteralPath "$target.sha256" -Encoding ascii
Write-Host ("已发布: {0}  ({1} MB)  SHA256={2}" -f $target, [math]::Round((Get-Item -LiteralPath $target).Length / 1MB, 1), $hash)