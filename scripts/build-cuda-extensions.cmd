@echo off
setlocal
rem 重编 2DGS 需要两个 CUDA 扩展（simple-knn / diff-surfel-rasterization）。
rem 只操作 build\work\engines\gauss，不碰 engines\ 开发环境。
set "ROOT=%~dp0..\build\work\engines\gauss"
if not exist "%ROOT%\env\Scripts\python.exe" (
  echo [ERROR] 找不到完整暂存环境：%ROOT%\env\Scripts\python.exe
  echo         请准备完整 build\work\engines\gauss（含 env、submodules、cuda）后再编译。
  exit /b 1
)
if not exist "%ROOT%\2d-gaussian-splatting\submodules\simple-knn" (
  echo [ERROR] 缺少扩展源码：%ROOT%\2d-gaussian-splatting\submodules\simple-knn
  exit /b 1
)

set "ASCII=%MS_PACK_ASCII%"
if not defined ASCII set "ASCII=C:\ms_pack"
if not exist "%ASCII%" mklink /J "%ASCII%" "%ROOT%"
if errorlevel 1 exit /b 1

set "PY=%ASCII%\env\Scripts\python.exe"
set "CUDA_HOME=%ASCII%\cuda"
if exist "%CUDA_HOME%\bin\nvcc.exe" set "PATH=%CUDA_HOME%\nvvm\bin;%CUDA_HOME%\bin;%PATH%"
set "DISTUTILS_USE_SDK=1"
set "MSSdk=1"
set "TORCH_CUDA_ARCH_LIST=7.5;8.0;8.6;8.9;9.0;10.0;12.0+PTX"
set "NVCC_PREPEND_FLAGS=-allow-unsupported-compiler"
set "MAX_JOBS=4"

rem 优先用环境变量 UV；否则用 PATH 里的 uv
set "UV_CMD=%UV%"
if not defined UV_CMD set "UV_CMD=uv"
where %UV_CMD% >nul 2>nul
if errorlevel 1 (
  echo [ERROR] 找不到 uv，可把 uv.exe 加入 PATH，或设置环境变量 UV 指向 uv.exe。
  exit /b 2
)

rem 找 Visual Studio 2022 的 vcvars64.bat（已加载 MSVC 环境时可跳过）
where cl.exe >nul 2>nul
if errorlevel 1 (
  set "VCVARS="
  for %%E in (BuildTools Community Professional Enterprise) do (
    if not defined VCVARS if exist "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%ProgramFiles(x86)%\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat"
    if not defined VCVARS if exist "%ProgramFiles%\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%ProgramFiles%\Microsoft Visual Studio\2022\%%E\VC\Auxiliary\Build\vcvars64.bat"
  )
  if not defined VCVARS (
    echo [ERROR] 找不到 Visual Studio 2022 的 vcvars64.bat，请安装「使用 C++ 的桌面开发」或先手动加载 MSVC 环境。
    exit /b 3
  )
  call "%VCVARS%"
  if errorlevel 1 exit /b 3
)

"%PY%" -c "import torch; print('torch',torch.__version__,'cuda',torch.version.cuda); print(torch.cuda.get_arch_list())"
if errorlevel 1 exit /b 4

for %%P in (simple-knn diff-surfel-rasterization) do "%UV_CMD%" cache clean %%P

"%UV_CMD%" pip install --python "%PY%" --no-cache --no-build-isolation --reinstall-package simple-knn "%ASCII%\2d-gaussian-splatting\submodules\simple-knn"
if errorlevel 1 exit /b 11
"%UV_CMD%" pip install --python "%PY%" --no-cache --no-build-isolation --reinstall-package diff-surfel-rasterization "%ASCII%\2d-gaussian-splatting\submodules\diff-surfel-rasterization"
if errorlevel 1 exit /b 12

"%PY%" -c "import torch, simple_knn._C, diff_surfel_rasterization; print('2DGS extensions OK')"
if errorlevel 1 exit /b 13
"%PY%" "%~dp0verify-cuda-arches.py" "%ROOT%"
if errorlevel 1 exit /b 14
exit /b 0