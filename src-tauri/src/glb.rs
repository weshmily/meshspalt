//! PLY → GLB。
//!
//! 只做一件事：把 2DGS / Open3D 融合出来的带顶点色三角网格，转成 Cesium、
//! three.js、Blender 都能直接打开的 glb（单 mesh、顶点色、无贴图）。
//! 不做 Draco/meshopt —— 体积优先时后面再接 model-editor-rs 的编码器。
//!
//! 支持 binary_little_endian（Open3D 默认）和 ascii 两种 ply；
//! 顶点属性认 x/y/z、nx/ny/nz、red/green/blue（也认 r/g/b），面认
//! `vertex_indices` / `vertex_index` 的 list，超过三边的按扇形三角化。

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "char" | "int8" => Scalar::I8,
            "uchar" | "uint8" => Scalar::U8,
            "short" | "int16" => Scalar::I16,
            "ushort" | "uint16" => Scalar::U16,
            "int" | "int32" => Scalar::I32,
            "uint" | "uint32" => Scalar::U32,
            "float" | "float32" => Scalar::F32,
            "double" | "float64" => Scalar::F64,
            _ => return None,
        })
    }

    pub(crate) fn size(self) -> usize {
        match self {
            Scalar::I8 | Scalar::U8 => 1,
            Scalar::I16 | Scalar::U16 => 2,
            Scalar::I32 | Scalar::U32 | Scalar::F32 => 4,
            Scalar::F64 => 8,
        }
    }

    pub(crate) fn read(self, buf: &[u8]) -> f64 {
        match self {
            Scalar::I8 => buf[0] as i8 as f64,
            Scalar::U8 => buf[0] as f64,
            Scalar::I16 => i16::from_le_bytes([buf[0], buf[1]]) as f64,
            Scalar::U16 => u16::from_le_bytes([buf[0], buf[1]]) as f64,
            Scalar::I32 => i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as f64,
            Scalar::U32 => u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as f64,
            Scalar::F32 => f32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as f64,
            Scalar::F64 => f64::from_le_bytes([
                buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
            ]),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Prop {
    Scalar(String, Scalar),
    List(Scalar, Scalar, String),
}

impl Prop {
    pub(crate) fn name(&self) -> &str {
        match self {
            Prop::Scalar(n, _) => n,
            Prop::List(_, _, n) => n,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Element {
    pub(crate) name: String,
    pub(crate) count: usize,
    pub(crate) props: Vec<Prop>,
}

pub struct PlyMesh {
    /// xyz 交错，长度 = 顶点数 * 3
    pub positions: Vec<f32>,
    pub normals: Option<Vec<f32>>,
    /// rgb 交错 u8，长度 = 顶点数 * 3
    pub colors: Option<Vec<u8>>,
    pub indices: Vec<u32>,
    pub vertex_count: usize,
    pub tri_count: usize,
    /// [minx,miny,minz,maxx,maxy,maxz]，空网格返回全 0
    pub aabb: [f64; 6],
}

pub(crate) fn header<R: Read>(
    r: &mut BufReader<R>,
) -> Result<(String, Vec<Element>, String), String> {
    let mut format = String::new();
    let mut elements: Vec<Element> = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = r
            .read_line(&mut line)
            .map_err(|e| format!("读 ply 头失败：{e}"))?;
        if n == 0 {
            return Err("ply 头不完整（没读到 end_header）".into());
        }
        let t = line.trim();
        if t == "end_header" {
            break;
        }
        if t.is_empty() || t.starts_with("comment") || t.starts_with("obj_info") {
            continue;
        }
        let parts: Vec<&str> = t.split_whitespace().collect();
        match parts.first().copied() {
            Some("ply") => {}
            Some("format") => format = parts.get(1).unwrap_or(&"").to_string(),
            Some("element") => {
                let name = parts.get(1).unwrap_or(&"unknown").to_string();
                let count: usize = parts
                    .get(2)
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("element {name} 的个数读不出来"))?;
                elements.push(Element {
                    name,
                    count,
                    props: Vec::new(),
                });
            }
            Some("property") => {
                let el = elements
                    .last_mut()
                    .ok_or_else(|| "ply 头里 property 出现在 element 之前".to_string())?;
                if parts.get(1) == Some(&"list") {
                    let ct = Scalar::parse(parts.get(2).copied().unwrap_or(""))
                        .ok_or_else(|| format!("不认识的 list 计数类型：{parts:?}"))?;
                    let it = Scalar::parse(parts.get(3).copied().unwrap_or(""))
                        .ok_or_else(|| format!("不认识的 list 元素类型：{parts:?}"))?;
                    let name = parts.get(4).unwrap_or(&"list").to_string();
                    el.props.push(Prop::List(ct, it, name));
                } else {
                    let st = Scalar::parse(parts.get(1).copied().unwrap_or(""))
                        .ok_or_else(|| format!("不认识的属性类型：{parts:?}"))?;
                    let name = parts.get(2).unwrap_or(&"prop").to_string();
                    el.props.push(Prop::Scalar(name.into(), st));
                }
            }
            _ => {}
        }
    }
    Ok((format, elements, String::new()))
}

fn index_of(props: &[Prop], names: &[&str]) -> Option<usize> {
    props
        .iter()
        .position(|p| names.iter().any(|n| p.name().eq_ignore_ascii_case(n)))
}

pub fn read_ply(path: &Path) -> Result<PlyMesh, String> {
    let file = File::open(path).map_err(|e| format!("打开 {} 失败：{e}", path.display()))?;
    let mut r = BufReader::with_capacity(1 << 20, file);
    let (format, elements, _) = header(&mut r)?;
    let binary = match format.as_str() {
        "binary_little_endian" => true,
        "ascii" => false,
        other => return Err(format!("暂不支持 ply 格式：{other}")),
    };

    let mut positions: Vec<f32> = Vec::new();
    let mut normals: Option<Vec<f32>> = None;
    let mut colors: Option<Vec<u8>> = None;
    let mut indices: Vec<u32> = Vec::new();
    let mut aabb = [f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN];

    for el in &elements {
        if el.name == "vertex" {
            let ix = index_of(&el.props, &["x"]).ok_or("ply 顶点没有 x")?;
            let iy = index_of(&el.props, &["y"]).ok_or("ply 顶点没有 y")?;
            let iz = index_of(&el.props, &["z"]).ok_or("ply 顶点没有 z")?;
            let inx = index_of(&el.props, &["nx", "normal_x"]);
            let iny = index_of(&el.props, &["ny", "normal_y"]);
            let inz = index_of(&el.props, &["nz", "normal_z"]);
            let icr = index_of(&el.props, &["red", "r", "diffuse_red"]);
            let icg = index_of(&el.props, &["green", "g", "diffuse_green"]);
            let icb = index_of(&el.props, &["blue", "b", "diffuse_blue"]);
            let has_normal = inx.is_some() && iny.is_some() && inz.is_some();
            // 2DGS / 3DGS 训练出来的 ply 没有 rgb，只有球谐直流项 f_dc_0..2。
            // 颜色 = 0.5 + SH_C0 * f_dc，否则高斯点会全黑。
            const SH_C0: f64 = 0.282_094_791_773_878_14;
            let idc = index_of(&el.props, &["f_dc_0"]);
            let idc1 = index_of(&el.props, &["f_dc_1"]);
            let idc2 = index_of(&el.props, &["f_dc_2"]);
            let has_sh = !(icr.is_some() && icg.is_some() && icb.is_some())
                && idc.is_some()
                && idc1.is_some()
                && idc2.is_some();
            let shade = |v: f64| -> u8 { ((0.5 + SH_C0 * v).clamp(0.0, 1.0) * 255.0) as u8 };
            let has_color = (icr.is_some() && icg.is_some() && icb.is_some()) || has_sh;

            positions.reserve(el.count * 3);
            if has_normal {
                normals = Some(Vec::with_capacity(el.count * 3));
            }
            if has_color {
                colors = Some(Vec::with_capacity(el.count * 3));
            }

            if binary {
                // 顶点属性都是标量，整条记录可以直接按固定 stride 读
                let mut offsets = Vec::with_capacity(el.props.len());
                let mut stride = 0usize;
                for p in &el.props {
                    match p {
                        Prop::Scalar(_, t) => {
                            offsets.push((stride, *t));
                            stride += t.size();
                        }
                        Prop::List(..) => {
                            return Err("vertex 元素上有 list 属性，这种情况不支持".into())
                        }
                    }
                }
                let mut rec = vec![0u8; stride];
                for _ in 0..el.count {
                    r.read_exact(&mut rec)
                        .map_err(|e| format!("读顶点数据失败：{e}"))?;
                    let get = |i: usize| offsets[i].1.read(&rec[offsets[i].0..]);
                    let x = get(ix) as f32;
                    let y = get(iy) as f32;
                    let z = get(iz) as f32;
                    positions.extend_from_slice(&[x, y, z]);
                    if has_normal {
                        let n = normals.as_mut().unwrap();
                        n.push(get(inx.unwrap()) as f32);
                        n.push(get(iny.unwrap()) as f32);
                        n.push(get(inz.unwrap()) as f32);
                    }
                    if has_color {
                        let c = colors.as_mut().unwrap();
                        if has_sh {
                            c.push(shade(get(idc.unwrap())));
                            c.push(shade(get(idc1.unwrap())));
                            c.push(shade(get(idc2.unwrap())));
                        } else {
                            c.push(get(icr.unwrap()).clamp(0.0, 255.0) as u8);
                            c.push(get(icg.unwrap()).clamp(0.0, 255.0) as u8);
                            c.push(get(icb.unwrap()).clamp(0.0, 255.0) as u8);
                        }
                    }
                    aabb[0] = aabb[0].min(x as f64);
                    aabb[1] = aabb[1].min(y as f64);
                    aabb[2] = aabb[2].min(z as f64);
                    aabb[3] = aabb[3].max(x as f64);
                    aabb[4] = aabb[4].max(y as f64);
                    aabb[5] = aabb[5].max(z as f64);
                }
            } else {
                for _ in 0..el.count {
                    let mut line = String::new();
                    r.read_line(&mut line)
                        .map_err(|e| format!("读文本顶点失败：{e}"))?;
                    let nums: Vec<&str> = line.split_whitespace().collect();
                    let f = |i: usize| {
                        nums.get(i)
                            .and_then(|s| s.parse::<f64>().ok())
                            .unwrap_or(0.0)
                    };
                    let x = f(ix);
                    let y = f(iy);
                    let z = f(iz);
                    positions.extend_from_slice(&[x as f32, y as f32, z as f32]);
                    if has_normal {
                        let n = normals.as_mut().unwrap();
                        n.push(f(inx.unwrap()) as f32);
                        n.push(f(iny.unwrap()) as f32);
                        n.push(f(inz.unwrap()) as f32);
                    }
                    if has_color {
                        let c = colors.as_mut().unwrap();
                        if has_sh {
                            c.push(shade(f(idc.unwrap())));
                            c.push(shade(f(idc1.unwrap())));
                            c.push(shade(f(idc2.unwrap())));
                        } else {
                            c.push(f(icr.unwrap()).clamp(0.0, 255.0) as u8);
                            c.push(f(icg.unwrap()).clamp(0.0, 255.0) as u8);
                            c.push(f(icb.unwrap()).clamp(0.0, 255.0) as u8);
                        }
                    }
                    aabb[0] = aabb[0].min(x);
                    aabb[1] = aabb[1].min(y);
                    aabb[2] = aabb[2].min(z);
                    aabb[3] = aabb[3].max(x);
                    aabb[4] = aabb[4].max(y);
                    aabb[5] = aabb[5].max(z);
                }
            }
        } else if el.name == "face" {
            let face_idx = el
                .props
                .iter()
                .position(|p| matches!(p, Prop::List(..)))
                .ok_or("face 元素上没有 list 属性")?;
            if binary {
                for _ in 0..el.count {
                    // 按属性顺序读：list 之前的标量先跳过
                    for (i, p) in el.props.iter().enumerate() {
                        if i == face_idx {
                            let Prop::List(ct, it, _) = p else {
                                unreachable!()
                            };
                            let mut cbuf = vec![0u8; ct.size()];
                            r.read_exact(&mut cbuf)
                                .map_err(|e| format!("读面个数失败：{e}"))?;
                            let n = ct.read(&cbuf) as usize;
                            let mut ibuf = vec![0u8; it.size() * n];
                            r.read_exact(&mut ibuf)
                                .map_err(|e| format!("读面索引失败：{e}"))?;
                            let mut v: Vec<u32> = Vec::with_capacity(n);
                            for k in 0..n {
                                v.push(it.read(&ibuf[k * it.size()..]) as u32);
                            }
                            // 扇形三角化，pcd 导出的多边形面也能吃
                            for k in 1..v.len().saturating_sub(1) {
                                indices.push(v[0]);
                                indices.push(v[k]);
                                indices.push(v[k + 1]);
                            }
                        } else if let Prop::Scalar(_, t) = p {
                            let mut skip = vec![0u8; t.size()];
                            r.read_exact(&mut skip)
                                .map_err(|e| format!("跳读面属性失败：{e}"))?;
                        }
                    }
                }
            } else {
                for _ in 0..el.count {
                    let mut line = String::new();
                    r.read_line(&mut line)
                        .map_err(|e| format!("读文本面失败：{e}"))?;
                    let nums: Vec<u32> = line
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u32>().ok())
                        .collect();
                    // 第一个数是顶点数，后面是索引
                    if nums.len() >= 4 {
                        let n = nums[0] as usize;
                        let v = &nums[1..1 + n.min(nums.len() - 1)];
                        for k in 1..v.len().saturating_sub(1) {
                            indices.push(v[0]);
                            indices.push(v[k]);
                            indices.push(v[k + 1]);
                        }
                    }
                }
            }
        } else if binary {
            // 其它 element（相机、边之类）整体跳过
            let mut stride = 0usize;
            let mut has_list = false;
            for p in &el.props {
                match p {
                    Prop::Scalar(_, t) => stride += t.size(),
                    Prop::List(..) => has_list = true,
                }
            }
            if !has_list {
                let mut skip = vec![0u8; stride * el.count];
                r.read_exact(&mut skip)
                    .map_err(|e| format!("跳过 {0} 失败：{e}", el.name))?;
            } else {
                return Err(format!("暂不支持带 list 的 {} 元素", el.name));
            }
        }
    }

    let vertex_count = positions.len() / 3;
    if vertex_count == 0 {
        return Err("ply 里没有顶点".into());
    }
    if aabb[0] > aabb[3] {
        aabb = [0.0; 6];
    }
    Ok(PlyMesh {
        tri_count: indices.len() / 3,
        positions,
        normals,
        colors,
        indices,
        vertex_count,
        aabb,
    })
}

fn pad4(v: &mut Vec<u8>, fill: u8) {
    while v.len() % 4 != 0 {
        v.push(fill);
    }
}

/// 写单 mesh 单 primitive 的 glb（顶点色 + 法线，无贴图）
pub fn write_glb(mesh: &PlyMesh, path: &Path) -> Result<(), String> {
    let vcount = mesh.vertex_count;
    let icount = mesh.indices.len();

    let mut bin: Vec<u8> = Vec::with_capacity(vcount * 40 + icount * 4);
    let mut views: Vec<String> = Vec::new();
    let mut accessors: Vec<String> = Vec::new();

    let pos_offset = bin.len();
    for v in &mesh.positions {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    views.push(format!(
        r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
        pos_offset,
        vcount * 12
    ));
    accessors.push(format!(
        r#"{{"bufferView":0,"componentType":5126,"count":{},"type":"VEC3","min":[{},{},{}],"max":[{},{},{}]}}"#,
        vcount, mesh.aabb[0], mesh.aabb[1], mesh.aabb[2], mesh.aabb[3], mesh.aabb[4], mesh.aabb[5]
    ));

    let mut attrs = String::from(r#""POSITION":0"#);
    let mut next_view = 1;
    let mut next_acc = 1;

    if let Some(n) = &mesh.normals {
        pad4(&mut bin, 0);
        let off = bin.len();
        for v in n {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            off,
            vcount * 12
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC3"}}"#,
            next_view, vcount
        ));
        attrs.push_str(&format!(r#","NORMAL":{}"#, next_acc));
        next_view += 1;
        next_acc += 1;
    }

    if let Some(c) = &mesh.colors {
        pad4(&mut bin, 0);
        let off = bin.len();
        // RGBA，alpha 固定 255：4 字节对齐，比 VEC3 更省心
        for i in 0..vcount {
            bin.extend_from_slice(&[c[i * 3], c[i * 3 + 1], c[i * 3 + 2], 255]);
        }
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            off,
            vcount * 4
        ));
        accessors.push(format!(
            r#"{{"bufferView":{},"componentType":5121,"normalized":true,"count":{},"type":"VEC4"}}"#,
            next_view, vcount
        ));
        attrs.push_str(&format!(r#","COLOR_0":{}"#, next_acc));
        next_view += 1;
        next_acc += 1;
    }

    pad4(&mut bin, 0);
    let idx_offset = bin.len();
    for i in &mesh.indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    views.push(format!(
        r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
        idx_offset,
        icount * 4
    ));
    accessors.push(format!(
        r#"{{"bufferView":{},"componentType":5125,"count":{},"type":"SCALAR"}}"#,
        next_view, icount
    ));
    let idx_acc = next_acc;
    let _ = next_acc;

    let json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"MeshSplat"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0,"name":"MeshSplat"}}],"meshes":[{{"primitives":[{{"attributes":{{{attrs}}},"indices":{idx_acc},"material":0,"mode":4}}]}}],"materials":[{{"name":"scan","pbrMetallicRoughness":{{"baseColorFactor":[1,1,1,1],"metallicFactor":0,"roughnessFactor":0.9}},"doubleSided":true}}],"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#,
        accessors.join(","),
        views.join(","),
        bin.len()
    );

    let mut json_bytes = json.into_bytes();
    pad4(&mut json_bytes, b' ');
    pad4(&mut bin, 0);

    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out: Vec<u8> = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建导出目录失败：{e}"))?;
    }
    let mut f = File::create(path).map_err(|e| format!("建 {} 失败：{e}", path.display()))?;
    f.write_all(&out).map_err(|e| format!("写 glb 失败：{e}"))?;
    Ok(())
}

