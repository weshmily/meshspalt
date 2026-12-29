<#
  把仓库根 engines/ 精简拷贝到目标目录（打包用）。

  为什么需要精简：engines 原样 6.5 GB，其中约 1.3 GB 是运行期用不到的东西 ——
  *.lib / *.pdb（编译期）、torch/include（编译扩展的头文件）、torch/testing、
  __pycache__、gauss/cuda（私有 CUDA 工具链，只有重编 CUDA 扩展才用）。

  注意：拷出来的这套**不能**再用来重编 CUDA 扩展（缺 cuda + 头文件 + .lib），
  重编请用仓库里原始的 engines/。

  用法：
    pwsh -File scripts/stage-engines.ps1 -Dest E:\tmp\engines
    pwsh -File scripts/stage-engines.ps1 -Dest E:\tmp\engines -KeepCuda   # 连 CUDA 工具链一起拷
#>
param(
  [Parameter(Mandatory = $true)][string]$Dest,
  [switch]$KeepCuda,
  [switch]$Quiet
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root 'engines'
if (-not (Test-Path $src)) { throw "找不到 $src" }

function Size($path) {
  if (-not (Test-Path $path)) { return 0 }
  (Get-ChildItem $path -Recurse -File -ErrorAction SilentlyContinue |
    Measure-Object Length -Sum).Sum
}

$rc = Join-Path $env:SystemRoot 'System32\robocopy.exe'
$common = @('/E', '/NFL', '/NDL', '/NJH', '/NJS', '/R:1', '/W:1')

function Sync($sub) {
  $from = Join-Path $src $sub
  if (-not (Test-Path $from)) { Write-Host "跳过 $sub（不存在）" -ForegroundColor DarkGray; return }
  $to = Join-Path $Dest $sub
  $args = @($from, $to) + $common + $script:extra[$sub]
  & $rc @args | Out-Null
  if ($LASTEXITCODE -ge 8) { throw "robocopy $sub 失败（$LASTEXITCODE）" }
}

$gauss = Join-Path $src 'gauss'
$torch = Join-Path $gauss 'env\Lib\site-packages\torch'
$skipCuda = @()
if (-not $KeepCuda) { $skipCuda = @((Join-Path $gauss 'cuda')) }

# 每个引擎各自的排除项：裸名字（__pycache__）匹配任意层，绝对路径只排那一处
$gaussXd = @(
  '__pycache__', '.git',
  (Join-Path $torch 'include'),
  (Join-Path $torch 'testing')
) + $skipCuda

$script:extra = @{
  'ffmpeg' = @('/XD', '__pycache__', '/XF', '*.pdb')
  'colmap' = @('/XD', '__pycache__', '/XF', '*.pdb', '*_test.exe')
  'brush'  = @('/XF', '*.pdb')
  'tiler'  = @('/XD', '__pycache__', '/XF', '*.pdb')
  'gauss'  = (@('/XD') + $gaussXd + @('/XF', '*.lib', '*.pdb', '*.pyc', '*.exp', '*.iobj', '*.ipdb'))
}

$before = Size $src
if (Test-Path $Dest) {
  if (-not $Quiet) { Write-Host "清空旧目录 $Dest" -ForegroundColor DarkYellow }
  Remove-Item $Dest -Recurse -Force
}
New-Item -ItemType Directory -Path $Dest -Force | Out-Null

foreach ($e in 'ffmpeg', 'colmap', 'gauss', 'brush', 'tiler') { Sync $e }
Copy-Item (Join-Path $src 'README.md') (Join-Path $Dest 'README.md') -ErrorAction SilentlyContinue

$after = Size $Dest
if (-not $Quiet) {
  Write-Host ''
  Write-Host ("源 engines  {0,8:N0} MB" -f ($before / 1MB)) -ForegroundColor DarkGray
  Write-Host ("打包副本    {0,8:N0} MB  （省 {1:N0} MB）" -f ($after / 1MB), (($before - $after) / 1MB)) -ForegroundColor Green
  Write-Host "→ $Dest"
  if (-not $KeepCuda) { Write-Host '注：这份副本不含 gauss\cuda，不能用来重编 CUDA 扩展。' -ForegroundColor DarkGray }
}
