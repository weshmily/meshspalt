param(
  [string]$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
)
$ErrorActionPreference = 'Stop'
$build = Join-Path $PSScriptRoot '..\build'
$src = Join-Path $build 'work\engines'
$dst = Join-Path $build 'runtime\engines'
if (-not (Test-Path -LiteralPath $src)) { throw "Missing staging engines: $src" }
if (Test-Path -LiteralPath $dst) { Remove-Item -LiteralPath $dst -Recurse -Force }
New-Item -ItemType Directory -Path $dst -Force | Out-Null

function Copy-Tree([string]$From, [string]$To, [string[]]$ExcludeDirs = @(), [string[]]$ExcludeFiles = @()) {
  New-Item -ItemType Directory -Path $To -Force | Out-Null
  $params = @($From, $To, '/E', '/R:1', '/W:1', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')
  if ($ExcludeDirs.Count) { $params += @('/XD') + $ExcludeDirs }
  if ($ExcludeFiles.Count) { $params += @('/XF') + $ExcludeFiles }
  & robocopy @params | Out-Null
  if ($LASTEXITCODE -gt 7) { throw "robocopy failed ($LASTEXITCODE): $From" }
}

Copy-Tree (Join-Path $src 'colmap') (Join-Path $dst 'colmap') -ExcludeFiles @('RUN_TESTS.bat', 'onnxruntime_providers_cuda.dll', 'onnxruntime_providers_cuda.dll.off')
New-Item -ItemType Directory -Path (Join-Path $dst 'ffmpeg\bin') -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $src 'ffmpeg\bin\ffmpeg.exe') -Destination (Join-Path $dst 'ffmpeg\bin\ffmpeg.exe')
Copy-Item -LiteralPath (Join-Path $src 'ffmpeg\bin\ffprobe.exe') -Destination (Join-Path $dst 'ffmpeg\bin\ffprobe.exe')
Copy-Tree (Join-Path $src 'tiler') (Join-Path $dst 'tiler')
# OOOBrush（headless brush-cli.exe）：不出网格时的训练器，替代原 3DGS / FastGS
$brushSrc = Join-Path $src 'brush'
if (Test-Path -LiteralPath (Join-Path $brushSrc 'brush-cli.exe')) {
  New-Item -ItemType Directory -Path (Join-Path $dst 'brush') -Force | Out-Null
  Copy-Item -LiteralPath (Join-Path $brushSrc 'brush-cli.exe') -Destination (Join-Path $dst 'brush\brush-cli.exe')
  foreach ($f in @('LICENSE', 'BUILDINFO.json', 'SHA256SUMS')) {
    $p = Join-Path $brushSrc $f
    if (Test-Path -LiteralPath $p) { Copy-Item -LiteralPath $p -Destination (Join-Path $dst "brush\$f") }
  }
} else {
  throw "Missing OOOBrush CLI: $brushSrc\brush-cli.exe"
}

