//! The packed namespace (type schema) embedded in every Phyre cluster.
//!
//! Every cluster carries a self-describing schema: primitive type names, class
//! descriptors (with their super class and packed size) and data members
//! (name, type, byte offset, size, flags). See `docs/FORMAT.md`.

use super::binary::{cstring, u32_at};
use crate::error::{Result, phyre};

pub const NAMESPACE_MARKER: u32 = 0x0102_0304;

/// Class layout kinds (top nibble of the packed size field).
pub const LAYOUT_MEMORY_IMAGE: u32 = 2; // raw in-memory struct (cluster headers, matrices)
pub const LAYOUT_PACKED: u32 = 3; // compactly serialised; pointers occupy a 1-byte placeholder

#[derive(Debug, Clone)]
pub struct DataMember {
    pub name: String,
    pub type_id: u32,
    pub offset: u32,
    pub size: u32,
    pub flags: u32,
    pub fixed_array_size: u32,
    /// Index into `Namespace::classes` of the class that declares this member.
    pub owner: usize,
    pub type_name: String,
}

impl DataMember {
    /// Packed pointers/arrays are 1-byte placeholders resolved by fixups.
    pub fn is_pointer_like(&self) -> bool {
        self.flags & 0x8000_0000 != 0 || self.flags & 0x2 != 0
    }
}

#[derive(Debug, Clone)]
pub struct ClassDescriptor {
    /// 1-based id as referenced by instance lists / super ids.
    pub class_id: u32,
    pub name: String,
    pub super_id: u32,
    pub packed_size: u32,
    pub flags: u32,
    pub raw: [u32; 9],
    pub members: Vec<DataMember>,
    /// Index into `Namespace::classes` of the super class.
    pub super_class: Option<usize>,
}

impl ClassDescriptor {
    pub fn layout_kind(&self) -> u32 {
        self.packed_size >> 28
    }

    pub fn size(&self) -> usize {
        (self.packed_size & 0xFFFF) as usize
    }
}

#[derive(Debug, Clone)]
pub struct Namespace {
    pub raw: Vec<u8>,
    pub type_names: Vec<String>,
    pub classes: Vec<ClassDescriptor>,
    pub default_buffer_count: u32,
    pub default_buffer_size: u32,
}

impl Namespace {
    pub fn parse(raw: &[u8]) -> Result<Namespace> {
        let h = |i: usize| u32_at(raw, 4 * i);
        let (marker, size, n_types, n_classes, n_members, strings_size, dbc, dbs) =
            (h(0)?, h(1)?, h(2)? as usize, h(3)? as usize, h(4)? as usize, h(5)? as usize, h(6)?, h(7)?);
        if marker != NAMESPACE_MARKER {
            return phyre(format!("bad namespace marker {marker:#x}"));
        }
        let mut pos = 32;
        let type_offsets: Vec<u32> = (0..n_types).map(|i| u32_at(raw, pos + 4 * i)).collect::<Result<_>>()?;
        pos += 4 * n_types;
        let mut class_rows = Vec::with_capacity(n_classes);
        for i in 0..n_classes {
            let mut row = [0u32; 9];
            for (j, slot) in row.iter_mut().enumerate() {
                *slot = u32_at(raw, pos + 36 * i + 4 * j)?;
            }
            class_rows.push(row);
        }
        pos += 36 * n_classes;
        let mut member_rows = Vec::with_capacity(n_members);
        for i in 0..n_members {
            let mut row = [0u32; 6];
            for (j, slot) in row.iter_mut().enumerate() {
                *slot = u32_at(raw, pos + 24 * i + 4 * j)?;
            }
            member_rows.push(row);
        }
        pos += 24 * n_members;
        let Some(strings) = raw.get(pos..pos + strings_size) else {
            return phyre("namespace string table truncated");
        };
        // Default-value buffers (used by some level files) follow the strings.
        if pos + strings_size + dbs as usize != size as usize {
            return phyre("namespace size mismatch");
        }

        let type_names: Vec<String> = type_offsets.iter().map(|&off| cstring(strings, off as usize)).collect();
        let mut classes = Vec::with_capacity(n_classes);
        let mut member_index = 0usize;
        for (i, row) in class_rows.iter().enumerate() {
            let mut desc = ClassDescriptor {
                class_id: i as u32 + 1,
                name: cstring(strings, row[2] as usize),
                super_id: row[0],
                packed_size: row[1],
                flags: row[7],
                raw: *row,
                members: Vec::new(),
                super_class: None,
            };
            for j in 0..row[3] as usize {
                let Some(m) = member_rows.get(member_index + j) else {
                    return phyre("namespace member table truncated");
                };
                desc.members.push(DataMember {
                    name: cstring(strings, m[0] as usize),
                    type_id: m[1],
                    offset: m[2],
                    size: m[3],
                    flags: m[4],
                    fixed_array_size: m[5],
                    owner: i,
                    type_name: String::new(),
                });
            }
            member_index += row[3] as usize;
            classes.push(desc);
        }

        let mut ns = Namespace { raw: raw.to_vec(), type_names, classes, default_buffer_count: dbc, default_buffer_size: dbs };
        let n = ns.classes.len();
        for desc in &mut ns.classes {
            if desc.super_id > 0 && desc.super_id as usize <= n {
                desc.super_class = Some(desc.super_id as usize - 1);
            }
        }
        for ci in 0..n {
            for mi in 0..ns.classes[ci].members.len() {
                let name = ns.type_name(ns.classes[ci].members[mi].type_id);
                ns.classes[ci].members[mi].type_name = name;
            }
        }
        Ok(ns)
    }

    /// Type ids index primitive types directly; class ids follow them, 1-based.
    pub fn type_name(&self, type_id: u32) -> String {
        let t = type_id as usize;
        if t < self.type_names.len() {
            return self.type_names[t].clone();
        }
        match self.class_for_type(type_id) {
            Some(ci) => self.classes[ci].name.clone(),
            None => format!("<type {type_id}>"),
        }
    }

    /// Class index for a member type id, when that type is a class.
    pub fn class_for_type(&self, type_id: u32) -> Option<usize> {
        let t = type_id as usize;
        let n = self.type_names.len();
        if t >= n + 1 && t - n - 1 < self.classes.len() { Some(t - n - 1) } else { None }
    }

    pub fn class_by_id(&self, class_id: u32) -> &ClassDescriptor {
        &self.classes[class_id as usize - 1]
    }

    pub fn find_class(&self, name: &str) -> Option<usize> {
        self.classes.iter().position(|c| c.name == name)
    }

    /// This class followed by its ancestors (class indices).
    pub fn lineage(&self, class: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = Some(class);
        while let Some(ci) = cur {
            if out.contains(&ci) {
                break;
            }
            out.push(ci);
            cur = self.classes[ci].super_class;
        }
        out
    }

    /// Members of this class and every base class, sorted by offset.
    pub fn all_members(&self, class: usize) -> Vec<&DataMember> {
        let mut members: Vec<&DataMember> = Vec::new();
        for ci in self.lineage(class).into_iter().rev() {
            members.extend(self.classes[ci].members.iter());
        }
        members.sort_by(|a, b| (a.offset, &a.name).cmp(&(b.offset, &b.name)));
        members
    }

    pub fn is_a(&self, class: usize, name: &str) -> bool {
        self.lineage(class).into_iter().any(|ci| self.classes[ci].name == name)
    }
}
