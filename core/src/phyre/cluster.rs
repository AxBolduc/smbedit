//! Reader/writer for PhyreEngine binary clusters (the game's `*.mt` files).
//!
//! The file is laid out as:
//!
//! ```text
//! PClusterHeader            84 bytes (magic 'RYHP', platform '11XD' = D3D11)
//! packed namespace          type/class/member schema + string table
//! instance list headers     9 x u32 per list
//! instance data             per list: packed objects, then their arrays
//! user fixup data           NUL separated names ("PTexture2D", "DXT5", ...)
//! user fixup table          3 x u32 per entry (type id, size, offset)
//! header class instances    4 bytes each   (unused by this game)
//! header class children     16 bytes each  (unused by this game)
//! pointer-array fixups      compact encoded streams, see fixups.rs (and arrays.rs)
//! pointer fixups
//! array fixups
//! GPU data                  texture mips / vertex + index buffers
//! ```
//!
//! `Cluster::parse(data)?.to_bytes()? == data` holds for every file shipped with the game; the
//! test suite checks this.

use std::path::Path;

use super::arrays::ArrayModel;
use super::binary::{latin1, rstrip_nul, u32_at};
use super::schema::Namespace;
use crate::error::{Result, phyre};

pub const MAGIC: &[u8; 4] = b"RYHP";
pub const HEADER_SIZE: usize = 0x54;

pub const HEADER_FIELDS: [&str; 20] = [
    "size",
    "packed_namespace_size",
    "platform_id",
    "instance_list_count",
    "array_fixup_size",
    "array_fixup_count",
    "pointer_fixup_size",
    "pointer_fixup_count",
    "pointer_array_fixup_size",
    "pointer_array_fixup_count",
    "pointers_in_arrays_count",
    "user_fixup_count",
    "user_fixup_data_size",
    "total_data_size",
    "header_class_instance_count",
    "header_class_child_count",
    "physics_engine_id",
    "index_buffer_size",
    "vertex_buffer_size",
    "max_texture_buffer_size",
];

/// Indices into `Cluster::header`.
pub mod h {
    pub const SIZE: usize = 0;
    pub const PACKED_NAMESPACE_SIZE: usize = 1;
    pub const INSTANCE_LIST_COUNT: usize = 3;
    pub const ARRAY_FIXUP_SIZE: usize = 4;
    pub const POINTER_FIXUP_SIZE: usize = 6;
    pub const POINTER_ARRAY_FIXUP_SIZE: usize = 8;
    pub const USER_FIXUP_COUNT: usize = 11;
    pub const USER_FIXUP_DATA_SIZE: usize = 12;
    pub const TOTAL_DATA_SIZE: usize = 13;
    pub const HEADER_CLASS_INSTANCE_COUNT: usize = 14;
    pub const HEADER_CLASS_CHILD_COUNT: usize = 15;
    pub const INDEX_BUFFER_SIZE: usize = 17;
    pub const VERTEX_BUFFER_SIZE: usize = 18;
    pub const MAX_TEXTURE_BUFFER_SIZE: usize = 19;
}

#[derive(Debug, Clone)]
pub struct InstanceList {
    pub class_id: u32,
    pub count: u32,
    pub size: u32,
    pub objects_size: u32,
    pub arrays_size: u32,
    pub pointers_in_arrays_count: u32,
    pub array_fixup_count: u32,
    pub pointer_fixup_count: u32,
    pub pointer_array_fixup_count: u32,
    pub data: Vec<u8>,
    /// Index into `Namespace::classes`.
    pub class: usize,
    pub class_name: String,
    /// Packed object size (the class's size).
    pub stride: usize,
}

impl InstanceList {
    pub fn objects(&self) -> &[u8] {
        &self.data[..(self.objects_size as usize).min(self.data.len())]
    }

    pub fn arrays(&self) -> &[u8] {
        let start = (self.objects_size as usize).min(self.data.len());
        let end = (start + self.arrays_size as usize).min(self.data.len());
        &self.data[start..end]
    }

    pub fn object_bytes(&self, index: usize) -> &[u8] {
        let s = self.stride;
        let start = (index * s).min(self.data.len());
        let end = ((index + 1) * s).min(self.data.len());
        &self.data[start..end]
    }

    fn header_bytes(&self) -> [u8; 36] {
        let mut out = [0u8; 36];
        let vals = [
            self.class_id,
            self.count,
            self.size,
            self.objects_size,
            self.arrays_size,
            self.pointers_in_arrays_count,
            self.array_fixup_count,
            self.pointer_fixup_count,
            self.pointer_array_fixup_count,
        ];
        for (i, v) in vals.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }
}