/// 给无法线的网格（Open3D TSDF 就是不写法线的）按面积加权平均算顶点法线。
/// 平均法线会让硬边变糊，但扫描网格本来就没有硬边，够用而且省一次拆分。
fn compute_normals(mesh: &mut PlyMesh) {
    let vc = mesh.vertex_count;
    let mut n = vec![0.0f32; vc * 3];
    let p = &mesh.positions;
    for t in mesh.indices.chunks_exact(3) {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        if a >= vc || b >= vc || c >= vc {
            continue;
        }
        let (ax, ay, az) = (p[a * 3], p[a * 3 + 1], p[a * 3 + 2]);
        let ux = p[b * 3] - ax;
        let uy = p[b * 3 + 1] - ay;
        let uz = p[b * 3 + 2] - az;
        let vx = p[c * 3] - ax;
        let vy = p[c * 3 + 1] - ay;
        let vz = p[c * 3 + 2] - az;
        // 叉积长度 = 2 倍三角面积，天然按面积加权
        let nx = uy * vz - uz * vy;
        let ny = uz * vx - ux * vz;
        let nz = ux * vy - uy * vx;
        for k in [a, b, c] {
            n[k * 3] += nx;
            n[k * 3 + 1] += ny;
            n[k * 3 + 2] += nz;
        }
    }
    for i in (0..n.len()).step_by(3) {
        let len = (n[i] * n[i] + n[i + 1] * n[i + 1] + n[i + 2] * n[i + 2]).sqrt();
        if len > 1e-12 {
            n[i] /= len;
            n[i + 1] /= len;
            n[i + 2] /= len;
        } else {
            // 退化顶点给个朝上的兜底，免得渲染器碰到 NaN
            n[i] = 0.0;
            n[i + 1] = 1.0;
            n[i + 2] = 0.0;
        }
    }
    mesh.normals = Some(n);
}

