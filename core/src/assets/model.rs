//! 3D models in `*.DAE.mt` clusters (meshes exported from Collada).
//!
//! Every reference between objects is resolved through the cluster's fixup streams
//! ([`Fixups`]). The object graph used here:
//!
//! ```text
//! PMeshInstance  0x00 m_mesh -> PMesh, 0x01 m_localToWorldMatrix -> PWorldMatrix
//! PNode          0x01 m_parent, 0x03 m_worldMatrix -> PWorldMatrix, 0x04 m_localMatrix (4x4,
//!                column-major, translation in elements 12..14), 0x44 m_name (string)
//! PMesh          0x04 m_meshSegments -> PMeshSegment x n, 0x1E m_defaultMaterials
//!                (PSharray<PMaterial*>: u32 count, 0x22 pointer or pointer array)
//! PMeshSegment   0x00 u32 materialIndex, 0x0D i32 primitiveType (2 = triangle list),
//!                0x15 m_vertexData -> PDataBlock x n, 0x16 inline index block:
//!                +0x08 u32 elementCount, +0x0C u8 type, +0x13 u32 offsetInIndexBuffer,
//!                +0x17 u32 dataSize
//! PDataBlock     0x00 u32 stride, 0x04 u32 elementCount, 0x0C m_streams -> PVertexStream,
//!                0x13 u32 offsetInVertexBuffer, 0x17 u32 dataSize
//! PVertexStream  0x00 u32 offset in vertex, 0x04 m_renderDataType -> user fixup with the
//!                semantic ("Vertex", "Normal", "ST", "Color", "SkinnableVertex", ...),
//!                0x05 u8 type (2 = float32, 3 = float32 weights, 0x13 = u8x4), 0x06 u8 set
//! PMaterial      0x00 m_effectVariant -> import, 0x01 m_parameterBuffer -> PParameterBuffer
//! ```
//!
//! The GPU data is the index buffer (`m_indexBufferSize` bytes of u16 indices) followed by the
//! vertex buffer. Each data block holds one stream, non-interleaved.
//!
//! `PWorldMatrix` contents are runtime state; placement comes from the `PNode` hierarchy. A mesh
//! instance belongs to the node that shares its `PWorldMatrix` object.
//!
//! A `PParameterBuffer` object is a 32-byte header followed by the effect's parameter block,
//! laid out by its `PShaderParameterDefinition`s (`m_bufferLoc.m_offset` is relative to the
//! object). A texture parameter (`m_parameterType` 66) holds its texture reference at
//! `offset + 16`: a user fixup whose value is a big-endian u16 index into the
//! `PAssetReferenceImport` list (whose `m_id` names the texture file).

use std::collections::HashMap;

use super::super::phyre::fixups::{Fixups, Target};
use crate::error::{Result, value};
use crate::phyre::Cluster;
use crate::phyre::cluster::h;

pub type Mat4 = [f32; 16];

pub const IDENTITY: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Column-major 4x4 multiply: `a * b`.
pub fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            out[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    out
}