/// A named reference resolved by the engine at load time.
///
/// The game uses these for class names (`PTexture2D`) and texture formats
/// (`DXT1`/`DXT5`/`RGBA8`...).
#[derive(Debug, Clone)]
pub struct UserFixup {
    pub type_id: u32,
    /// Includes the trailing NUL.
    pub value: Vec<u8>,
}

impl UserFixup {
    pub fn text(&self) -> String {
        latin1(rstrip_nul(&self.value))
    }
}

#[derive(Debug, Clone)]
pub struct Cluster {
    pub header: [u32; 20],
    pub platform: [u8; 4],
    pub namespace: Namespace,
    pub instance_lists: Vec<InstanceList>,
    pub user_fixups: Vec<UserFixup>,
    pub user_fixup_layout: Vec<[u32; 3]>,
    pub user_fixup_data: Vec<u8>,
    pub header_class_data: Vec<u8>,
    pub pointer_array_fixups: Vec<u8>,
    pub pointer_fixups: Vec<u8>,
    pub array_fixups: Vec<u8>,
    pub gpu_data: Vec<u8>,
}

impl Cluster {
    pub fn parse(data: &[u8]) -> Result<Cluster> {
        if data.len() < HEADER_SIZE || &data[..4] != MAGIC {
            return phyre("not a PhyreEngine cluster (missing 'RYHP' magic)");
        }
        let mut header = [0u32; 20];
        for (i, v) in header.iter_mut().enumerate() {
            *v = u32_at(data, 4 + 4 * i)?;
        }
        let platform = [data[12], data[13], data[14], data[15]];
        if header[h::SIZE] as usize != HEADER_SIZE {
            return phyre(format!("unsupported header size {:#x}", header[h::SIZE]));
        }

        let mut pos = HEADER_SIZE;
        let ns_size = header[h::PACKED_NAMESPACE_SIZE] as usize;
        let Some(ns_raw) = data.get(pos..pos + ns_size) else {
            return phyre("file truncated inside the namespace");
        };
        let namespace = Namespace::parse(ns_raw)?;
        pos += ns_size;

        let mut lists = Vec::new();
        for _ in 0..header[h::INSTANCE_LIST_COUNT] {
            let f = |i: usize| u32_at(data, pos + 4 * i);
            let class_id = f(0)?;
            if class_id == 0 || class_id as usize > namespace.classes.len() {
                return phyre(format!("instance list references unknown class {class_id}"));
            }
            let class = class_id as usize - 1;
            lists.push(InstanceList {
                class_id,
                count: f(1)?,
                size: f(2)?,
                objects_size: f(3)?,
                arrays_size: f(4)?,
                pointers_in_arrays_count: f(5)?,
                array_fixup_count: f(6)?,
                pointer_fixup_count: f(7)?,
                pointer_array_fixup_count: f(8)?,
                data: Vec::new(),
                class,
                class_name: namespace.classes[class].name.clone(),
                stride: namespace.classes[class].size(),
            });
            pos += 36;
        }

        let data_start = pos;
        for il in &mut lists {
            let Some(chunk) = data.get(pos..pos + il.size as usize) else {
                return phyre("file truncated inside instance data");
            };
            il.data = chunk.to_vec();
            pos += il.size as usize;
        }
        if pos - data_start != header[h::TOTAL_DATA_SIZE] as usize {
            return phyre("instance list sizes do not add up to total_data_size");
        }

        let mut take = |n: usize| -> Result<Vec<u8>> {
            match data.get(pos..pos + n) {
                Some(chunk) => {
                    pos += n;
                    Ok(chunk.to_vec())
                }
                None => phyre("file truncated inside fixup tables"),
            }
        };
        let user_fixup_data = take(header[h::USER_FIXUP_DATA_SIZE] as usize)?;
        let layout_raw = take(12 * header[h::USER_FIXUP_COUNT] as usize)?;
        let mut layout = Vec::new();
        let mut user_fixups = Vec::new();
        for row in layout_raw.chunks_exact(12) {
            let r = [u32_at(row, 0)?, u32_at(row, 4)?, u32_at(row, 8)?];
            let (off, size) = (r[2] as usize, r[1] as usize);
            let value = user_fixup_data.get(off..(off + size).min(user_fixup_data.len())).unwrap_or(&[]).to_vec();
            user_fixups.push(UserFixup { type_id: r[0], value });
            layout.push(r);
        }
        let hc_size = 4 * header[h::HEADER_CLASS_INSTANCE_COUNT] as usize + 16 * header[h::HEADER_CLASS_CHILD_COUNT] as usize;
        let header_class_data = take(hc_size)?;
        let pa = take(header[h::POINTER_ARRAY_FIXUP_SIZE] as usize)?;
        let pp = take(header[h::POINTER_FIXUP_SIZE] as usize)?;
        let af = take(header[h::ARRAY_FIXUP_SIZE] as usize)?;
        let gpu = data[pos..].to_vec();

        Ok(Cluster {
            header,
            platform,
            namespace,
            instance_lists: lists,
            user_fixups,
            user_fixup_layout: layout,
            user_fixup_data,
            header_class_data,
            pointer_array_fixups: pa,
            pointer_fixups: pp,
            array_fixups: af,
            gpu_data: gpu,
        })
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Cluster> {
        Cluster::parse(&std::fs::read(path)?)
    }

    /// Re-pack user fixup strings after one has been edited.
    pub fn rebuild_user_fixups(&mut self) {
        let mut blob = Vec::new();
        let mut layout = Vec::new();
        for fx in &mut self.user_fixups {
            if fx.value.last() != Some(&0) {
                fx.value.push(0);
            }
            layout.push([fx.type_id, fx.value.len() as u32, blob.len() as u32]);
            blob.extend_from_slice(&fx.value);
        }
        self.user_fixup_data = blob;
        self.user_fixup_layout = layout;
    }

    /// Recompute the size/count header fields from the current contents.
    pub fn sync_header(&mut self) {
        let hd = &mut self.header;
        hd[h::INSTANCE_LIST_COUNT] = self.instance_lists.len() as u32;
        hd[h::TOTAL_DATA_SIZE] = self.instance_lists.iter().map(|il| il.size).sum();
        hd[h::USER_FIXUP_COUNT] = self.user_fixup_layout.len() as u32;
        hd[h::USER_FIXUP_DATA_SIZE] = self.user_fixup_data.len() as u32;
        hd[h::POINTER_ARRAY_FIXUP_SIZE] = self.pointer_array_fixups.len() as u32;
        hd[h::POINTER_FIXUP_SIZE] = self.pointer_fixups.len() as u32;
        hd[h::ARRAY_FIXUP_SIZE] = self.array_fixups.len() as u32;
        hd[h::PACKED_NAMESPACE_SIZE] = self.namespace.raw.len() as u32;
    }

    pub fn to_bytes(&mut self) -> Result<Vec<u8>> {
        for il in &self.instance_lists {
            if il.data.len() != il.size as usize {
                return phyre(format!("instance list {}: data length != size", il.class_name));
            }
        }
        self.sync_header();
        let mut out = Vec::with_capacity(HEADER_SIZE + self.namespace.raw.len() + self.gpu_data.len() + 4096);
        out.extend_from_slice(MAGIC);
        for v in self.header {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out[12..16].copy_from_slice(&self.platform);
        out.extend_from_slice(&self.namespace.raw);
        for il in &self.instance_lists {
            out.extend_from_slice(&il.header_bytes());
        }
        for il in &self.instance_lists {
            out.extend_from_slice(&il.data);
        }
        out.extend_from_slice(&self.user_fixup_data);
        for row in &self.user_fixup_layout {
            for v in row {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out.extend_from_slice(&self.header_class_data);
        out.extend_from_slice(&self.pointer_array_fixups);
        out.extend_from_slice(&self.pointer_fixups);
        out.extend_from_slice(&self.array_fixups);
        out.extend_from_slice(&self.gpu_data);
        Ok(out)
    }

    /// Serialise and check that the result parses back.
    pub fn to_checked_bytes(&mut self) -> Result<Vec<u8>> {
        let payload = self.to_bytes()?;
        Cluster::parse(&payload)?;
        Ok(payload)
    }

    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let payload = self.to_checked_bytes()?;
        std::fs::write(path, payload)?;
        Ok(())
    }

    pub fn platform_name(&self) -> String {
        let mut p = self.platform;
        p.reverse();
        latin1(&p)
    }

    /// Instance lists of `class_name` (and, optionally, its subclasses), by index.
    pub fn lists_of(&self, class_name: &str, include_subclasses: bool) -> Vec<usize> {
        self.instance_lists
            .iter()
            .enumerate()
            .filter(|(_, il)| {
                il.class_name == class_name || (include_subclasses && self.namespace.is_a(il.class, class_name))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn class_names(&self) -> Vec<String> {
        self.instance_lists.iter().map(|il| il.class_name.clone()).collect()
    }

    pub fn user_fixup_strings(&self) -> Vec<String> {
        self.user_fixups.iter().map(UserFixup::text).collect()
    }

    /// Asset paths referenced by `PAssetReference` / `PAssetReferenceImport` strings.
    pub fn asset_paths(&self) -> Vec<String> {
        let Some(model) = ArrayModel::try_parse(self) else {
            return Vec::new();
        };
        model
            .slots
            .iter()
            .filter(|s| {
                let name = &self.instance_lists[s.list_index].class_name;
                (name == "PAssetReference" || name == "PAssetReferenceImport") && s.is_string()
            })
            .map(|s| latin1(rstrip_nul(&s.data)))
            .collect()
    }
}