/// COLMAP / 2DGS 的世界系是 Y-down、Z-forward，glTF 是 Y-up。
/// 这里用的换算和切片器（tiler，见高斯瓦片里的 node matrix）一模一样：
/// `(x, y, z) → (x, -z, y)`，即绕 X 轴 -90°，行列式 +1，绕序不用翻。
/// 必须跟切片器一致，否则合并 tileset 里高斯和网格会差 90°。
fn to_y_up(mesh: &mut PlyMesh) {
    let p = &mut mesh.positions;
    for i in (0..p.len()).step_by(3) {
        let y = p[i + 1];
        let z = p[i + 2];
        p[i + 1] = -z;
        p[i + 2] = y;
    }
    if let Some(n) = mesh.normals.as_mut() {
        for i in (0..n.len()).step_by(3) {
            let y = n[i + 1];
            let z = n[i + 2];
            n[i + 1] = -z;
            n[i + 2] = y;
        }
    }
    let a = mesh.aabb;
    mesh.aabb = [a[0], -a[5], a[1], a[3], -a[2], a[4]];
}

/// ply → glb 一步到位，返回 (顶点数, 三角数, glb 字节数, aabb)
pub fn ply_to_glb(src: &Path, dst: &Path) -> Result<(usize, usize, u64, [f64; 6]), String> {
    ply_to_glb_in(src, dst, [0.0; 3])
}

