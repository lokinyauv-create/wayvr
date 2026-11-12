//! Loading of 3D controller models (OBJ + picture, glTF/GLB) into plain triangle lists.
//! The format is described in `controllers/README.md`. Created with Claude (AI).

use std::{collections::HashMap, path::Path};

use anyhow::{Context, bail};
use glam::{EulerRot, Mat3, Mat4, Quat, Vec2, Vec3};
use vulkano::{buffer::BufferContents, pipeline::graphics::vertex_input::Vertex};
use wlx_common::controller_models::HandSpec;

#[repr(C)]
#[derive(BufferContents, Vertex, Copy, Clone, Debug)]
pub struct MeshVertex {
    #[format(R32G32B32_SFLOAT)]
    pub pos: [f32; 3],
    #[format(R32G32B32_SFLOAT)]
    pub normal: [f32; 3],
    #[format(R32G32_SFLOAT)]
    pub uv: [f32; 2],
}

pub struct TextureData {
    pub width: u32,
    pub height: u32,
    /// RGBA8, sRGB
    pub rgba: Vec<u8>,
}

pub struct MeshData {
    pub verts: Vec<MeshVertex>,
    pub indices: Vec<u32>,
    pub texture: Option<TextureData>,
    pub color: [f32; 4],
}

/// Biggest side of a texture; bigger pictures are shrunk (no mipmaps, so a big one would shimmer)
const MAX_TEXTURE: u32 = 1024;

pub fn load_hand(dir: &Path, spec: &HandSpec, mirror: bool) -> anyhow::Result<MeshData> {
    let path = dir.join(&spec.model);
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut mesh = match ext.as_str() {
        "obj" => load_obj(&path)?,
        "glb" | "gltf" => load_gltf(&path)?,
        other => bail!("unknown model type '.{other}' (use .obj or .glb)"),
    };

    if let Some(tex) = &spec.texture {
        mesh.texture = Some(load_texture(&dir.join(tex))?);
    }
    mesh.color = spec.color.unwrap_or([1.0; 4]);
    if let Some(t) = mesh.texture.as_ref()
        && t.rgba.is_empty()
    {
        mesh.texture = None;
    }

    // the offset from the grip pose is baked into the vertices
    let rot = Quat::from_euler(
        EulerRot::ZYX,
        spec.rotation[2].to_radians(),
        spec.rotation[1].to_radians(),
        spec.rotation[0].to_radians(),
    );
    let mut position = Vec3::from(spec.position);
    let mut rotation = rot;
    if mirror {
        // a mirrored copy for the other hand: flip x of the model, of the offset and of the rotation
        position.x = -position.x;
        rotation = Quat::from_xyzw(rotation.x, -rotation.y, -rotation.z, rotation.w);
    }
    let m = Mat4::from_translation(position) * Mat4::from_quat(rotation) * Mat4::from_scale(Vec3::splat(spec.scale));
    let nm = Mat3::from_quat(rotation);
    for v in &mut mesh.verts {
        let mut p = Vec3::from(v.pos);
        let mut n = Vec3::from(v.normal);
        if mirror {
            p.x = -p.x;
            n.x = -n.x;
        }
        v.pos = m.transform_point3(p).to_array();
        v.normal = (nm * n).normalize_or_zero().to_array();
    }
    if mirror {
        // mirroring flips the winding
        for tri in mesh.indices.chunks_exact_mut(3) {
            tri.swap(1, 2);
        }
    }
    Ok(mesh)
}

pub fn load_texture(path: &Path) -> anyhow::Result<TextureData> {
    let img = image::open(path).with_context(|| format!("cannot open picture {}", path.display()))?;
    Ok(texture_from_image(img))
}

fn texture_from_bytes(bytes: &[u8]) -> anyhow::Result<TextureData> {
    Ok(texture_from_image(image::load_from_memory(bytes)?))
}

