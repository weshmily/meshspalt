//! 视口预览与点编辑。
//!
//! 1. 普通网格 PLY 在这里压成 MSPT 点云；高斯 PLY 保持原始记录交给前端，
//!    由 @playcanvas/splat-transform 转换、PlayCanvas 显示。两条路径都不重排顶点。
//! 2. `filter_ply`：前端删点后只回传下标，这里按原始记录逐字节搬运，
//!    保住 opacity / scale / rot / 完整球谐系数及面索引。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor, Read, Write};
use std::path::Path;

use crate::glb::{self, Element, Prop, Scalar};

/// 预览二进制：magic + version + count + flags + aabb[6] + positions + colors + [indices]
const MAGIC: u32 = 0x4D53_5054; // "MSPT"
/// v1 = 位置 + 颜色（点云），网格带三角面时 flags bit1 = 1，尾部追加 u32 三角面索引
const VERSION_POINTS: u32 = 1;
const FLAG_COLOR: u32 = 1;
const FLAG_FACES: u32 = 2;
/// 4+4+4+4 + 6*4 = 40 字节
pub const HEADER_BYTES: usize = 40;

/// 把普通 ply 打成视口用的 MSPT，高斯 ply 则原样返回。
/// 两条路径都保持顶点顺序，前端删点下标能直接对应回源文件。
pub fn build_preview(path: &Path) -> Result<Vec<u8>, String> {
    if let Some(buf) = build_gaussian_preview(path)? {
        return Ok(buf);
    }
    let mesh = glb::read_ply(path)?;
    let n = mesh.vertex_count;
    let has_color = mesh.colors.is_some();
    let has_faces = mesh.indices.len() >= 3;
    let mut flags = 0u32;
    if has_color {
        flags |= FLAG_COLOR;
    }
    if has_faces {
        flags |= FLAG_FACES;
    }

    let mut out: Vec<u8> = Vec::with_capacity(
        HEADER_BYTES + n * 15 + if has_faces { mesh.indices.len() * 4 } else { 0 },
    );
    let push_u32 = |v: u32, out: &mut Vec<u8>| out.extend_from_slice(&v.to_le_bytes());
    push_u32(MAGIC, &mut out);
    push_u32(VERSION_POINTS, &mut out);
    push_u32(n as u32, &mut out);
    push_u32(flags, &mut out);

    // 位置：COLMAP/Open3D 的 Y 朝下，切片器用的是 (x, -z, y)，视口跟它对齐，
    // 这样高斯和网格在同一个视角下是重合的
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    let mut pos = Vec::with_capacity(n * 12);
    for i in 0..n {
        let x = mesh.positions[i * 3];
        let y = mesh.positions[i * 3 + 1];
        let z = mesh.positions[i * 3 + 2];
        let p = [x, -z, y];
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
        for v in p {
            pos.extend_from_slice(&v.to_le_bytes());
        }
    }
    if n == 0 {
        min = [0.0; 3];
        max = [0.0; 3];
    }
    for v in [min[0], min[1], min[2], max[0], max[1], max[2]] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    debug_assert_eq!(out.len(), HEADER_BYTES);
    out.extend_from_slice(&pos);
    if let Some(c) = &mesh.colors {
        out.extend_from_slice(&c[..n * 3]);
    }
    if has_faces {
        for idx in &mesh.indices {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }
    Ok(out)
}

/// 带进度回调的预览构建：`cb(0..1, 阶段说明)`。
pub fn build_preview_with_progress(
    path: &Path,
    cb: &mut dyn FnMut(f64, &str),
) -> Result<Vec<u8>, String> {
    cb(0.02, "读取文件");
    if is_gaussian_ply(path) {
        let meta = fs::metadata(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
        let total = meta.len().max(1);
        let mut file = File::open(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
        let mut buf = Vec::with_capacity(meta.len() as usize);
        let mut chunk = vec![0u8; 1024 * 1024];
        let mut read_total = 0u64;
        let mut last_pct = 0u64;
        loop {
            let n = file
                .read(&mut chunk)
                .map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            read_total += n as u64;
            let p = (read_total as f64 / total as f64).min(1.0);
            let pct = (p * 100.0) as u64;
            if pct >= last_pct + 4 || read_total >= total {
                last_pct = pct;
                cb(0.02 + 0.85 * p, &format!("读取高斯 PLY {pct}%"));
            }
        }
        // 校验头与数据段，避免把半截文件送进浏览器后才报错
        let lay = layout(&buf)?;
        let vend = lay.data_start + lay.vstride * lay.vertex.count;
        if buf.len() < vend {
            return Err("ply 数据段比头里声明的小，文件可能被截断了".into());
        }
        cb(0.9, "准备传输到视口");
        return Ok(buf);
    }
    cb(0.08, "读取网格 PLY");
    let out = build_preview(path)?;
    cb(0.9, "准备传输到视口");
    Ok(out)
}

fn is_gaussian_ply(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = vec![0u8; 8192];
    let mut len = 0usize;
    while len < head.len() {
        match file.read(&mut head[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => len += n,
        }
    }
    let text = String::from_utf8_lossy(&head[..len]);
    match text.find("end_header") {
        Some(end) => text[..end].contains("f_dc_0"),
        None => text.contains("f_dc_0"),
    }
}

/// 识别高斯 PLY 并原样交给前端。
///
/// 浏览器中的 @playcanvas/splat-transform 负责转换，PlayCanvas 负责显示；
/// 这里不重排记录，前端也关闭 Morton 重排，编辑下标仍直接对应源 PLY。
fn build_gaussian_preview(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let buf = fs::read(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
    let lay = layout(&buf)?;
    let mut offsets: HashMap<&str, Scalar> = HashMap::new();
    for p in &lay.vertex.props {
        match p {
            Prop::Scalar(name, ty) => {
                offsets.insert(name.as_str(), *ty);
            }
            Prop::List(..) => return Ok(None),
        }
    }
    // scale_2 可以缺失（原生 2DGS），其余核心属性必须都是 f32。
    for name in [
        "x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0", "scale_1", "rot_0",
        "rot_1", "rot_2", "rot_3",
    ] {
        if offsets.get(name) != Some(&Scalar::F32) {
            return Ok(None);
        }
    }
    let vend = lay.data_start + lay.vstride * lay.vertex.count;
    if buf.len() < vend {
        return Err("ply 数据段比头里声明的小，文件可能被截断了".into());
    }
    Ok(Some(buf))
}
/// 高斯点云的场景对角线长度（米）。
///
/// 出网格的体素必须跟场景尺度挂钩：同一套 5 mm 参数，在 3 米的桌面小件上很合适，
/// 换到 20 米的输电杆塔就会把 Open3D 的体素哈希吃到几十 GB 然后 bad_alloc。
pub fn splat_diag(path: &Path) -> Option<f64> {
    let mesh = glb::read_ply(path).ok()?;
    let n = mesh.vertex_count;
    if n == 0 {
        return None;
    }
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for i in 0..n {
        for k in 0..3 {
            let v = mesh.positions[i * 3 + k];
            min[k] = min[k].min(v);
            max[k] = max[k].max(v);
        }
    }
    let dx = (max[0] - min[0]) as f64;
    let dy = (max[1] - min[1]) as f64;
    let dz = (max[2] - min[2]) as f64;
    Some((dx * dx + dy * dy + dz * dz).sqrt())
}

/// 结构：仅支持「vertex + face」两段、顶点属性全是标量的 binary_little_endian ply
/// —— 这正是 2DGS 训练结果和 Open3D 网格的格式。
struct Layout {
    data_start: usize,
    vertex: Element,
    face: Option<Element>,
    /// 顶点记录字节数
    vstride: usize,
    /// 面记录里 list 之前的标量字节数（Open3D 是 0）
    fprefix: usize,
    fcount_ty: Scalar,
    fitem_ty: Scalar,
}

fn layout(buf: &[u8]) -> Result<Layout, String> {
    let end = buf
        .windows(11)
        .position(|w| w == b"end_header\n")
        .map(|p| p + 11)
        .ok_or_else(|| "ply 头里找不到 end_header".to_string())?;
    let head = &buf[..end];
    let mut r = BufReader::new(Cursor::new(head));
    let (format, elements, _) = glb::header(&mut r)?;
    if format != "binary_little_endian" {
        return Err(format!(
            "编辑保存只支持 binary_little_endian，这份是 {format}"
        ));
    }
    let vertex = elements
        .iter()
        .find(|e| e.name == "vertex")
        .ok_or("ply 里没有 vertex 元素")?;
    let mut vstride = 0usize;
    for p in &vertex.props {
        match p {
            Prop::Scalar(_, t) => vstride += t.size(),
            Prop::List(..) => return Err("vertex 上有 list 属性，暂不支持编辑".into()),
        }
    }
    let mut fprefix = 0usize;
    let mut fcount_ty = Scalar::U8;
    let mut fitem_ty = Scalar::U32;
    let face = elements.iter().find(|e| e.name == "face").cloned();
    if let Some(f) = &face {
        let mut seen_list = false;
        for p in &f.props {
            match p {
                Prop::Scalar(_, t) => {
                    if seen_list {
                        return Err("face 的 list 后面还有标量属性，暂不支持".into());
                    }
                    fprefix += t.size();
                }
                Prop::List(ct, it, _) => {
                    seen_list = true;
                    fcount_ty = *ct;
                    fitem_ty = *it;
                }
            }
        }
    }
    Ok(Layout {
        data_start: end,
        vertex: vertex.clone(),
        face,
        vstride,
        fprefix,
        fcount_ty,
        fitem_ty,
    })
}

fn read_u32(ty: Scalar, b: &[u8]) -> u32 {
    match ty {
        Scalar::U8 => b[0] as u32,
        Scalar::I8 => b[0] as i8 as u32,
        Scalar::U16 => u16::from_le_bytes([b[0], b[1]]) as u32,
        Scalar::I16 => i16::from_le_bytes([b[0], b[1]]) as u32,
        Scalar::U32 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        Scalar::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u32,
        Scalar::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u32,
        Scalar::F64 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as u32,
    }
}

fn write_u32(ty: Scalar, v: u32, out: &mut Vec<u8>) {
    match ty.size() {
        1 => out.push(v as u8),
        2 => out.extend_from_slice(&(v as u16).to_le_bytes()),
        4 => out.extend_from_slice(&v.to_le_bytes()),
        other => panic!("面索引类型宽度 {other} 不认识"),
    }
}

/// 从 ply 里剔掉 `removed` 这些顶点，写到 `dst`。
/// 顶点按原始字节搬运（属性一个不丢），面按新下标重映射，退化面直接丢掉。
/// 返回 (保留顶点数, 保留面数, 实际删掉的点数)。
pub fn filter_ply(
    src: &Path,
    dst: &Path,
    removed: &[u32],
) -> Result<(usize, usize, usize), String> {
    let mut file = File::open(src).map_err(|e| format!("打开 {} 失败：{e}", src.display()))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| format!("读 ply 失败：{e}"))?;
    let lay = layout(&buf)?;

    let vcount = lay.vertex.count;
    let mut drop = vec![false; vcount];
    let mut dropped = 0usize;
    for &i in removed {
        let i = i as usize;
        if i < vcount && !drop[i] {
            drop[i] = true;
            dropped += 1;
        }
    }
    if dropped == 0 {
        return Err("没有要删的点".into());
    }

    // 旧下标 → 新下标
    let mut remap = vec![u32::MAX; vcount];
    let mut kept = 0u32;
    for i in 0..vcount {
        if !drop[i] {
            remap[i] = kept;
            kept += 1;
        }
    }

    // 顶点原始记录：整段搬
    let vstart = lay.data_start;
    let vend = vstart + lay.vstride * vcount;
    if buf.len() < vend {
        return Err("ply 数据段比头里声明的小，文件可能被截断了".into());
    }
    let mut verts = Vec::with_capacity(lay.vstride * kept as usize);
    for i in 0..vcount {
        if !drop[i] {
            let s = vstart + i * lay.vstride;
            verts.extend_from_slice(&buf[s..s + lay.vstride]);
        }
    }

    // 面：读原来的面，重映射后重写
    let mut faces: Vec<u8> = Vec::new();
    let mut out_face_count = 0usize;
    if let Some(face) = &lay.face {
        let isz = lay.fitem_ty.size();
        let mut off = vend;
        let mut idx: Vec<u32> = Vec::new();
        for _ in 0..face.count {
            if off + lay.fprefix + lay.fcount_ty.size() > buf.len() {
                return Err("面数据比头里声明的短，文件可能被截断了".into());
            }
            off += lay.fprefix;
            let n = read_u32(lay.fcount_ty, &buf[off..]) as usize;
            off += lay.fcount_ty.size();
            if off + n * isz > buf.len() {
                return Err("面索引越界，文件可能被截断了".into());
            }
            idx.clear();
            for k in 0..n {
                let old = read_u32(lay.fitem_ty, &buf[off + k * isz..]) as usize;
                if old < vcount && remap[old] != u32::MAX {
                    idx.push(remap[old]);
                }
            }
            off += n * isz;
            if idx.len() >= 3 {
                write_u32(lay.fcount_ty, idx.len() as u32, &mut faces);
                for &v in &idx {
                    write_u32(lay.fitem_ty, v, &mut faces);
                }
                out_face_count += 1;
            }
        }
    }

    // 头：照抄原头，只改两个 count
    let head_text = String::from_utf8_lossy(&buf[..lay.data_start]).to_string();
    let mut head_out = String::with_capacity(head_text.len() + 32);
    for line in head_text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("element ") {
            let mut it = rest.split_whitespace();
            let name = it.next().unwrap_or("");
            if name == "vertex" {
                head_out.push_str(&format!("element vertex {kept}\n"));
                continue;
            }
            if name == "face" {
                if lay.face.is_some() {
                    head_out.push_str(&format!("element face {out_face_count}\n"));
                }
                continue;
            }
        }
        if t == "end_header" {
            head_out.push_str("end_header\n");
            continue;
        }
        head_out.push_str(line);
        head_out.push('\n');
    }

    if let Some(dir) = dst.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
    }
    let mut w = std::io::BufWriter::new(
        File::create(dst).map_err(|e| format!("写 {} 失败：{e}", dst.display()))?,
    );
    w.write_all(head_out.as_bytes())
        .and_then(|_| w.write_all(&verts))
        .and_then(|_| w.write_all(&faces))
        .and_then(|_| w.flush())
        .map_err(|e| format!("写 ply 失败：{e}"))?;
    Ok((kept as usize, out_face_count, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用 `MS_PLY/MS_OUT` 环境变量验证真实高斯 PLY 原样透传。
    #[test]
    #[ignore]
    fn dump_preview() {
        let src = std::env::var("MS_PLY").expect("要 MS_PLY");
        let dst = std::env::var("MS_OUT").expect("要 MS_OUT");
        let original = fs::read(&src).expect("读源 PLY 失败");
        let bytes = build_preview(Path::new(&src)).expect("读高斯预览失败");
        assert_eq!(bytes, original);
        assert!(bytes.starts_with(b"ply\n"));
        fs::write(&dst, &bytes).expect("写预览失败");
        println!("原样写出 {} 字节", bytes.len());
    }
}

