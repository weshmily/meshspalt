param(
  [Parameter(Mandatory = $true)][string]$Dataset,
  [int]$Iterations = 1500,
  [string]$Runtime = (Join-Path $PSScriptRoot '..\build\runtime\engines')
)
if (-not (Test-Path -LiteralPath (Join-Path $Dataset 'sparse\0\cameras.bin'))) {
  throw "Dataset 不像 COLMAP 去畸变数据集（缺少 sparse\0\cameras.bin）：$Dataset"
}
# 冒烟：2DGS 训练（够多迭代让 TSDF 出非空网格）→ render.py 出网格 + 后处理 → 2D→3D shim → tiler 切片。
# 故意放在中文路径下跑，覆盖 Open3D 在中文路径写 PLY 的场景。
$ErrorActionPreference = 'Stop'
$python = Join-Path $Runtime 'gauss\env\python.exe'
$app = Join-Path $Runtime 'gauss\2d-gaussian-splatting'
$model = Join-Path $PSScriptRoot '..\build\work\smoke\mesh\model'
New-Item -ItemType Directory -Path $model -Force | Out-Null
$ply = Join-Path $model "point_cloud\iteration_$Iterations\point_cloud.ply"
$savedEnv = @{
  PATH = $env:PATH
  PYTHONNOUSERSITE = $env:PYTHONNOUSERSITE
  PYTHONUNBUFFERED = $env:PYTHONUNBUFFERED
}
try {
  $env:PYTHONNOUSERSITE = '1'
  $env:PYTHONUNBUFFERED = '1'
  $env:PATH = "$(Join-Path $Runtime 'gauss\env');$env:WINDIR\System32"

  $trainLog = Join-Path $PSScriptRoot '..\build\work\smoke\mesh\train.log'
  if (-not (Test-Path -LiteralPath $ply)) {
    Push-Location $app
    try {
      & $python -u train.py -s $Dataset -m $model --iterations $Iterations -r 4 --sh_degree 1 --test_iterations 10000 --save_iterations $Iterations --checkpoint_iterations $Iterations *> $trainLog
      $code = $LASTEXITCODE
    } finally { Pop-Location }
    if ($code -ne 0 -or -not (Test-Path -LiteralPath $ply)) {
      Get-Content -LiteralPath $trainLog -Tail 20
      throw "2DGS mesh smoke training failed; see $trainLog"
    }
  }
  Write-Output "MESH_TRAIN_OK $((Get-Item -LiteralPath $ply).Length) bytes"

  $meshLog = Join-Path $PSScriptRoot '..\build\work\smoke\mesh\render.log'
  Push-Location $app
  try {
    & $python -u render.py -m $model -s $Dataset --iteration $Iterations --skip_test --depth_ratio 0 --voxel_size 0.05 --sdf_trunc 0.2 --depth_trunc 5 *> $meshLog
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  Get-Content -LiteralPath $meshLog -Tail 12
  if ($code -ne 0) { throw "2DGS TSDF smoke failed; see $meshLog" }
  $mesh = Join-Path $model "train\ours_$Iterations\fuse_post.ply"
  if (-not (Test-Path -LiteralPath $mesh)) { throw "TSDF did not produce $mesh" }
  Write-Output "TSDF_OK $((Get-Item -LiteralPath $mesh).Length) bytes"

  $shimOut = Join-Path $PSScriptRoot '..\build\work\smoke\mesh\splat_3d.ply'
  Push-Location (Join-Path $Runtime 'gauss')
  try { & $python -u (Join-Path $Runtime 'gauss\shim\splat_2d_to_3d.py') --in $ply --out $shimOut } finally { Pop-Location }
  if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $shimOut)) { throw '2D to 3D splat shim failed' }
  Write-Output "SHIM_OK $((Get-Item -LiteralPath $shimOut).Length) bytes"

  $tiles = Join-Path $PSScriptRoot '..\build\work\smoke\mesh\tiles'
  if (Test-Path -LiteralPath $tiles) { Remove-Item -LiteralPath $tiles -Recurse -Force }
  New-Item -ItemType Directory -Path $tiles -Force | Out-Null
  & (Join-Path $Runtime 'tiler\tiler.exe') splats $shimOut -o $tiles --splats-per-tile 10000 --max-sh-degree 1 --input-up-axis -y --no-preview --plain
  if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $tiles 'tileset.json'))) { throw 'Splat tiling smoke failed' }
  Write-Output 'MESH_AND_TILES_SMOKE_OK'
} finally {
  $env:PATH = $savedEnv.PATH
  $env:PYTHONNOUSERSITE = $savedEnv.PYTHONNOUSERSITE
  $env:PYTHONUNBUFFERED = $savedEnv.PYTHONUNBUFFERED
}