fn transform_point(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

fn transform_dir(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    let v = [m[0] * p[0] + m[4] * p[1] + m[8] * p[2], m[1] * p[0] + m[5] * p[1] + m[9] * p[2], m[2] * p[0] + m[6] * p[1] + m[10] * p[2]];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 0.0 { [v[0] / len, v[1] / len, v[2] / len] } else { v }
}

#[derive(Debug, Clone, Default)]
pub struct Material {
    pub name: String,
    /// Effect (shader) path, e.g. `bigfly/media/shaders/Base.fx#...`.
    pub effect: String,
    /// Texture paths by parameter name (`TextureSampler`, `LightMapSampler`, ...), as written in
    /// the file (relative to the media root, without the `.mt` suffix).
    pub textures: Vec<(String, String)>,
    /// `MaterialColour` when present.
    pub colour: Option<[f32; 4]>,
}

impl Material {
    /// The main colour texture: `TextureSampler`, else the first non-lightmap texture.
    pub fn diffuse(&self) -> Option<&str> {
        let by = |n: &str| self.textures.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
        by("TextureSampler").or_else(|| {
            self.textures.iter().find(|(k, _)| !k.contains("LightMap") && !k.contains("Shadow")).map(|(_, v)| v.as_str())
        })
    }
}

/// One drawable: a mesh segment placed in the scene. Positions and normals are in world space.
#[derive(Debug, Clone, Default)]
pub struct Part {
    /// Name of the node the instance hangs off (or the mesh).
    pub name: String,
    pub material: Option<usize>,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// First texture coordinate set (`ST` set 1, else the lowest set).
    pub uvs: Vec<[f32; 2]>,
    /// Second texture coordinate set (usually the lightmap), when present.
    pub uvs2: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub skinned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    pub parts: Vec<Part>,
    pub materials: Vec<Material>,
    pub imports: Vec<String>,
}

impl Model {
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.parts.iter().flat_map(|p| p.positions.iter());
        let first = *it.next()?;
        let (mut lo, mut hi) = (first, first);
        for p in it {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        Some((lo, hi))
    }

    pub fn triangle_count(&self) -> usize {
        self.parts.iter().map(|p| p.indices.len() / 3).sum()
    }

    pub fn vertex_count(&self) -> usize {
        self.parts.iter().map(|p| p.positions.len()).sum()
    }

    /// Whether a cluster contains meshes.
    pub fn is_model(cluster: &Cluster) -> bool {
        cluster.instance_lists.iter().any(|l| l.class_name == "PMeshInstance" || l.class_name == "PMesh")
    }

    pub fn parse(c: &Cluster) -> Result<Model> {
        let fx = Fixups::parse(c)?;
        Reader { c, fx: &fx }.model()
    }

    /// Wavefront OBJ text (positions, UVs, normals; one group per part, `usemtl` per material).
    pub fn to_obj(&self, mtllib: Option<&str>) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        if let Some(m) = mtllib {
            let _ = writeln!(s, "mtllib {m}");
        }
        let mut base = 1usize;
        for (pi, p) in self.parts.iter().enumerate() {
            let _ = writeln!(s, "g part{pi}_{}", p.name.replace(char::is_whitespace, "_"));
            if let Some(m) = p.material {
                let _ = writeln!(s, "usemtl mat{m}");
            }
            for v in &p.positions {
                let _ = writeln!(s, "v {} {} {}", v[0], v[1], v[2]);
            }
            for t in &p.uvs {
                let _ = writeln!(s, "vt {} {}", t[0], t[1]);
            }
            for n in &p.normals {
                let _ = writeln!(s, "vn {} {} {}", n[0], n[1], n[2]);
            }
            let (has_t, has_n) = (p.uvs.len() == p.positions.len(), p.normals.len() == p.positions.len());
            for t in p.indices.chunks_exact(3) {
                let f = |i: u32| {
                    let i = i as usize + base;
                    match (has_t, has_n) {
                        (true, true) => format!("{i}/{i}/{i}"),
                        (true, false) => format!("{i}/{i}"),
                        (false, true) => format!("{i}//{i}"),
                        (false, false) => format!("{i}"),
                    }
                };
                let _ = writeln!(s, "f {} {} {}", f(t[0]), f(t[1]), f(t[2]));
            }
            base += p.positions.len();
        }
        s
    }
}

struct Reader<'a> {
    c: &'a Cluster,
    fx: &'a Fixups,
}