fn texture_from_image(mut img: image::DynamicImage) -> TextureData {
    if img.width().max(img.height()) > MAX_TEXTURE {
        img = img.resize(MAX_TEXTURE, MAX_TEXTURE, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    TextureData {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    }
}

// ---------------------------------------------------------------- OBJ

fn load_obj(path: &Path) -> anyhow::Result<MeshData> {
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;

    let mut pos: Vec<Vec3> = Vec::new();
    let mut nrm: Vec<Vec3> = Vec::new();
    let mut uvs: Vec<Vec2> = Vec::new();
    let mut verts: Vec<MeshVertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut dedup: HashMap<(i64, i64, i64), u32> = HashMap::new();

    fn idx(s: &str, len: usize) -> Option<i64> {
        let i: i64 = s.parse().ok()?;
        Some(if i < 0 { len as i64 + i } else { i - 1 })
    }

    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let c: Vec<f32> = it.take(3).filter_map(|s| s.parse().ok()).collect();
                if c.len() == 3 {
                    pos.push(Vec3::new(c[0], c[1], c[2]));
                }
            }
            Some("vn") => {
                let c: Vec<f32> = it.take(3).filter_map(|s| s.parse().ok()).collect();
                if c.len() == 3 {
                    nrm.push(Vec3::new(c[0], c[1], c[2]));
                }
            }
            Some("vt") => {
                let c: Vec<f32> = it.take(2).filter_map(|s| s.parse().ok()).collect();
                if c.len() == 2 {
                    uvs.push(Vec2::new(c[0], c[1]));
                }
            }
            Some("f") => {
                let mut corners: Vec<(i64, i64, i64)> = Vec::new();
                for part in it {
                    let mut f = part.split('/');
                    let v = f.next().and_then(|s| idx(s, pos.len()));
                    let t = f.next().and_then(|s| if s.is_empty() { None } else { idx(s, uvs.len()) });
                    let n = f.next().and_then(|s| if s.is_empty() { None } else { idx(s, nrm.len()) });
                    let Some(v) = v else { continue };
                    corners.push((v, t.unwrap_or(-1), n.unwrap_or(-1)));
                }
                if corners.len() < 3 {
                    continue;
                }
                // a face without normals gets its own flat normal
                let flat = {
                    let p = |c: &(i64, i64, i64)| pos.get(c.0 as usize).copied().unwrap_or(Vec3::ZERO);
                    (p(&corners[1]) - p(&corners[0]))
                        .cross(p(&corners[2]) - p(&corners[0]))
                        .normalize_or_zero()
                };
                let mut face: Vec<u32> = Vec::with_capacity(corners.len());
                for c in corners {
                    let key = if c.2 < 0 {
                        // flat normal: do not share with the other faces
                        (c.0, c.1, -2 - verts.len() as i64)
                    } else {
                        c
                    };
                    let id = *dedup.entry(key).or_insert_with(|| {
                        let p = pos.get(c.0 as usize).copied().unwrap_or(Vec3::ZERO);
                        let n = if c.2 >= 0 {
                            nrm.get(c.2 as usize).copied().unwrap_or(flat)
                        } else {
                            flat
                        };
                        let uv = if c.1 >= 0 {
                            uvs.get(c.1 as usize).copied().unwrap_or(Vec2::ZERO)
                        } else {
                            Vec2::ZERO
                        };
                        verts.push(MeshVertex {
                            pos: p.to_array(),
                            normal: n.to_array(),
                            uv: [uv.x, 1.0 - uv.y], // OBJ: v goes up, pictures go down
                        });
                        (verts.len() - 1) as u32
                    });
                    face.push(id);
                }
                for i in 1..face.len() - 1 {
                    indices.extend_from_slice(&[face[0], face[i], face[i + 1]]);
                }
            }
            _ => {}
        }
    }

    if verts.is_empty() || indices.is_empty() {
        bail!("{} has no triangles", path.display());
    }
    Ok(MeshData {
        verts,
        indices,
        texture: None,
        color: [1.0; 4],
    })
}

// ---------------------------------------------------------------- glTF / GLB

struct Gltf {
    json: serde_json::Value,
    buffers: Vec<Vec<u8>>,
    dir: std::path::PathBuf,
}

