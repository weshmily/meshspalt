"""生成一套合成冒烟数据集：同一张带纹理的平面，从 24 个绕圈视角投影。

用途：在没有现场照片时验证 分析 → 抽帧 → 位姿解算 → 训练 → 出网格 → 切片 的接线。
不是真实场景，只能证明"流水线能跑"，不能拿来评估精度。

    python gen_smoke_dataset.py --out D:\\tmp\\meshsplat_smoke --views 24
"""

import argparse
import os

import cv2
import numpy as np


def make_texture(size: int = 2048, seed: int = 7) -> np.ndarray:
    """多尺度纹理：粗块给大尺度特征，细噪声给小尺度特征，斑块给匹配唯一性。

    纯像素级白噪声对 SIFT 几乎无效（尺度空间里长不出极值），所以每一层都是
    先在小分辨率上随机、再双三次放大，等于人造的 "octave"。
    """
    rng = np.random.default_rng(seed)
    tex = np.zeros((size, size, 3), dtype=np.float32)
    for base, weight in ((8, 0.45), (32, 0.30), (128, 0.20), (384, 0.12)):
        small = rng.integers(0, 255, size=(base, base, 3), dtype=np.uint8)
        layer = cv2.resize(small, (size, size), interpolation=cv2.INTER_CUBIC).astype(np.float32)
        tex += layer * weight

    for _ in range(220):
        kind = rng.integers(0, 3)
        cx, cy = int(rng.integers(0, size)), int(rng.integers(0, size))
        r = int(rng.integers(6, 120))
        color = tuple(int(c) for c in rng.integers(20, 240, size=3))
        if kind == 0:
            cv2.circle(tex, (cx, cy), r, color, -1, lineType=cv2.LINE_AA)
        elif kind == 1:
            cv2.rectangle(tex, (cx, cy), (cx + r, cy + int(r * 0.7)), color, -1)
        else:
            pts = np.array(
                [[cx, cy], [cx + r, cy + int(r * 0.4)], [cx + int(r * 0.5), cy + r]],
                dtype=np.int32,
            )
            cv2.fillPoly(tex, [pts], color, lineType=cv2.LINE_AA)

    tex = np.clip(tex, 0, 255).astype(np.uint8)
    # 全局渐变，避免对比度过于均匀
    grad = np.tile(np.linspace(0.9, 1.1, size, dtype=np.float32), (size, 1))[:, :, None]
    return np.clip(tex.astype(np.float32) * grad, 0, 255).astype(np.uint8)


def encode_pose(radius: float, angle: float, height: float) -> tuple[np.ndarray, np.ndarray]:
    """相机在平面上方绕圈，看向原点，返回 (R_world_cam, t_world_cam)。"""
    eye = np.array([radius * np.cos(angle), radius * np.sin(angle), height], dtype=np.float64)
    target = np.array([0.0, 0.0, 0.0])
    up = np.array([0.0, 0.0, 1.0])

    forward = target - eye
    forward /= np.linalg.norm(forward)
    # 相机基用 OpenCV 约定：x 右、y 下、z 前（这是左手系，别按右手系推）
    right = np.cross(up, forward)
    right /= np.linalg.norm(right)
    down = np.cross(right, forward)

    R_wc = np.stack([right, down, forward], axis=0)
    t_wc = -R_wc @ eye
    return R_wc, t_wc


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--views", type=int, default=24)
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=960)
    args = ap.parse_args()

    raw = os.path.join(args.out, "raw")
    os.makedirs(raw, exist_ok=True)

    tex = make_texture()
    th, tw = tex.shape[:2]
    # 平面贴图的世界尺寸：2m x 2m，z=0。纹理像素 → 世界米。
    span = 2.0
    scale = span / float(tw)
    plane_px = np.array([[0.0, 0.0], [tw, 0.0], [tw, th], [0.0, th]], dtype=np.float32)
    plane_world = np.concatenate(
        [plane_px * scale - span / 2.0, np.zeros((4, 1), np.float32)], axis=1
    )

    fx = args.width * 1.15
    fy = fx
    cx, cy = args.width / 2.0, args.height / 2.0
    K = np.array([[fx, 0, cx], [0, fy, cy], [0, 0, 1]], dtype=np.float64)

    radius, height = 3.2, 1.9
    for i in range(args.views):
        angle = 2.0 * np.pi * i / args.views
        R_wc, t_wc = encode_pose(radius, angle, height)
        # 世界点 → 相机 → 像素
        cam_pts = (R_wc @ plane_world.T).T + t_wc  # (4,3)
        img_pts = (K @ cam_pts.T).T
        img_pts = img_pts[:, :2] / img_pts[:, 2:3]
        H = cv2.getPerspectiveTransform(plane_px, img_pts.astype(np.float32))

        warped = cv2.warpPerspective(tex, H, (args.width, args.height), flags=cv2.INTER_AREA)
        mask = cv2.warpPerspective(
            np.full((th, tw), 255, np.uint8), H, (args.width, args.height), flags=cv2.INTER_NEAREST
        )
        # 背景铺一层暗灰噪声，模拟"场景外的东西"，也避免纯黑边
        rng = np.random.default_rng(100 + i)
        bg = rng.integers(28, 52, size=(args.height, args.width, 3), dtype=np.uint8)
        frame = np.where(mask[:, :, None] > 0, warped, bg).astype(np.uint8)

        # 轻微曝光差，模拟手持拍摄
        gain = 0.92 + 0.16 * ((i * 37) % 11) / 11.0
        frame = np.clip(frame.astype(np.float32) * gain, 0, 255).astype(np.uint8)

        path = os.path.join(raw, f"img_{i:03d}.jpg")
        cv2.imwrite(path, frame, [int(cv2.IMWRITE_JPEG_QUALITY), 92])
        print(f"写入 {path}")
    print(f"共 {args.views} 张，目录：{raw}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
