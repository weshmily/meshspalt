export interface OpenSourceItem {
  name: string;
  version?: string;
  license: string;
  role: string;
  source: string;
}

export interface OpenSourceGroup {
  title: string;
  items: OpenSourceItem[];
}

/** 「关于」窗口列出的第三方开源项目，版本与许可证按当前前端锁文件、Cargo.lock 和随包运行时核对。 */
export const OPEN_SOURCE_GROUPS: OpenSourceGroup[] = [
  {
    title: "应用框架与界面",
    items: [
      {
        name: "Tauri",
        version: "2.13.1",
        license: "MIT / Apache-2.0",
        role: "Rust + WebView 桌面应用外壳、IPC、dialog 插件与打包",
        source: "https://github.com/tauri-apps/tauri",
      },
      {
        name: "Vue",
        version: "3.5.48",
        license: "MIT",
        role: "前端界面框架",
        source: "https://github.com/vuejs/core",
      },
      {
        name: "Pinia",
        version: "2.3.1",
        license: "MIT",
        role: "任务与界面状态管理",
        source: "https://github.com/vuejs/pinia",
      },
      {
        name: "TypeScript",
        version: "5.9.3",
        license: "Apache-2.0",
        role: "前端类型系统",
        source: "https://github.com/microsoft/TypeScript",
      },
      {
        name: "Vite",
        version: "6.4.6",
        license: "MIT",
        role: "前端开发服务器与构建",
        source: "https://github.com/vitejs/vite",
      },
      {
        name: "i18next",
        version: "27.2.9",
        license: "MIT",
        role: "SuperSplat 界面多语言",
        source: "https://github.com/i18next/i18next",
      },
      {
        name: "mediabunny",
        version: "1.66.5",
        license: "MPL-2.0",
        role: "SuperSplat 视频导出封装",
        source: "https://github.com/Vanilagy/mediabunny",
      },
    ],
  },
  {
    title: "视口与高斯 / 网格渲染",
    items: [
      {
        name: "SuperSplat",
        version: "3.10.2",
        license: "MIT",
        role: "源码级集成的编辑器与视口：选择、删除、显隐、相机、导出",
        source: "https://github.com/playcanvas/supersplat",
      },
      {
        name: "PlayCanvas",
        version: "2.24.3",
        license: "MIT",
        role: "高斯泼溅、网格模型与参考网格渲染（WebGPU / WebGL）",
        source: "https://github.com/playcanvas/engine",
      },
      {
        name: "@playcanvas/pcui",
        version: "6.2.0",
        license: "MIT",
        role: "SuperSplat 菜单、工具栏、场景管理器与面板 UI",
        source: "https://github.com/playcanvas/pcui",
      },
      {
        name: "@playcanvas/splat-transform",
        version: "3.13.1",
        license: "MIT",
        role: "高斯 PLY / SPZ / SOG 编解码与格式转换",
        source: "https://github.com/playcanvas/splat-transform",
      },
    ],
  },
  {
    title: "随包重建引擎",
    items: [
      {
        name: "FFmpeg / FFprobe",
        version: "9.1",
        license: "GPL-3.0+",
        role: "视频探测、精确抽帧与缩放（gyan.dev essentials 构建）",
        source: "https://ffmpeg.org",
      },
      {
        name: "COLMAP",
        version: "4.2.1 CUDA（含 Caspar）",
        license: "BSD-3-Clause",
        role: "特征提取、匹配、SfM 位姿解算与去畸变",
        source: "https://github.com/colmap/colmap",
      },
      {
        name: "Caspar（Symforce-Caspar）",
        version: "随 COLMAP",
        license: "Apache-2.0",
        role: "大任务 GPU 全局光束法平差（BA）后端，失败自动回退 Ceres",
        source: "https://github.com/colmap/colmap",
      },
      {
        name: "Ceres Solver / Eigen / FAISS / PoseLib 等",
        version: "随 COLMAP",
        license: "BSD / MPL-2.0 / MIT 等",
        role: "COLMAP 内置数值优化、线性代数、检索组件（完整清单见 engines/colmap/licenses）",
        source: "engines/colmap/licenses",
      },
      {
        name: "2D Gaussian Splatting（2DGS）",
        license: "Gaussian-Splatting License（Inria / MPII，非商用）",
        role: "2D 高斯训练、TSDF 网格提取",
        source: "https://github.com/hbb1/2d-gaussian-splatting",
      },
      {
        name: "OOOBrush（brush-cli）",
        version: "brush-cli 1.0.0 / ooo-v1.3.0",
        license: "Apache-2.0",
        role: "纯高斯训练（3DGS），不出网格时的默认训练器",
        source: "https://github.com/ooolabdev/OOOBrush",
      },
      {
        name: "gotiler",
        version: "3.2.0",
        license: "AGPL-3.0",
        role: "高斯 / 点云切片为 3D Tiles（网格由 Rust 侧写 GLB 后合并进总 tileset）",
        source: "engines/tiler/LICENSE.md",
      },
      {
        name: "Open3D",
        version: "0.18.0",
        license: "MIT",
        role: "TSDF 网格后处理与点云 Poisson 重建",
        source: "https://github.com/isl-org/Open3D",
      },
      {
        name: "PyTorch",
        version: "2.7.1+cu128",
        license: "BSD-3-Clause",
        role: "2DGS 训练运行时（CUDA 12.8）",
        source: "https://pytorch.org",
      },
      {
        name: "Python（python-build-standalone）",
        version: "3.10.21",
        license: "PSF-2.0",
        role: "随包独立 Python 运行时",
        source: "https://github.com/astral-sh/python-build-standalone",
      },
    ],
  },
  {
    title: "Python 科学计算与训练依赖",
    items: [
      {
        name: "torchvision",
        version: "0.22.1+cu128",
        license: "BSD-3-Clause",
        role: "图像变换与预训练网络",
        source: "https://github.com/pytorch/vision",
      },
      {
        name: "NumPy",
        version: "1.26.4",
        license: "BSD-3-Clause",
        role: "数组与数值计算",
        source: "https://numpy.org",
      },
      {
        name: "SciPy",
        version: "1.15.3",
        license: "BSD-3-Clause",
        role: "科学计算",
        source: "https://scipy.org",
      },
      {
        name: "OpenCV（opencv-python）",
        version: "4.11.0.86",
        license: "Apache-2.0",
        role: "图像读写与处理",
        source: "https://github.com/opencv/opencv-python",
      },
      {
        name: "scikit-image",
        version: "0.21.0",
        license: "BSD-3-Clause",
        role: "图像评价指标与处理",
        source: "https://github.com/scikit-image/scikit-image",
      },
      {
        name: "Pillow",
        version: "12.3.0",
        license: "MIT-CMU",
        role: "图像 I/O",
        source: "https://github.com/python-pillow/Pillow",
      },
      {
        name: "plyfile",
        version: "1.1.3",
        license: "GPL-3.0",
        role: "PLY 高斯文件读写",
        source: "https://github.com/dranjan/python-plyfile",
      },
      {
        name: "trimesh",
        version: "4.3.2",
        license: "MIT",
        role: "网格处理与检查",
        source: "https://github.com/mikedh/trimesh",
      },
      {
        name: "LPIPS",
        version: "0.1.4",
        license: "BSD-2-Clause",
        role: "感知相似度评估",
        source: "https://github.com/richzhang/PerceptualSimilarity",
      },
      {
        name: "fused-ssim",
        version: "0.0.0",
        license: "MIT",
        role: "CUDA 加速 SSIM 损失",
        source: "https://github.com/rahul-goel/fused-ssim",
      },
      {
        name: "diff-surfel-rasterization",
        version: "0.0.1",
        license: "Gaussian-Splatting License（非商用）",
        role: "2DGS CUDA 可微泼溅光栅化",
        source: "https://github.com/hbb1/diff-surfel-rasterization",
      },
      {
        name: "simple-knn",
        version: "1.0.0",
        license: "Gaussian-Splatting License（非商用）",
        role: "高斯近邻初始化（CUDA）",
        source: "https://github.com/camenduru/simple-knn",
      },
      {
        name: "matplotlib",
        version: "3.10.9",
        license: "PSF-based",
        role: "2DGS 可视化与调试",
        source: "https://matplotlib.org",
      },
      {
        name: "tqdm",
        version: "4.66.2",
        license: "MPL-2.0 / MIT",
        role: "训练进度输出",
        source: "https://github.com/tqdm/tqdm",
      },
    ],
  },
  {
    title: "Rust 后端库",
    items: [
      {
        name: "serde / serde_json",
        version: "1.0.230 / 1.0.157",
        license: "MIT / Apache-2.0",
        role: "JSON 配置与任务数据序列化",
        source: "https://github.com/serde-rs/serde",
      },
      {
        name: "png",
        version: "0.18.1",
        license: "MIT / Apache-2.0",
        role: "PNG 图像编解码",
        source: "https://github.com/image-rs/image-png",
      },
      {
        name: "rusqlite",
        version: "0.32.1",
        license: "MIT",
        role: "读取 COLMAP SQLite 数据库，统计关键点与匹配数判断 Caspar 启用条件",
        source: "https://github.com/rusqlite/rusqlite",
      },
      {
        name: "SQLite",
        license: "Public Domain",
        role: "内嵌数据库内核（随 rusqlite bundled 分发）",
        source: "https://sqlite.org",
      },
    ],
  },
  {
    title: "打包与安装",
    items: [
      {
        name: "7-Zip（7zr / 7za）",
        version: "26.04",
        license: "LGPL-2.1+",
        role: "运行时预压缩、安装时解压 engines.7z",
        source: "https://www.7-zip.org",
      },
      {
        name: "NSIS",
        license: "zlib",
        role: "Windows 安装包生成（Tauri 调用）",
        source: "https://nsis.sourceforge.io",
      },
    ],
  },
];