impl Reader<'_> {
    fn lists(&self, class: &str) -> Vec<usize> {
        (0..self.c.instance_lists.len()).filter(|&i| self.c.instance_lists[i].class_name == class).collect()
    }

    /// Object bytes. Lists holding a single object of a variable-size class (parameter buffers)
    /// return the whole objects region.
    fn obj(&self, list: usize, index: usize) -> &[u8] {
        let l = &self.c.instance_lists[list];
        if l.count == 1 { l.objects() } else { l.object_bytes(index) }
    }

    fn u32(&self, list: usize, index: usize, off: usize) -> u32 {
        let b = self.obj(list, index);
        b.get(off..off + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
    }

    fn f32s<const N: usize>(&self, list: usize, index: usize, off: usize) -> [f32; N] {
        let b = self.obj(list, index);
        std::array::from_fn(|i| b.get(off + 4 * i..off + 4 * i + 4).map(|s| f32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0))
    }

    fn target(&self, list: usize, index: usize, off: usize) -> Option<(usize, usize, usize)> {
        match self.fx.pointer(list, index, off)? {
            Target::Object { list, index, count, .. } => Some((*list, *index, *count)),
            Target::User(_) => None,
        }
    }

    fn user(&self, list: usize, index: usize, off: usize) -> Option<&[u8]> {
        match self.fx.pointer(list, index, off)? {
            Target::User(u) => self.c.user_fixups.get(*u).map(|f| f.value.as_slice()),
            _ => None,
        }
    }

    fn string(&self, list: usize, index: usize, off: usize) -> Option<String> {
        let a = self.fx.array(list, index, off)?;
        let arrays = self.c.instance_lists[list].arrays();
        let s = arrays.get(a.offset..)?;
        let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
        Some(String::from_utf8_lossy(&s[..end]).into_owned())
    }

    fn model(&self) -> Result<Model> {
        let imports = self.imports();
        let (materials, material_index) = self.materials(&imports);
        let names = self.asset_names();

        // Nodes: world matrices, keyed by their PWorldMatrix object.
        let mut node_world: HashMap<(usize, usize), (Mat4, String)> = HashMap::new();
        for nl in self.lists("PNode") {
            let n = self.c.instance_lists[nl].count as usize;
            let local: Vec<Mat4> = (0..n).map(|i| self.f32s::<16>(nl, i, 4)).collect();
            let parent: Vec<Option<usize>> =
                (0..n).map(|i| self.target(nl, i, 1).filter(|t| t.0 == nl).map(|t| t.1)).collect();
            let mut world: Vec<Option<Mat4>> = vec![None; n];
            fn resolve(i: usize, local: &[Mat4], parent: &[Option<usize>], world: &mut [Option<Mat4>], depth: usize) -> Mat4 {
                if let Some(m) = world[i] {
                    return m;
                }
                let m = match parent[i] {
                    Some(p) if depth < 256 && p != i => mul(&resolve(p, local, parent, world, depth + 1), &local[i]),
                    _ => local[i],
                };
                world[i] = Some(m);
                m
            }
            for i in 0..n {
                let m = resolve(i, &local, &parent, &mut world, 0);
                if let Some((wl, wi, _)) = self.target(nl, i, 3) {
                    node_world.insert((wl, wi), (m, self.string(nl, i, 0x44).unwrap_or_default()));
                }
            }
        }

        let gpu = &self.c.gpu_data;
        let ib_size = self.c.header[h::INDEX_BUFFER_SIZE] as usize;
        if ib_size > gpu.len() {
            return value("index buffer larger than the GPU data");
        }
        let (ib, vb) = gpu.split_at(ib_size);

        let mut parts = Vec::new();
        for il in self.lists("PMeshInstance") {
            for inst in 0..self.c.instance_lists[il].count as usize {
                let Some((ml, mi, _)) = self.target(il, inst, 0) else { continue };
                let (xform, node_name) = self
                    .target(il, inst, 1)
                    .and_then(|(wl, wi, _)| node_world.get(&(wl, wi)).cloned())
                    .unwrap_or((IDENTITY, String::new()));
                let name = if node_name.is_empty() { names.get(&(ml, mi)).cloned().unwrap_or_default() } else { node_name };
                let mesh_materials = self.mesh_materials(ml, mi);
                let Some((sl, s0, sn)) = self.target(ml, mi, 4) else { continue };
                for si in s0..s0 + sn {
                    let mut part = self.segment(sl, si, ib, vb, &xform)?;
                    part.name = name.clone();
                    let mat_idx = self.u32(sl, si, 0) as usize;
                    part.material = mesh_materials.get(mat_idx).and_then(|m| material_index.get(m).copied());
                    parts.push(part);
                }
            }
        }
        Ok(Model { parts, materials, imports })
    }

    /// `(list, index)` of each PMaterial in a mesh's default material set, by material index.
    fn mesh_materials(&self, ml: usize, mi: usize) -> Vec<(usize, usize)> {
        let count = self.u32(ml, mi, 0x1e) as usize;
        let to = |t: &Target| match t {
            Target::Object { list, index, .. } => Some((*list, *index)),
            _ => None,
        };
        if count == 1 {
            self.fx.pointer(ml, mi, 0x22).and_then(to).into_iter().collect()
        } else {
            self.fx.pointer_elements(ml, mi, 0x22).iter().filter_map(to).collect()
        }
    }

    fn segment(&self, sl: usize, si: usize, ib: &[u8], vb: &[u8], xform: &Mat4) -> Result<Part> {
        let mut part = Part::default();
        let prim = self.u32(sl, si, 0x0d);
        let (count, off, size) =
            (self.u32(sl, si, 0x16 + 0x08) as usize, self.u32(sl, si, 0x16 + 0x13) as usize, self.u32(sl, si, 0x16 + 0x17) as usize);
        let Some(data) = ib.get(off..off + size) else { return value("index data outside the index buffer") };
        let width = if count > 0 { size / count } else { 2 };
        let raw: Vec<u32> = match width {
            4 => data.chunks_exact(4).take(count).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect(),
            _ => data.chunks_exact(2).take(count).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).collect(),
        };
        part.indices = match prim {
            // Triangle strip: unroll, skipping degenerate triangles.
            3 => {
                let mut out = Vec::new();
                for i in 2..raw.len() {
                    let (a, b, c) = if i % 2 == 0 { (raw[i - 2], raw[i - 1], raw[i]) } else { (raw[i - 1], raw[i - 2], raw[i]) };
                    if a != b && b != c && a != c {
                        out.extend([a, b, c]);
                    }
                }
                out
            }
            _ => raw,
        };

        let mut st: Vec<(u8, Vec<[f32; 2]>)> = Vec::new();
        if let Some((dl, d0, dn)) = self.target(sl, si, 0x15) {
            for di in d0..d0 + dn {
                let stride = self.u32(dl, di, 0) as usize;
                let n = self.u32(dl, di, 4) as usize;
                let base = self.u32(dl, di, 0x13) as usize;
                let Some((vl, vi, _)) = self.target(dl, di, 0x0c) else { continue };
                let semantic = self.user(vl, vi, 4).map(|v| String::from_utf8_lossy(v).trim_end_matches('\0').to_string()).unwrap_or_default();
                let sv = self.obj(vl, vi);
                let (soff, stype, set) = (u32::from_le_bytes(sv[0..4].try_into().unwrap()) as usize, sv[5], sv[6]);
                if stype != 2 || stride < 8 {
                    continue; // skin weights/indices and anything non-float
                }
                let comps = ((stride - soff) / 4).min(4);
                let read = |i: usize| -> [f32; 4] {
                    let p = base + i * stride + soff;
                    std::array::from_fn(|k| {
                        if k < comps { vb.get(p + 4 * k..p + 4 * k + 4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0.0) } else { 0.0 }
                    })
                };
                match semantic.as_str() {
                    "Vertex" | "SkinnableVertex" => {
                        part.skinned |= semantic.starts_with("Skinnable");
                        part.positions = (0..n).map(|i| { let v = read(i); transform_point(xform, [v[0], v[1], v[2]]) }).collect();
                    }
                    "Normal" | "SkinnableNormal" => {
                        part.normals = (0..n).map(|i| { let v = read(i); transform_dir(xform, [v[0], v[1], v[2]]) }).collect();
                    }
                    "ST" => st.push((set, (0..n).map(|i| { let v = read(i); [v[0], v[1]] }).collect())),
                    "Color" => part.colors = (0..n).map(|i| { let v = read(i); [v[0], v[1], v[2]] }).collect(),
                    _ => {}
                }
            }
        }
        st.sort_by_key(|(set, _)| *set);
        let mut st = st.into_iter().map(|(_, v)| v);
        part.uvs = st.next().unwrap_or_default();
        part.uvs2 = st.next().unwrap_or_default();
        let nv = part.positions.len() as u32;
        if part.indices.iter().any(|&i| i >= nv) {
            part.indices.retain(|_| false);
        }
        Ok(part)
    }

    fn imports(&self) -> Vec<String> {
        let mut out = Vec::new();
        for l in self.lists("PAssetReferenceImport") {
            for i in 0..self.c.instance_lists[l].count as usize {
                out.push(self.string(l, i, 1).unwrap_or_default());
            }
        }
        out
    }

    /// Names given to objects by `PAssetReference`s (`m_id` after the `#`).
    fn asset_names(&self) -> HashMap<(usize, usize), String> {
        let mut out = HashMap::new();
        for l in self.lists("PAssetReference") {
            for i in 0..self.c.instance_lists[l].count as usize {
                if let (Some(id), Some((tl, ti, _))) = (self.string(l, i, 0), self.target(l, i, 1)) {
                    out.insert((tl, ti), id.rsplit('#').next().unwrap_or(&id).to_string());
                }
            }
        }
        out
    }

    fn import_ref(&self, imports: &[String], v: &[u8]) -> Option<String> {
        let idx = match v {
            [a, b, ..] => u16::from_be_bytes([*a, *b]) as usize,
            _ => 0,
        };
        imports.get(idx).cloned()
    }

    fn materials(&self, imports: &[String]) -> (Vec<Material>, HashMap<(usize, usize), usize>) {
        let names = self.asset_names();
        let defs = self.lists("PShaderParameterDefinition");
        let mut materials = Vec::new();
        let mut index = HashMap::new();
        for ml in self.lists("PMaterial") {
            for mi in 0..self.c.instance_lists[ml].count as usize {
                let mut m = Material { name: names.get(&(ml, mi)).cloned().unwrap_or_else(|| format!("material {}", materials.len())), ..Default::default() };
                if let Some(v) = self.user(ml, mi, 0) {
                    m.effect = self.import_ref(imports, v).unwrap_or_default();
                }
                if let Some((pl, pi, _)) = self.target(ml, mi, 1) {
                    // Parameter definitions of this buffer (pointer at 0x14).
                    if let Some((dl, d0, dn)) = self.target(pl, pi, 0x14).filter(|t| defs.contains(&t.0)) {
                        for di in d0..d0 + dn {
                            let d = self.obj(dl, di);
                            let (ptype, off, size) = (d[2], u16::from_le_bytes([d[5], d[6]]) as usize, u16::from_le_bytes([d[7], d[8]]) as usize);
                            let name = self.string(dl, di, 4).unwrap_or_default();
                            if ptype == 66 {
                                if let Some(path) = self.user(pl, pi, off + 16).and_then(|v| self.import_ref(imports, v)) {
                                    m.textures.push((name, path));
                                }
                            } else if name == "MaterialColour" && size == 16 {
                                m.colour = Some(self.f32s::<4>(pl, pi, off));
                            }
                        }
                    }
                }
                index.insert((ml, mi), materials.len());
                materials.push(m);
            }
        }
        (materials, index)
    }
}