fn load_gltf(path: &Path) -> anyhow::Result<MeshData> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();

    let (json, glb_bin): (serde_json::Value, Option<Vec<u8>>) = if bytes.starts_with(b"glTF") {
        let mut json = None;
        let mut bin = None;
        let mut off = 12;
        while off + 8 <= bytes.len() {
            let len = u32::from_le_bytes(bytes[off..off + 4].try_into()?) as usize;
            let kind = &bytes[off + 4..off + 8];
            let data = bytes.get(off + 8..off + 8 + len).context("broken .glb")?;
            match kind {
                b"JSON" => json = Some(serde_json::from_slice(data)?),
                b"BIN\0" if bin.is_none() => bin = Some(data.to_vec()),
                _ => {}
            }
            off += 8 + len.div_ceil(4) * 4;
        }
        (json.context(".glb has no JSON")?, bin)
    } else {
        (serde_json::from_slice(&bytes)?, None)
    };

    let mut buffers = Vec::new();
    for (i, b) in json["buffers"].as_array().cloned().unwrap_or_default().iter().enumerate() {
        match b["uri"].as_str() {
            None if i == 0 => buffers.push(glb_bin.clone().context(".glb has no binary part")?),
            Some(uri) if !uri.starts_with("data:") => buffers.push(std::fs::read(dir.join(uri))?),
            _ => bail!("embedded base64 data is not supported: save the model as .glb"),
        }
    }
    let g = Gltf { json, buffers, dir };

    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let mut texture_index: Option<usize> = None;
    let mut color = [1.0; 4];

    let scene_nodes: Vec<usize> = {
        let scene = g.json["scene"].as_u64().unwrap_or(0) as usize;
        match g.json["scenes"][scene]["nodes"].as_array() {
            Some(a) => a.iter().filter_map(|n| n.as_u64().map(|n| n as usize)).collect(),
            None => (0..g.json["nodes"].as_array().map_or(0, Vec::len)).collect(),
        }
    };
    for n in scene_nodes {
        g.walk_node(n, Mat4::IDENTITY, &mut verts, &mut indices, &mut texture_index, &mut color, 0)?;
    }
    if verts.is_empty() {
        bail!("{} has no triangles", path.display());
    }

    let mut texture = None;
    if let Some(ti) = texture_index
        && let Some(img) = g.json["textures"][ti]["source"].as_u64()
    {
        let img = &g.json["images"][img as usize];
        let data = if let Some(uri) = img["uri"].as_str() {
            std::fs::read(g.dir.join(uri)).ok()
        } else if let Some(bv) = img["bufferView"].as_u64() {
            g.view_bytes(bv as usize).map(<[u8]>::to_vec)
        } else {
            None
        };
        if let Some(data) = data {
            texture = texture_from_bytes(&data)
                .map_err(|e| log::warn!("glTF picture: {e}"))
                .ok();
        }
    }

    Ok(MeshData {
        verts,
        indices,
        texture,
        color,
    })
}

impl Gltf {
    fn view_bytes(&self, view: usize) -> Option<&[u8]> {
        let v = &self.json["bufferViews"][view];
        let buf = self.buffers.get(v["buffer"].as_u64()? as usize)?;
        let off = v["byteOffset"].as_u64().unwrap_or(0) as usize;
        buf.get(off..off + v["byteLength"].as_u64()? as usize)
    }