/// 同上，但把顶点整体平移 `shift`（Y-up 之后的世界平移）。
/// 切片器会把高斯点整体挪到它自己的原点，网格要跟着挪才对得上。
pub fn ply_to_glb_in(
    src: &Path,
    dst: &Path,
    shift: [f64; 3],
) -> Result<(usize, usize, u64, [f64; 6]), String> {
    let mut mesh = read_ply(src)?;
    if mesh.normals.is_none() {
        compute_normals(&mut mesh);
    }
    to_y_up(&mut mesh);
    if shift != [0.0; 3] {
        for i in (0..mesh.positions.len()).step_by(3) {
            mesh.positions[i] = (mesh.positions[i] as f64 + shift[0]) as f32;
            mesh.positions[i + 1] = (mesh.positions[i + 1] as f64 + shift[1]) as f32;
            mesh.positions[i + 2] = (mesh.positions[i + 2] as f64 + shift[2]) as f32;
        }
        for k in 0..3 {
            mesh.aabb[k] += shift[k];
            mesh.aabb[k + 3] += shift[k];
        }
    }
    write_glb(&mesh, dst)?;
    let size = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
    Ok((mesh.vertex_count, mesh.tri_count, size, mesh.aabb))
}

/// ply 原始 aabb → Y-up 后的 aabb（(x, y, z) → (x, -z, y)）
pub fn yup_aabb(a: [f64; 6]) -> [f64; 6] {
    [a[0], -a[5], a[1], a[3], -a[2], a[4]]
}

