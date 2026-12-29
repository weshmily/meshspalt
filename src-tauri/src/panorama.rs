//! 全景视频输入（对齐 OOOSplat 的完整单目 ERP 流程）。
//!
//! 流程：
//! 1. FFprobe 元数据判断 2:1 MP4 + Spherical equirectangular，拒绝双目/鱼眼/VR180/裁切/旋转；
//! 2. COLMAP 用 `EQUIRECTANGULAR` 相机模型直接解球面位姿；
//! 3. 每个注册的 ERP 位姿展开成 6 个 92° FOV 的针孔立方体面，供 2DGS / OOOBrush 训练。
//!
//! 这里只支持「已拼接、单目、完整 360×180、2:1 ERP MP4 视频」，不支持 INSV 双鱼眼与图片全景。

use crate::model::Quality;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub const FOV_DEGREES: f64 = 92.0;
pub const CONVERSION_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VideoProjection {
    /// 自动：有 ERP 元数据就走全景；只有 2:1 尺寸时要求用户明确选择
    #[default]
    Auto,
    Perspective,
    Equirectangular,
}

impl VideoProjection {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "perspective" | "normal" | "普通" => Self::Perspective,
            "equirectangular" | "panorama" | "全景" => Self::Equirectangular,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionDetection {
    pub unsupported: bool,
    pub confirmed_erp: bool,
    pub requires_choice: bool,
    pub supported_erp: bool,
    pub reason: String,
}

/// 全景任务参数：SfM 分辨率与训练立方体面尺寸。与 OOOSplat 的 PanoramaCheckpoint 对应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanoramaConfig {
    pub version: u32,
    pub sfm_width: u32,
    pub sfm_height: u32,
    pub face_size: u32,
    pub field_of_view_degrees: f64,
}

impl PanoramaConfig {
    pub fn from_quality(quality: Quality, source_width: u32) -> Result<Self, String> {
        let (cap, face) = match quality {
            Quality::Fast => (2048, 512),
            Quality::Balanced => (3072, 768),
            Quality::Fine => (4096, 1024),
        };
        let width = source_width.min(cap) / 4 * 4;
        if width < 64 {
            return Err(format!(
                "全景视频分辨率太低（{source_width}px 宽）：至少需要 64px 宽的 2:1 ERP"
            ));
        }
        let height = width / 2;
        let face_size = face.min(width / 4);
        if face_size == 0 {
            return Err("全景训练面尺寸无效".into());
        }
        Ok(Self {
            version: CONVERSION_VERSION,
            sfm_width: width,
            sfm_height: height,
            face_size,
            field_of_view_degrees: FOV_DEGREES,
        })
    }
}

/// 从 FFprobe 的 JSON 输出判断视频输入是否支持全景。
pub fn detect_ffprobe_json(value: &serde_json::Value, input: &Path) -> ProjectionDetection {
    let streams = value["streams"].as_array().cloned().unwrap_or_default();
    let Some(stream) = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("video"))
    else {
        return ProjectionDetection::default();
    };
    let width = stream["width"].as_u64().unwrap_or(0) as u32;
    let height = stream["height"].as_u64().unwrap_or(0) as u32;
    let rotation = stream
        .get("side_data_list")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter().find_map(|v| {
                let kind = v["side_data_type"].as_str().unwrap_or("");
                if kind.contains("Display Matrix") {
                    v["rotation"]
                        .as_f64()
                        .or_else(|| v["rotation"].as_str().and_then(|s| s.parse().ok()))
                } else {
                    None
                }
            })
        })
        .or_else(|| {
            stream["tags"]["rotate"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0) as i32;
    let mp4 = input
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("mp4"));
    detect_metadata(stream, width, height, rotation, mp4)
}