    /// Reads an accessor as rows of floats (`comps` per row); integer types are converted
    fn read_accessor(&self, acc: usize, comps: usize) -> Option<Vec<f32>> {
        let a = &self.json["accessors"][acc];
        let count = a["count"].as_u64()? as usize;
        let comp_type = a["componentType"].as_u64()?;
        let size = match comp_type {
            5126 | 5125 => 4,
            5123 => 2,
            5121 | 5120 => 1,
            _ => return None,
        };
        let view = &self.json["bufferViews"][a["bufferView"].as_u64()? as usize];
        let whole = self.view_bytes(a["bufferView"].as_u64()? as usize)?;
        let stride = view["byteStride"].as_u64().map_or(size * comps, |s| s as usize);
        let base = a["byteOffset"].as_u64().unwrap_or(0) as usize;
        let mut out = Vec::with_capacity(count * comps);
        for i in 0..count {
            for c in 0..comps {
                let o = base + i * stride + c * size;
                let b = whole.get(o..o + size)?;
                out.push(match comp_type {
                    5126 => f32::from_le_bytes(b.try_into().ok()?),
                    5125 => u32::from_le_bytes(b.try_into().ok()?) as f32,
                    5123 => u16::from_le_bytes(b.try_into().ok()?) as f32,
                    _ => b[0] as f32,
                });
            }
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_node(
        &self,
        node: usize,
        parent: Mat4,
        verts: &mut Vec<MeshVertex>,
        indices: &mut Vec<u32>,
        texture_index: &mut Option<usize>,
        color: &mut [f32; 4],
        depth: u32,
    ) -> anyhow::Result<()> {
        if depth > 32 {
            return Ok(());
        }
        let n = &self.json["nodes"][node];
        let local = if let Some(m) = n["matrix"].as_array() {
            let f: Vec<f32> = m.iter().filter_map(|x| x.as_f64().map(|x| x as f32)).collect();
            if f.len() == 16 {
                Mat4::from_cols_slice(&f)
            } else {
                Mat4::IDENTITY
            }
        } else {
            let arr = |k: &str, d: &[f32]| -> Vec<f32> {
                n[k].as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_f64().map(|x| x as f32)).collect())
                    .filter(|v: &Vec<f32>| v.len() == d.len())
                    .unwrap_or_else(|| d.to_vec())
            };
            let t = arr("translation", &[0.0; 3]);
            let r = arr("rotation", &[0.0, 0.0, 0.0, 1.0]);
            let s = arr("scale", &[1.0; 3]);
            Mat4::from_scale_rotation_translation(
                Vec3::new(s[0], s[1], s[2]),
                Quat::from_xyzw(r[0], r[1], r[2], r[3]).normalize(),
                Vec3::new(t[0], t[1], t[2]),
            )
        };
        let world = parent * local;

        if let Some(mesh) = n["mesh"].as_u64() {
            let nm = Mat3::from_mat4(world).inverse().transpose();
            for prim in self.json["meshes"][mesh as usize]["primitives"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                if prim["mode"].as_u64().unwrap_or(4) != 4 {
                    continue; // only triangles
                }
                let Some(pa) = prim["attributes"]["POSITION"].as_u64() else {
                    continue;
                };
                let Some(p) = self.read_accessor(pa as usize, 3) else {
                    continue;
                };
                let count = p.len() / 3;
                let nrm = prim["attributes"]["NORMAL"]
                    .as_u64()
                    .and_then(|a| self.read_accessor(a as usize, 3));
                let uv = prim["attributes"]["TEXCOORD_0"]
                    .as_u64()
                    .and_then(|a| self.read_accessor(a as usize, 2));
                let idx: Vec<u32> = match prim["indices"].as_u64().and_then(|a| self.read_accessor(a as usize, 1)) {
                    Some(i) => i.into_iter().map(|x| x as u32).collect(),
                    None => (0..count as u32).collect(),
                };

                let base = verts.len() as u32;
                for i in 0..count {
                    let pos = world.transform_point3(Vec3::new(p[i * 3], p[i * 3 + 1], p[i * 3 + 2]));
                    let normal = nrm
                        .as_ref()
                        .map(|n| (nm * Vec3::new(n[i * 3], n[i * 3 + 1], n[i * 3 + 2])).normalize_or_zero())
                        .unwrap_or(Vec3::Y);
                    verts.push(MeshVertex {
                        pos: pos.to_array(),
                        normal: normal.to_array(),
                        uv: uv.as_ref().map_or([0.0; 2], |u| [u[i * 2], u[i * 2 + 1]]),
                    });
                }
                for tri in idx.chunks_exact(3) {
                    indices.extend_from_slice(&[base + tri[0], base + tri[1], base + tri[2]]);
                }

                // one picture and one colour for the whole model: the first material's
                let mat = &self.json["materials"][prim["material"].as_u64().unwrap_or(u64::MAX) as usize];
                let pbr = &mat["pbrMetallicRoughness"];
                if texture_index.is_none()
                    && let Some(t) = pbr["baseColorTexture"]["index"].as_u64()
                {
                    *texture_index = Some(t as usize);
                    if let Some(f) = pbr["baseColorFactor"].as_array() {
                        for (k, x) in f.iter().take(4).enumerate() {
                            color[k] = x.as_f64().unwrap_or(1.0) as f32;
                        }
                    }
                } else if texture_index.is_none()
                    && let Some(f) = pbr["baseColorFactor"].as_array()
                    && f.len() == 4
                {
                    for (k, x) in f.iter().enumerate() {
                        color[k] = x.as_f64().unwrap_or(1.0) as f32;
                    }
                }
            }
        }

        for c in n["children"].as_array().cloned().unwrap_or_default() {
            if let Some(c) = c.as_u64() {
                self.walk_node(c as usize, world, verts, indices, texture_index, color, depth + 1)?;
            }
        }
        Ok(())
    }
}