/// 读 glb 里所有 POSITION 的 aabb。
/// 只用 JSON chunk 里的 accessor min/max，不解二进制，切片器产出的大瓦片也能秒读。
/// `use_node_matrix`：节点带旋转矩阵时要不要算进去（切片器的高斯瓦片带了，但那个旋转
/// 已经被 tileset 的 root transform 抵消，跟网格比较时必须按纯局部坐标比）。
pub fn glb_positions_aabb(path: &Path, use_node_matrix: bool) -> Option<[f64; 6]> {
    let raw = fs::read(path).ok()?;
    if raw.len() < 20 {
        return None;
    }
    let jlen = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    if raw.len() < 20 + jlen {
        return None;
    }
    let j: serde_json::Value = serde_json::from_slice(&raw[20..20 + jlen]).ok()?;
    let accs = j.get("accessors")?.as_array()?;
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    let mut any = false;

    let mut apply = |mn: &[f64], mx: &[f64], m: Option<&Vec<f64>>| {
        // 8 个角点过一遍矩阵（只支持 4x4 列主序 matrix 或直接忽略）
        let mut corners: Vec<[f64; 3]> = Vec::with_capacity(8);
        for i in 0..8 {
            let c = [
                if i & 1 == 0 { mn[0] } else { mx[0] },
                if i & 2 == 0 { mn[1] } else { mx[1] },
                if i & 4 == 0 { mn[2] } else { mx[2] },
            ];
            corners.push(match m {
                Some(mat) if mat.len() >= 16 => [
                    mat[0] * c[0] + mat[4] * c[1] + mat[8] * c[2] + mat[12],
                    mat[1] * c[0] + mat[5] * c[1] + mat[9] * c[2] + mat[13],
                    mat[2] * c[0] + mat[6] * c[1] + mat[10] * c[2] + mat[14],
                ],
                _ => c,
            });
        }
        for c in corners {
            for k in 0..3 {
                lo[k] = lo[k].min(c[k]);
                hi[k] = hi[k].max(c[k]);
            }
        }
    };

    for m in j.get("meshes")?.as_array()? {
        for p in m.get("primitives")?.as_array()? {
            let ai = p.get("attributes")?.get("POSITION")?.as_u64()? as usize;
            let a = accs.get(ai)?;
            let (mn, mx) = (a.get("min")?.as_array()?, a.get("max")?.as_array()?);
            if mn.len() < 3 || mx.len() < 3 {
                continue;
            }
            let f = |v: &[serde_json::Value], k: usize| {
                v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
            };
            let mn3 = [f(mn, 0), f(mn, 1), f(mn, 2)];
            let mx3 = [f(mx, 0), f(mx, 1), f(mx, 2)];
            // 场景里常见单个 node 带旋转矩阵；多 node 时退化成不看矩阵（盒会略大，够用）
            let mat = if use_node_matrix
                && j.get("nodes").and_then(|n| n.as_array()).map(|n| n.len()) == Some(1)
            {
                j["nodes"][0]
                    .get("matrix")
                    .and_then(|m| m.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_f64()).collect::<Vec<f64>>())
            } else {
                None
            };
            apply(&mn3, &mx3, mat.as_ref());
            any = true;
        }
    }
    if !any {
        return None;
    }
    Some([lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]])
}