function Copy-VCRuntime([string]$Target) {
  foreach ($name in @('msvcp140.dll', 'msvcp140_1.dll', 'msvcp140_2.dll', 'msvcp140_atomic_wait.dll', 'vcomp140.dll', 'concrt140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'vcruntime140_threads.dll')) {
    $file = Join-Path "$env:WINDIR\System32" $name
    if (Test-Path -LiteralPath $file) { Copy-Item -LiteralPath $file -Destination (Join-Path $Target $name) }
  }
}
Copy-VCRuntime (Join-Path $dst 'colmap\bin')

$base = 'py\cpython-3.10.21-windows-x86_64-none'
$envDst = Join-Path $dst 'gauss\env'
# 最终包使用普通独立 Python，不用 venv，避免 pyvenv.cfg 指向开发机绝对路径。
Copy-Tree (Join-Path $src "gauss\$base") $envDst -ExcludeDirs @('include', 'libs', 'tcl', 'Scripts', 'ensurepip', 'idlelib', 'turtledemo', 'test', 'tests', '__pycache__')
Copy-VCRuntime $envDst
foreach ($app in @('2d-gaussian-splatting')) {
  Copy-Tree (Join-Path $src "gauss\$app") (Join-Path $dst "gauss\$app") `
    -ExcludeDirs @('.git', 'assets', 'submodules', 'scripts', 'SIBR_viewers', 'build', '__pycache__') `
    -ExcludeFiles @('*.pyc', '*.pyo', '*.sh', '*.yml', '*.yaml')
}
Copy-Tree (Join-Path $src 'gauss\shim') (Join-Path $dst 'gauss\shim') -ExcludeDirs @('__pycache__')

$envSrc = Join-Path $src 'gauss\env'
$spSrc = Join-Path $envSrc 'Lib\site-packages'
$spDst = Join-Path $envDst 'Lib\site-packages'
New-Item -ItemType Directory -Path $spDst -Force | Out-Null
$keep = @(
  'torch', 'torchvision', 'torchgen', 'functorch', 'numpy', 'cv2', 'open3d', 'scipy', 'PIL', 'pillow',
  'plotly', '_plotly_utils', 'narwhals', 'dash', 'flask', 'blinker', 'click', 'itsdangerous',
  'janus', 'retrying', 'nest_asyncio', 'pydantic', 'pydantic_core', 'annotated_types', 'typing_inspection', 'comm',
  'ipython', 'jedi', 'parso', 'prompt_toolkit', 'traitlets', 'pygments', 'stack_data', 'executing', 'asttokens', 'pure_eval', 'wcwidth', 'decorator', 'matplotlib_inline', 'exceptiongroup', 'mpl_toolkits',
  'plyfile', 'tqdm', 'tensorboard', 'tensorboard_data_server', 'absl', 'grpc', 'google', 'markdown', 'markupsafe',
  'werkzeug', 'protobuf', 'setuptools', 'pkg_resources', 'six', 'matplotlib', 'contourpy', 'cycler',
  'fonttools', 'kiwisolver', 'pyparsing', 'python_dateutil', 'dateutil', 'yaml', 'mediapy', 'imageio',
  'tifffile', 'skimage', 'scikit_image', 'pywt', 'networkx', 'lazy_loader',
  'trimesh', 'websockets', 'requests', 'charset_normalizer', 'idna', 'urllib3',
  'certifi', 'filelock', 'fsspec', 'jinja2', 'sympy', 'mpmath', 'typing_extensions',
  'packaging', 'platformdirs', 'colorama', 'importlib_metadata', 'zipp', 'wheel',
  # 2DGS 自带面板/评测（lavis/metrics）会 import 到的小包；体积合计 ~7 MB
  'attr', 'attrs', 'configargparse', 'fastjsonschema', 'ipywidgets', 'jsonschema',
  'jsonschema_specifications', 'jupyter_core', 'jupyterlab_widgets', 'lpips',
  'nbformat', 'referencing', 'rpds', 'tzdata', 'widgetsnbextension',
  'diff_gaussian_rasterization', 'diff_surfel_rasterization', 'simple_knn', 'fused_ssim'
)
foreach ($item in Get-ChildItem -LiteralPath $spSrc -Force) {
  $name = $item.Name
  $wanted = $false
  foreach ($prefix in $keep) {
    if ($name.Equals($prefix, [StringComparison]::OrdinalIgnoreCase) -or
        $name.StartsWith($prefix + '-', [StringComparison]::OrdinalIgnoreCase) -or
        $name.StartsWith($prefix + '_', [StringComparison]::OrdinalIgnoreCase) -or
        $name.StartsWith($prefix + '.', [StringComparison]::OrdinalIgnoreCase)) {
      $wanted = $true; break
    }
  }
  if ($wanted) {
    if ($item.PSIsContainer) {
      Copy-Tree $item.FullName (Join-Path $spDst $name) -ExcludeDirs @('__pycache__', 'test', 'tests')
    } else {
      Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $spDst $name)
    }
  }
}
Get-ChildItem -LiteralPath $spDst -Recurse -File -Filter '*.lib' | Remove-Item -Force
Get-ChildItem -LiteralPath $spDst -Recurse -Directory -Filter '__pycache__' | Remove-Item -Recurse -Force
$torchInclude = Join-Path $spDst 'torch\include'
if (Test-Path -LiteralPath $torchInclude) { Remove-Item -LiteralPath $torchInclude -Recurse -Force }

# 体积精简（实测不影响导入与三个训练器，见 docs\\PACKAGING.md）：
# torch_cuda.dll 只静态依赖 cublas/cublasLt/cusparse/cufft/cudnn64_9/cudart；
# 下面这些是 cuDNN 9 的子库（按需动态加载，训练链不跑卷积）以及多卡 cusolverMg、旧驱动用 nvrtc.alt。
$torchLibDst = Join-Path $spDst 'torch\lib'
$dropCudaLibs = @(
  'cudnn_engines_precompiled64_9.dll',
  'cudnn_adv64_9.dll',
  'cudnn_heuristic64_9.dll',
  'cudnn_engines_runtime_compiled64_9.dll',
  'cusolverMg64_11.dll',
  'nvrtc64_120_0.alt.dll'
)
foreach ($lib in $dropCudaLibs) {
  $f = Join-Path $torchLibDst $lib
  if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
}

$bytes = (Get-ChildItem -LiteralPath $dst -Recurse -File | Measure-Object Length -Sum).Sum
$files = (Get-ChildItem -LiteralPath $dst -Recurse -File).Count
$manifest = [ordered]@{
  format = 1
  os = 'windows-x86_64'
  python = '3.10.21'
  torch = '2.7.1+cu128'
  cuda = '12.8'
  cuda_architectures = @('sm_75', 'sm_80', 'sm_86', 'sm_89', 'sm_90', 'sm_100', 'sm_120', 'compute_120_ptx')
  python_layout = 'standalone'
  colmap_onnx_cuda_provider = $false
  torch_cuda_libs_pruned = $dropCudaLibs
  files = $files
  bytes = $bytes
}
$manifest | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath (Join-Path $build 'runtime\manifest.json') -Encoding utf8
[pscustomobject]@{ Runtime = $dst; Files = $files; SizeGB = [math]::Round($bytes / 1GB, 3); SizeMB = [math]::Round($bytes / 1MB, 1) }
# robocopy 成功码是 1（有文件复制），别让它变成脚本退出码
exit 0
