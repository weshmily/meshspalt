param(
  [Parameter(Mandatory = $true)][string]$Dataset,
  [int]$Iterations = 10,
  [string]$Runtime = (Join-Path $PSScriptRoot '..\build\runtime\engines')
)
if (-not (Test-Path -LiteralPath (Join-Path $Dataset 'sparse\0\cameras.bin'))) {
  throw "Dataset 不像 COLMAP 去畸变数据集（缺少 sparse\0\cameras.bin）：$Dataset"
}
$ErrorActionPreference = 'Stop'
$python = Join-Path $Runtime 'gauss\env\python.exe'
$smoke = Join-Path $PSScriptRoot '..\build\work\smoke\training'
New-Item -ItemType Directory -Path $smoke -Force | Out-Null
$savedEnv = @{
  PATH = $env:PATH
  PYTHONNOUSERSITE = $env:PYTHONNOUSERSITE
  PYTHONUNBUFFERED = $env:PYTHONUNBUFFERED
  RUST_LOG = $env:RUST_LOG
}
try {
  $env:PYTHONNOUSERSITE = '1'
  $env:PYTHONUNBUFFERED = '1'
  $env:PATH = "$(Join-Path $Runtime 'gauss\env');$env:WINDIR\System32"

  # 1) 2DGS（出网格用）
  $app = Join-Path $Runtime 'gauss\2d-gaussian-splatting'
  $model = Join-Path $smoke '2d-gaussian-splatting'
  New-Item -ItemType Directory -Path $model -Force | Out-Null
  $log = Join-Path $smoke '2d-gaussian-splatting.log'
  Push-Location $app
  try {
    & $python -u train.py -s $Dataset -m $model --iterations $Iterations -r 4 --sh_degree 1 --test_iterations 1000 --save_iterations $Iterations --checkpoint_iterations $Iterations *> $log
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  Get-Content -LiteralPath $log -Tail 15
  if ($code -ne 0) { throw "2DGS training smoke failed with exit code $code; see $log" }
  $ply = Join-Path $model "point_cloud\iteration_$Iterations\point_cloud.ply"
  if (-not (Test-Path -LiteralPath $ply)) { throw "2DGS did not produce $ply" }
  $checkpoint = Join-Path $model "chkpnt$Iterations.pth"
  if (-not (Test-Path -LiteralPath $checkpoint)) { throw "2DGS did not produce $checkpoint" }
  Write-Output "TRAINING_OK 2dgs $((Get-Item -LiteralPath $ply).Length) bytes"

  # 2) OOOBrush（不出网格时的训练器，替代原 3DGS / FastGS）
  $brushExe = Join-Path $Runtime 'brush\brush-cli.exe'
  $brushOut = Join-Path $smoke 'brush'
  if (Test-Path -LiteralPath $brushOut) { Remove-Item -LiteralPath $brushOut -Recurse -Force }
  New-Item -ItemType Directory -Path $brushOut -Force | Out-Null
  $brushIters = [Math]::Max($Iterations, 50)
  $brushLog = Join-Path $smoke 'brush.log'
  $env:RUST_LOG = 'info,brush_cli=info,brush_process=info'
  & $brushExe --total-train-iters $brushIters --max-resolution 512 --refine-every 200 --sh-degree 1 --growth-stop-iter 15000 --export-every $brushIters --export-path $brushOut --export-name final.ply.tmp $Dataset *> $brushLog
  if ($LASTEXITCODE -ne 0) { throw "OOOBrush training smoke failed with exit code $LASTEXITCODE; see $brushLog" }
  $brushPly = Join-Path $brushOut 'final.ply.tmp'
  if (-not (Test-Path -LiteralPath $brushPly)) { throw "OOOBrush did not produce $brushPly" }
  Write-Output "TRAINING_OK brush $((Get-Item -LiteralPath $brushPly).Length) bytes"
  Write-Output 'ALL_TRAINERS_SMOKE_OK'
} finally {
  $env:PATH = $savedEnv.PATH
  $env:PYTHONNOUSERSITE = $savedEnv.PYTHONNOUSERSITE
  $env:PYTHONUNBUFFERED = $savedEnv.PYTHONUNBUFFERED
  $env:RUST_LOG = $savedEnv.RUST_LOG
}