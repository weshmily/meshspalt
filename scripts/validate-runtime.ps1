param(
  [switch]$IncludeColmapSmoke,
  [string]$ColmapImagesDir = '',
  [string]$Runtime = (Join-Path $PSScriptRoot '..\build\runtime\engines')
)
$ErrorActionPreference = 'Stop'
$required = @(
  'ffmpeg\bin\ffmpeg.exe', 'ffmpeg\bin\ffprobe.exe',
  'colmap\bin\colmap.exe', 'colmap\lib\colmap\vocab_tree_faiss_flickr100K_words256K.bin', 'tiler\tiler.exe',
  'gauss\env\python.exe',
  'gauss\2d-gaussian-splatting\train.py',
  'brush\brush-cli.exe',
  'gauss\shim\splat_2d_to_3d.py'
)
foreach ($rel in $required) {
  if (-not (Test-Path -LiteralPath (Join-Path $Runtime $rel))) { throw "Missing runtime file: $rel" }
}
$python = Join-Path $Runtime 'gauss\env\python.exe'
# 脚本可能被 build-installer.ps1 以 & 方式在同一进程内调用，改 PATH 必须在结束时还原，
# 否则调用方进程里的 pnpm / node 等命令会找不到。
$savedEnv = @{
  PATH = $env:PATH
  QT_PLUGIN_PATH = $env:QT_PLUGIN_PATH
  PYTHONNOUSERSITE = $env:PYTHONNOUSERSITE
  PYTHONDONTWRITEBYTECODE = $env:PYTHONDONTWRITEBYTECODE
}
try {
  $env:PYTHONNOUSERSITE = '1'
  $env:PYTHONDONTWRITEBYTECODE = '1'
  $env:PATH = "$(Join-Path $Runtime 'gauss\env');$(Join-Path $Runtime 'colmap\bin');$env:WINDIR\System32"
  $env:QT_PLUGIN_PATH = Join-Path $Runtime 'colmap\plugins'
  $code = @'
import json, os, sys, torch
print(json.dumps({
  'python': sys.version,
  'executable': sys.executable,
  'base_prefix': sys.base_prefix,
  'torch': torch.__version__,
  'cuda_runtime': torch.version.cuda,
  'arch_list': torch.cuda.get_arch_list(),
  'cuda_available': torch.cuda.is_available(),
  'gpu': torch.cuda.get_device_name(0) if torch.cuda.is_available() else None,
  'capability': torch.cuda.get_device_capability(0) if torch.cuda.is_available() else None,
}, ensure_ascii=False))
assert torch.__version__.startswith('2.7.1+cu128'), torch.__version__
assert torch.version.cuda == '12.8', torch.version.cuda
assert torch.cuda.is_available(), 'CUDA is not available'
x = torch.randn((512, 512), device='cuda')
v = float((x @ x).sum().cpu())
assert v == v, 'CUDA matmul returned NaN'
import simple_knn._C, diff_surfel_rasterization, fused_ssim
import cv2, open3d, skimage, trimesh, matplotlib, mediapy, plyfile, torchvision
from torch.utils.tensorboard import SummaryWriter
print('PYTHON_AND_CUDA_IMPORTS_OK')
'@
  & $python -c $code
  if ($LASTEXITCODE -ne 0) { throw 'Python/CUDA runtime validation failed' }
  & (Join-Path $Runtime 'ffmpeg\bin\ffmpeg.exe') -hide_banner -version | Select-Object -First 1
  & (Join-Path $Runtime 'ffmpeg\bin\ffprobe.exe') -hide_banner -version | Select-Object -First 1
  & (Join-Path $Runtime 'colmap\bin\colmap.exe') --version
  & (Join-Path $Runtime 'tiler\tiler.exe') version
  & (Join-Path $Runtime 'brush\brush-cli.exe') --version | Select-Object -First 1
  if ($LASTEXITCODE -ne 0) { throw 'Native engine version validation failed' }

  if ($IncludeColmapSmoke) {
    $smoke = Join-Path $PSScriptRoot '..\build\work\smoke\colmap-final'
    $imgDir = Join-Path $smoke 'images'
    New-Item -ItemType Directory -Path $imgDir -Force | Out-Null
    Get-ChildItem -LiteralPath $imgDir -File -ErrorAction SilentlyContinue | Remove-Item -Force
    $a = Join-Path $imgDir 'a.jpg'
    $b = Join-Path $imgDir 'b.jpg'
    if ($ColmapImagesDir) {
      $srcA = Join-Path $ColmapImagesDir 'img_00001.jpg'
      $srcB = Join-Path $ColmapImagesDir 'img_00002.jpg'
      if (-not (Test-Path -LiteralPath $srcA) -or -not (Test-Path -LiteralPath $srcB)) {
        throw "ColmapImagesDir 里需要 img_00001.jpg 和 img_00002.jpg：$ColmapImagesDir"
      }
      Copy-Item -LiteralPath $srcA -Destination $a -Force
      Copy-Item -LiteralPath $srcB -Destination $b -Force
    } else {
      # 默认不依赖个人本机素材：用运行包自带 ffmpeg 生成两张有纹理的测试图
      $ffmpeg = Join-Path $Runtime 'ffmpeg\bin\ffmpeg.exe'
      & $ffmpeg -y -loglevel error -f lavfi -i 'testsrc2=size=640x480:rate=1' -frames:v 1 -q:v 2 $a
      if ($LASTEXITCODE -ne 0) { throw 'Failed to generate COLMAP smoke image A' }
      & $ffmpeg -y -loglevel error -f lavfi -i 'testsrc2=size=640x480:rate=1' -vf 'hue=h=25,noise=alls=12:allf=t' -frames:v 1 -q:v 2 $b
      if ($LASTEXITCODE -ne 0) { throw 'Failed to generate COLMAP smoke image B' }
    }
    $db = Join-Path $smoke 'test.db'
    Remove-Item -LiteralPath $db -Force -ErrorAction SilentlyContinue
    & (Join-Path $Runtime 'colmap\bin\colmap.exe') feature_extractor --database_path $db --image_path $imgDir --ImageReader.single_camera 1 --FeatureExtraction.use_gpu 1 --SiftExtraction.max_num_features 256
    if ($LASTEXITCODE -ne 0) { throw 'COLMAP GPU feature extraction failed' }
    & $python -c "import sqlite3; c=sqlite3.connect(r'$db'); n=c.execute('select count(*) from images').fetchone()[0]; f=c.execute('select sum(rows) from keypoints').fetchone()[0]; print('COLMAP_FEATURES',n,f); assert n==2 and f and f>0"
    if ($LASTEXITCODE -ne 0) { throw 'COLMAP feature count validation failed' }
  }
  Write-Output 'RUNTIME_VALIDATION_OK'
} finally {
  $env:PATH = $savedEnv.PATH
  $env:QT_PLUGIN_PATH = $savedEnv.QT_PLUGIN_PATH
  $env:PYTHONNOUSERSITE = $savedEnv.PYTHONNOUSERSITE
  $env:PYTHONDONTWRITEBYTECODE = $savedEnv.PYTHONDONTWRITEBYTECODE
}