fn detect_metadata(
    stream: &serde_json::Value,
    width: u32,
    height: u32,
    rotation: i32,
    mp4: bool,
) -> ProjectionDetection {
    let side = stream["side_data_list"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let tags = stream["tags"].to_string().to_lowercase().replace('_', "-");
    let spherical = side.iter().find(|v| {
        v["side_data_type"]
            .as_str()
            .is_some_and(|s| s.contains("Spherical"))
    });
    let projection = spherical
        .and_then(|v| v["projection"].as_str())
        .unwrap_or("");
    let stereo = side.iter().any(|v| {
        v["side_data_type"]
            .as_str()
            .is_some_and(|s| s.contains("Stereo"))
            && !matches!(v["type"].as_str(), Some("2D") | Some("mono"))
    }) || tags.contains("top-bottom")
        || tags.contains("left-right")
        || tags.contains("vr180")
        || tags.contains("dual-fisheye")
        || tags.contains("side by side");
    let cropped = spherical.is_some_and(|v| {
        ["bound_left", "bound_right", "bound_top", "bound_bottom"]
            .iter()
            .any(|k| v[*k].as_f64().is_some_and(|n| n != 0.0))
    });
    // 球面 yaw/pitch/roll 只是观看朝向，不影响 ERP 像素；180° 翻转仍是完整 ERP，90/270° 不是。
    let rotated = rotation.rem_euclid(180) != 0;
    let ratio = width > 0 && width == height.saturating_mul(2);
    let rotated_panorama = rotated && (spherical.is_some() || (mp4 && ratio));
    let unsupported = stereo
        || cropped
        || rotated_panorama
        || (!projection.is_empty() && projection != "equirectangular");
    let supported_erp = mp4 && ratio && width >= 64 && !unsupported;
    let confirmed_erp = supported_erp && projection == "equirectangular";
    ProjectionDetection {
        unsupported,
        confirmed_erp,
        requires_choice: !confirmed_erp && ratio && mp4,
        supported_erp,
        reason: if unsupported {
            "不支持双鱼眼、双目、VR180、裁切或旋转过的球面投影；请改用已拼接、单目、完整 360×180 的 2:1 ERP MP4".into()
        } else if confirmed_erp {
            "检测到完整 360×180 ERP 元数据，确认画面已拼接且为单目即可按全景视频处理".into()
        } else if ratio && mp4 {
            "2:1 只能作为线索：请确认是普通视频，还是已拼接、单目、完整 360×180 的 ERP 全景视频".into()
        } else {
            "全景视频需要 2:1 的 MP4；普通视频仍按原流程处理".into()
        },
    }
}

/// `choice` 解析成最终是否按全景处理；语义与 OOOSplat `panorama::resolve` 一致。
pub fn resolve(choice: VideoProjection, detection: &ProjectionDetection) -> Result<bool, String> {
    match choice {
        VideoProjection::Perspective => Ok(false),
        VideoProjection::Equirectangular if detection.supported_erp => Ok(true),
        VideoProjection::Equirectangular => Err(
            "仅支持已拼接、单目、完整 360×180、2:1 ERP MP4；不支持双鱼眼、双目、VR180 或旋转/裁切的球面投影"
                .into(),
        ),
        VideoProjection::Auto if detection.confirmed_erp => Ok(true),
        VideoProjection::Auto if detection.requires_choice && detection.supported_erp => Err(
            "无法仅凭 2:1 尺寸确认全景，请选择「普通视频」或「全景视频（360×180 ERP）」".into(),
        ),
        VideoProjection::Auto => Ok(false),
    }
}

type V3 = [f64; 3];
type M3 = [[f64; 3]; 3];

// 行向量 = 立方体面在 ERP 相机空间里的 right/down/forward；旋转把 ERP 坐标映射到面坐标。
pub const FACES: [(&str, M3); 6] = [
    ("front", [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]),
    ("back", [[-1., 0., 0.], [0., 1., 0.], [0., 0., -1.]]),
    ("left", [[0., 0., 1.], [0., 1., 0.], [-1., 0., 0.]]),
    ("right", [[0., 0., -1.], [0., 1., 0.], [1., 0., 0.]]),
    ("up", [[1., 0., 0.], [0., 0., 1.], [0., -1., 0.]]),
    ("down", [[1., 0., 0.], [0., 0., -1.], [0., 1., 0.]]),
];

fn transpose(m: M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}
fn mul(m: M3, v: V3) -> V3 {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}
fn product(a: M3, b: M3) -> M3 {
    transpose(transpose(b).map(|col| mul(a, col)))
}
fn rotation([w, x, y, z]: [f64; 4]) -> M3 {
    [
        [
            1. - 2. * (y * y + z * z),
            2. * (x * y - z * w),
            2. * (x * z + y * w),
        ],
        [
            2. * (x * y + z * w),
            1. - 2. * (x * x + z * z),
            2. * (y * z - x * w),
        ],
        [
            2. * (x * z - y * w),
            2. * (y * z + x * w),
            1. - 2. * (x * x + y * y),
        ],
    ]
}
fn quaternion(m: M3) -> [f64; 4] {
    let trace = m[0][0] + m[1][1] + m[2][2];
    let q = if trace > 0. {
        let s = (trace + 1.).sqrt() * 2.;
        [
            s / 4.,
            (m[2][1] - m[1][2]) / s,
            (m[0][2] - m[2][0]) / s,
            (m[1][0] - m[0][1]) / s,
        ]
    } else {
        let i = if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
            0
        } else if m[1][1] > m[2][2] {
            1
        } else {
            2
        };
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        let s = (1. + m[i][i] - m[j][j] - m[k][k]).sqrt() * 2.;
        let mut q = [0.; 4];
        q[0] = (m[k][j] - m[j][k]) / s;
        q[i + 1] = s / 4.;
        q[j + 1] = (m[j][i] + m[i][j]) / s;
        q[k + 1] = (m[k][i] + m[i][k]) / s;
        q
    };
    let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    q.map(|v| v / norm)
}

