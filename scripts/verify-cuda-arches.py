import importlib
from pathlib import Path
import sys

import torch  # 必须先导入 torch，注册 torch\lib 的 DLL 搜索目录

root = Path(sys.argv[1])
modules = {
    "simple_knn._C": root / "2d-gaussian-splatting/submodules/simple-knn",
    "diff_surfel_rasterization._C": root / "2d-gaussian-splatting/submodules/diff-surfel-rasterization",
}
required = ["75", "80", "86", "89", "90", "100", "120"]
for name, source in modules.items():
    binary = importlib.import_module(name).__file__
    builds = list(source.rglob("build.ninja"))
    if not builds:
        raise SystemExit(f"{name}: build.ninja not found under {source}")
    build = max(builds, key=lambda p: p.stat().st_mtime)
    flags = build.read_text(encoding="utf-8")
    missing = [arch for arch in required if f"arch=compute_{arch},code=sm_{arch}" not in flags]
    has_ptx = "arch=compute_120,code=compute_120" in flags
    if missing or not has_ptx:
        raise SystemExit(f"{name}: missing={missing}, compute_120_ptx={has_ptx}; {build}")
    print(f"CUDA_ARCHES_OK {name}: {binary}; {build}")
print("ALL_CUDA_EXTENSIONS_MULTIARCH_OK")