pub fn focal(size: u32) -> f64 {
    size as f64 / (2. * (FOV_DEGREES.to_radians() / 2.).tan())
}

pub fn erp_pixel(q: M3, x: u32, y: u32, size: u32, width: u32, height: u32) -> (f64, f64) {
    let center = size as f64 / 2.;
    let f = focal(size);
    let ray = mul(
        transpose(q),
        [
            (x as f64 + 0.5 - center) / f,
            (y as f64 + 0.5 - center) / f,
            1.,
        ],
    );
    let u = (ray[0].atan2(ray[2]) / std::f64::consts::TAU + 0.5) * width as f64 - 0.5;
    let v = (ray[1].atan2(ray[0].hypot(ray[2])) / std::f64::consts::PI + 0.5) * height as f64
        - 0.5;
    (u.rem_euclid(width as f64), v.clamp(0., height as f64 - 1.))
}

fn render_face(
    source: &image::RgbaImage,
    q: M3,
    size: u32,
    cancel: &AtomicBool,
) -> Result<image::RgbaImage, String> {
    let (w, h) = source.dimensions();
    let mut out = image::RgbaImage::new(size, size);
    for y in 0..size {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消".into());
        }
        for x in 0..size {
            let (u, v) = erp_pixel(q, x, y, size, w, h);
            let x0 = u.floor() as u32;
            let y0 = v.floor() as u32;
            let dx = u - u.floor();
            let dy = v - v.floor();
            let mut result = [0.; 4];
            for (px, py, weight) in [
                (x0, y0, (1. - dx) * (1. - dy)),
                ((x0 + 1) % w, y0, dx * (1. - dy)),
                (x0, (y0 + 1).min(h - 1), (1. - dx) * dy),
                ((x0 + 1) % w, (y0 + 1).min(h - 1), dx * dy),
            ] {
                let p = source.get_pixel(px, py);
                for c in 0..4 {
                    result[c] += p[c] as f64 * weight;
                }
            }
            let pixel = result.map(|v| v.round().clamp(0., 255.) as u8);
            out.put_pixel(x, y, image::Rgba(pixel));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct PosedImage {
    id: u32,
    camera_id: u32,
    name: String,
    qvec: [f64; 4],
    tvec: V3,
}

fn u32r(r: &mut impl Read) -> Result<u32, String> {
    let mut b = [0; 4];
    r.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(u32::from_le_bytes(b))
}
fn u64r(r: &mut impl Read) -> Result<u64, String> {
    let mut b = [0; 8];
    r.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok(u64::from_le_bytes(b))
}
fn f64r(r: &mut impl Read) -> Result<f64, String> {
    Ok(f64::from_bits(u64r(r)?))
}

/// 读 COLMAP cameras.bin：全景校验只需要 ERP 模型 17 的 width/height 两个参数。
struct CameraInfo {
    model_id: i32,
    width: u64,
    height: u64,
    params: Vec<f64>,
}

fn read_single_camera(model: &Path) -> Result<CameraInfo, String> {
    let mut r = BufReader::new(
        File::open(model.join("cameras.bin")).map_err(|e| format!("读 cameras.bin 失败：{e}"))?,
    );
    let count = u64r(&mut r)?;
    if count != 1 {
        return Err(format!("全景 SfM 期望单相机模型，实际有 {count} 个相机"));
    }
    let _id = u32r(&mut r)?;
    let model_id = u32r(&mut r)? as i32;
    let width = u64r(&mut r)?;
    let height = u64r(&mut r)?;
    let n_params = match model_id {
        0 => 3,  // SIMPLE_PINHOLE
        1 => 4,  // PINHOLE
        2 => 4,  // SIMPLE_RADIAL
        3 => 5,  // RADIAL
        4 => 8,  // OPENCV
        17 => 2, // EQUIRECTANGULAR / SPHERICAL: width,height
        other => return Err(format!("不认识的 COLMAP 相机模型 {other}")),
    };
    let mut params = Vec::with_capacity(n_params);
    for _ in 0..n_params {
        params.push(f64r(&mut r)?);
    }
    Ok(CameraInfo {
        model_id,
        width,
        height,
        params,
    })
}

fn read_poses(model: &Path) -> Result<Vec<PosedImage>, String> {
    let mut r = BufReader::new(
        File::open(model.join("images.bin")).map_err(|e| format!("读 images.bin 失败：{e}"))?,
    );
    let n = u64r(&mut r)?;
    if n > 1_000_000 {
        return Err("全景位姿数量异常".into());
    }
    let mut out = Vec::new();
    for _ in 0..n {
        let id = u32r(&mut r)?;
        let mut q = [0.; 4];
        for v in &mut q {
            *v = f64r(&mut r)?;
        }
        let mut t = [0.; 3];
        for v in &mut t {
            *v = f64r(&mut r)?;
        }
        let camera_id = u32r(&mut r)?;
        let mut name = Vec::new();
        loop {
            let mut b = [0u8];
            r.read_exact(&mut b).map_err(|e| e.to_string())?;
            if b[0] == 0 {
                break;
            }
            name.push(b[0]);
            if name.len() > 4096 {
                return Err("COLMAP 图片名异常".into());
            }
        }
        let name = String::from_utf8(name).map_err(|_| "COLMAP 图片名不是 UTF-8".to_string())?;
        if name.contains(['/', '\\']) || name == ".." {
            return Err("COLMAP 图片名包含非法路径".into());
        }
        let observations = u64r(&mut r)?
            .checked_mul(24)
            .ok_or_else(|| "COLMAP 观测数溢出".to_string())?;
        let copied = std::io::copy(
            &mut r.by_ref().take(observations),
            &mut std::io::sink(),
        )
        .map_err(|e| e.to_string())?;
        if copied != observations {
            return Err("images.bin 被截断".into());
        }
        if q.iter().chain(t.iter()).any(|v| !v.is_finite())
            || (q.iter().map(|v| v * v).sum::<f64>() - 1.).abs() > 1e-4
        {
            return Err("COLMAP 位姿数据无效".into());
        }
        out.push(PosedImage {
            id,
            camera_id,
            name,
            qvec: q,
            tvec: t,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// 把 `model` 里的 ERP 稀疏模型展开成 `root` 下的针孔立方体面训练集：
/// `images/erp_xxx_{front,back,left,right,up,down}.png` + `sparse/0/{cameras,images,points3D}.bin`。
/// 面图片使用扁平文件名（2DGS 的 COLMAP 读取器只取 `basename(image.name)`，嵌套目录会找错）。
/// 返回生成的针孔视角数量（注册全景位姿数 × 6）。
pub fn prepare_training_cache(
    frames: &Path,
    model: &Path,
    root: &Path,
    config: &PanoramaConfig,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<usize, String> {
    if config.version != CONVERSION_VERSION
        || config.face_size == 0
        || config.face_size > config.sfm_width / 4
        || (config.field_of_view_degrees - FOV_DEGREES).abs() > 1e-9
        || config.sfm_width != config.sfm_height.saturating_mul(2)
    {
        return Err("全景转换参数无效".into());
    }
    let camera = read_single_camera(model)?;
    if camera.model_id != 17
        || camera.params != vec![camera.width as f64, camera.height as f64]
        || camera.width != u64::from(config.sfm_width)
        || camera.height != u64::from(config.sfm_height)
    {
        return Err(format!(
            "全景 SfM 需要 COLMAP 相机模型 EQUIRECTANGULAR(17) 且参数为 width,height；实际模型 {} / {}x{}",
            camera.model_id, camera.width, camera.height
        ));
    }
    let poses = read_poses(model)?;
    if poses.is_empty() {
        return Err("没有已注册的全景位姿".into());
    }
    if poses.iter().any(|p| p.camera_id != 1) {
        return Err("全景位姿使用了非单相机 camera_id".into());
    }
    let images = root.join("images");
    let sparse = root.join("sparse").join("0");
    fs::create_dir_all(&images).map_err(|e| format!("建全景训练图目录失败：{e}"))?;
    fs::create_dir_all(&sparse).map_err(|e| format!("建全景训练 sparse 目录失败：{e}"))?;

    let total = (poses.len() * 6) as u64;
    let mut done = 0u64;
    let mut face_rows = Vec::with_capacity(poses.len() * 6);
    for (index, pose) in poses.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消".into());
        }
        let basename = format!("erp_{:010}", pose.id);
        let source = image::open(frames.join(&pose.name))
            .map_err(|e| format!("读取全景帧 {} 失败：{e}", pose.name))?
            .to_rgba8();
        if source.dimensions() != (camera.width as u32, camera.height as u32) {
            return Err(format!(
                "全景帧 {} 尺寸 {}x{} 与 COLMAP 相机 {}x{} 不一致",
                pose.name,
                source.width(),
                source.height(),
                camera.width,
                camera.height
            ));
        }
        for (face_index, (face, q)) in FACES.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("已取消".into());
            }
            let face_name = format!("{basename}_{face}.png");
            let face_img = render_face(&source, *q, config.face_size, cancel)?;
            face_img
                .save(images.join(&face_name))
                .map_err(|e| format!("写出全景面 {face_name} 失败：{e}"))?;
            done += 1;
            progress(done, total);
            face_rows.push((
                (index * 6 + face_index + 1) as u32,
                face_name,
                quaternion(product(*q, rotation(pose.qvec))),
                mul(*q, pose.tvec),
            ));
        }
    }

    // cameras.bin：1 个 PINHOLE 相机（4 参数 fx, fy, cx, cy）
    let mut cameras = BufWriter::new(
        File::create(sparse.join("cameras.bin")).map_err(|e| e.to_string())?,
    );
    let size = u64::from(config.face_size);
    cameras
        .write_all(&1u64.to_le_bytes())
        .and_then(|_| cameras.write_all(&1u32.to_le_bytes()))
        .and_then(|_| cameras.write_all(&1i32.to_le_bytes())) // model_id = 1 PINHOLE
        .and_then(|_| cameras.write_all(&size.to_le_bytes()))
        .and_then(|_| cameras.write_all(&size.to_le_bytes()))
        .map_err(|e| e.to_string())?;
    for v in [
        focal(config.face_size),
        focal(config.face_size),
        size as f64 / 2.,
        size as f64 / 2.,
    ] {
        cameras
            .write_all(&v.to_le_bytes())
            .map_err(|e| e.to_string())?;
    }
    cameras.flush().map_err(|e| e.to_string())?;

    // images.bin：每张立方体面一个针孔位姿，无 2D 观测
    let mut images_bin = BufWriter::new(
        File::create(sparse.join("images.bin")).map_err(|e| e.to_string())?,
    );
    images_bin
        .write_all(&(face_rows.len() as u64).to_le_bytes())
        .map_err(|e| e.to_string())?;
    for (id, name, qvec, tvec) in &face_rows {
        images_bin
            .write_all(&id.to_le_bytes())
            .map_err(|e| e.to_string())?;
        for v in qvec.iter().chain(tvec.iter()) {
            images_bin
                .write_all(&v.to_le_bytes())
                .map_err(|e| e.to_string())?;
        }
        images_bin
            .write_all(&1u32.to_le_bytes())
            .and_then(|_| images_bin.write_all(name.as_bytes()))
            .and_then(|_| images_bin.write_all(&[0]))
            .and_then(|_| images_bin.write_all(&0u64.to_le_bytes()))
            .map_err(|e| e.to_string())?;
    }
    images_bin.flush().map_err(|e| e.to_string())?;

    // points3D.bin：保留世界坐标/颜色/误差，丢弃旧的 ERP track（它指向新的面图像）
    let mut src = BufReader::new(
        File::open(model.join("points3D.bin")).map_err(|e| format!("读 points3D.bin 失败：{e}"))?,
    );
    let n = u64r(&mut src)?;
    let mut dst = BufWriter::new(
        File::create(sparse.join("points3D.bin")).map_err(|e| e.to_string())?,
    );
    dst.write_all(&n.to_le_bytes()).map_err(|e| e.to_string())?;
    for _ in 0..n {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消".into());
        }
        let mut record = [0u8; 43];
        src.read_exact(&mut record)
            .map_err(|e| format!("points3D.bin 被截断：{e}"))?;
        dst.write_all(&record).map_err(|e| e.to_string())?;
        let bytes = u64r(&mut src)?
            .checked_mul(8)
            .ok_or_else(|| "points3D tracks 长度溢出".to_string())?;
        let skipped = std::io::copy(&mut src.by_ref().take(bytes), &mut std::io::sink())
            .map_err(|e| e.to_string())?;
        if skipped != bytes {
            return Err("points3D.bin tracks 被截断".into());
        }
        dst.write_all(&0u64.to_le_bytes())
            .map_err(|e| e.to_string())?;
    }
    dst.flush().map_err(|e| e.to_string())?;

    Ok(face_rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn equirect_metadata_confirms_erp() {
        let value = serde_json::json!({
            "streams": [{
                "codec_type": "video", "width": 3840, "height": 1920,
                "side_data_list": [{ "side_data_type": "Spherical", "projection": "equirectangular" }]
            }]
        });
        let d = detect_ffprobe_json(&value, Path::new("clip.mp4"));
        assert!(d.supported_erp && d.confirmed_erp && !d.requires_choice && !d.unsupported);
        assert_eq!(resolve(VideoProjection::Auto, &d), Ok(true));
        assert_eq!(resolve(VideoProjection::Perspective, &d), Ok(false));
    }

    #[test]
    fn ratio_without_metadata_requires_choice() {
        let value = serde_json::json!({
            "streams": [{ "codec_type": "video", "width": 2048, "height": 1024 }]
        });
        let d = detect_ffprobe_json(&value, Path::new("clip.mp4"));
        assert!(d.supported_erp && d.requires_choice && !d.confirmed_erp);
        assert!(resolve(VideoProjection::Auto, &d).is_err());
        assert_eq!(resolve(VideoProjection::Equirectangular, &d), Ok(true));
        assert_eq!(resolve(VideoProjection::Perspective, &d), Ok(false));
    }

    #[test]
    fn stereo_and_rotated_panorama_are_rejected() {
        let stereo = serde_json::json!({
            "streams": [{
                "codec_type": "video", "width": 4096, "height": 2048,
                "side_data_list": [
                    { "side_data_type": "Spherical", "projection": "equirectangular" },
                    { "side_data_type": "Stereo", "type": "Top and Bottom" }
                ]
            }]
        });
        let d = detect_ffprobe_json(&stereo, Path::new("clip.mp4"));
        assert!(d.unsupported && !d.supported_erp);
        assert!(resolve(VideoProjection::Equirectangular, &d).is_err());

        let rotated = serde_json::json!({
            "streams": [{
                "codec_type": "video", "width": 4096, "height": 2048,
                "side_data_list": [
                    { "side_data_type": "Spherical", "projection": "equirectangular" },
                    { "side_data_type": "Display Matrix", "rotation": 90 }
                ]
            }]
        });
        let d = detect_ffprobe_json(&rotated, Path::new("clip.mp4"));
        assert!(d.unsupported && !d.supported_erp);
    }

    #[test]
    fn config_matches_ooosplat_quality_caps() {
        let fast = PanoramaConfig::from_quality(Quality::Fast, 5760).unwrap();
        assert_eq!((fast.sfm_width, fast.sfm_height, fast.face_size), (2048, 1024, 512));
        let balanced = PanoramaConfig::from_quality(Quality::Balanced, 3000).unwrap();
        assert_eq!((balanced.sfm_width, balanced.sfm_height, balanced.face_size), (3000, 1500, 750));
        let fine = PanoramaConfig::from_quality(Quality::Fine, 5120).unwrap();
        assert_eq!((fine.sfm_width, fine.sfm_height, fine.face_size), (4096, 2048, 1024));
        assert!(PanoramaConfig::from_quality(Quality::Fast, 48).is_err());
    }

    fn write_fake_erp_model(model: &Path) {
        fs::create_dir_all(model).unwrap();
        let mut c = File::create(model.join("cameras.bin")).unwrap();
        c.write_all(&1u64.to_le_bytes()).unwrap();
        c.write_all(&1u32.to_le_bytes()).unwrap();
        c.write_all(&17i32.to_le_bytes()).unwrap();
        for v in [64u64, 32u64] {
            c.write_all(&v.to_le_bytes()).unwrap();
        }
        for v in [64f64, 32f64] {
            c.write_all(&v.to_le_bytes()).unwrap();
        }
        let mut im = File::create(model.join("images.bin")).unwrap();
        im.write_all(&1u64.to_le_bytes()).unwrap();
        im.write_all(&7u32.to_le_bytes()).unwrap();
        for v in [1f64, 0., 0., 0., 0., 0., 0.] {
            im.write_all(&v.to_le_bytes()).unwrap();
        }
        im.write_all(&1u32.to_le_bytes()).unwrap();
        im.write_all(b"vid01_0000000007.png\0").unwrap();
        im.write_all(&0u64.to_le_bytes()).unwrap();
        let mut p = File::create(model.join("points3D.bin")).unwrap();
        p.write_all(&1u64.to_le_bytes()).unwrap();
        let mut rec = [0u8; 43];
        rec[0] = 1;
        p.write_all(&rec).unwrap();
        p.write_all(&0u64.to_le_bytes()).unwrap();
    }

    #[test]
    fn training_cache_writes_six_pinhole_faces_per_pose() {
        let root = std::env::temp_dir().join(format!(
            "meshsplat-pano-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let frames = root.join("frames");
        let model = root.join("model");
        let out = root.join("cache");
        fs::create_dir_all(&frames).unwrap();
        write_fake_erp_model(&model);
        let mut img = image::RgbaImage::new(64, 32);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x * 4) as u8, (y * 8) as u8, 128, 255]);
        }
        img.save(frames.join("vid01_0000000007.png")).unwrap();
        let cfg = PanoramaConfig {
            version: CONVERSION_VERSION,
            sfm_width: 64,
            sfm_height: 32,
            face_size: 16,
            field_of_view_degrees: FOV_DEGREES,
        };
        let cancel = AtomicBool::new(false);
        let mut updates = 0;
        let faces = prepare_training_cache(&frames, &model, &out, &cfg, &cancel, |_, _| updates += 1)
            .unwrap();
        assert_eq!(faces, 6);
        assert_eq!(updates, 6);
        for (name, _) in FACES {
            let p = out
                .join("images")
                .join(format!("erp_0000000007_{name}.png"));
            assert!(p.is_file());
            assert_eq!(image::image_dimensions(p).unwrap(), (16, 16));
        }
        assert_eq!(fs::read_dir(out.join("images")).unwrap().count(), 6);
        let cam = read_single_camera(&out.join("sparse/0")).unwrap();
        assert_eq!((cam.model_id, cam.width, cam.height), (1, 16, 16));
        assert_eq!(cam.params, vec![focal(16), focal(16), 8., 8.]);
        let mut ib = fs::read(out.join("sparse/0/images.bin")).unwrap();
        assert_eq!(u64::from_le_bytes(ib[0..8].try_into().unwrap()), 6);
        ib.clear();
        let _ = fs::remove_dir_all(&root);
    }
}