//! Decoding/re-encoding of packed *array fixups* and safe array resizing.
//!
//! Packed objects store variable-length data (strings, byte blobs such as XML or an SQLite
//! database) in the "arrays" region that follows each instance list's objects. The array-fixup
//! stream tells the loader where each array lives.
//!
//! For the simple stream encoding used by textures, GUI assets, fonts, the game database and UI
//! animations, each instance list contributes groups of:
//!
//! ```text
//! header      1 byte   0x00 = explicit size follows, 0x08 = NUL-terminated string
//! member      LEB128   (byte offset of the pointer inside the object << 1) | 1
//! per object  [LEB128 size]  LEB128 offset-into-arrays-region
//! ```
//!
//! Arrays are placed sequentially at 2-byte alignment and every instance list except the last is
//! padded to 8 bytes. Files that use richer encodings (3D models, levels, skeletal animation) are
//! *not* decoded here; `try_parse` returns `None` for them and the editor treats them as
//! read-only.
//!
//! Resizing is only offered when re-encoding and re-laying-out the unmodified file reproduces the
//! original bytes exactly (`ArrayModel::can_resize`).

use std::ops::Range;

use super::binary::{align, find_nul, put_u32, read_leb128, rstrip_nul, u32_at, write_leb128};
use super::cluster::Cluster;
use super::objects::resolve_member_path;
use crate::error::{Result, value};

pub const HDR_EXPLICIT: u8 = 0x00;
pub const HDR_STRING: u8 = 0x08;
pub const ARRAY_ALIGNMENT: usize = 2;
pub const LIST_ALIGNMENT: usize = 8;

#[derive(Debug, Clone)]
pub struct ArraySlot {
    pub list_index: usize,
    pub object_index: usize,
    /// Offset of the pointer placeholder inside the object.
    pub member_offset: usize,
    pub explicit_size: bool,
    pub offset: usize,
    pub data: Vec<u8>,
    pub member_path: String,
    pub container_type: String,
}

impl ArraySlot {
    pub fn is_string(&self) -> bool {
        !self.explicit_size
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(rstrip_nul(&self.data)).into_owned()
    }
}

#[derive(Debug, Clone)]
pub struct FixupGroup {
    pub list_index: usize,
    pub header: u8,
    pub member_code: u64,
    /// Range into `ArrayModel::slots`.
    pub slots: Range<usize>,
}

/// The decoded array-fixup stream of one cluster. Methods that change arrays take the cluster
/// they were parsed from.
#[derive(Debug, Clone)]
pub struct ArrayModel {
    pub groups: Vec<FixupGroup>,
    pub slots: Vec<ArraySlot>,
}

impl ArrayModel {
    pub fn try_parse(cluster: &Cluster) -> Option<ArrayModel> {
        Self::parse(cluster).ok()
    }

    fn parse(cluster: &Cluster) -> Result<ArrayModel> {
        let stream = &cluster.array_fixups;
        let mut pos = 0usize;
        let mut groups = Vec::new();
        let mut slots = Vec::new();
        for (li, il) in cluster.instance_lists.iter().enumerate() {
            let mut remaining = il.array_fixup_count as i64;
            if remaining != 0 && il.count == 0 {
                return value("array fixups on an empty instance list");
            }
            let arrays = il.arrays();
            while remaining > 0 {
                let Some(&header) = stream.get(pos) else { return value("truncated array fixup stream") };
                pos += 1;
                if header != HDR_EXPLICIT && header != HDR_STRING {
                    return value(format!("unsupported array fixup header {header:#x}"));
                }
                let (member_code, p) = read_leb128(stream, pos)?;
                pos = p;
                if member_code & 1 == 0 {
                    return value("unexpected member code");
                }
                let start = slots.len();
                for obj in 0..il.count as usize {
                    let mut size = None;
                    if header == HDR_EXPLICIT {
                        let (s, p) = read_leb128(stream, pos)?;
                        size = Some(s as usize);
                        pos = p;
                    }
                    let (offset, p) = read_leb128(stream, pos)?;
                    pos = p;
                    let offset = offset as usize;
                    let size = match size {
                        Some(s) => s,
                        None => match find_nul(arrays, offset) {
                            Some(end) => end - offset + 1,
                            None => return value("unterminated string"),
                        },
                    };
                    if offset + size > arrays.len() {
                        return value("array outside of arrays region");
                    }
                    slots.push(ArraySlot {
                        list_index: li,
                        object_index: obj,
                        member_offset: (member_code >> 1) as usize,
                        explicit_size: header == HDR_EXPLICIT,
                        offset,
                        data: arrays[offset..offset + size].to_vec(),
                        member_path: String::new(),
                        container_type: String::new(),
                    });
                }
                groups.push(FixupGroup { list_index: li, header, member_code, slots: start..slots.len() });
                remaining -= il.count as i64;
            }
            if remaining != 0 {
                return value("array fixup count mismatch");
            }
        }
        if pos != stream.len() {
            return value("trailing bytes in array fixup stream");
        }
        let mut model = ArrayModel { groups, slots };
        model.annotate(cluster);
        Ok(model)
    }

    fn annotate(&mut self, cluster: &Cluster) {
        for slot in &mut self.slots {
            let il = &cluster.instance_lists[slot.list_index];
            let (path, container) = resolve_member_path(&cluster.namespace, il.class, slot.member_offset, 0);
            slot.member_path = path;
            slot.container_type = container;
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for group in &self.groups {
            out.push(group.header);
            out.extend(write_leb128(group.member_code));
            for slot in &self.slots[group.slots.clone()] {
                if group.header == HDR_EXPLICIT {
                    out.extend(write_leb128(slot.data.len() as u64));
                }
                out.extend(write_leb128(slot.offset as u64));
            }
        }
        out
    }

    /// Slot indices of one instance list, ordered by their offset in the arrays region.
    fn sorted_slots(&self, list_index: usize) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.slots.len()).filter(|&i| self.slots[i].list_index == list_index).collect();
        idx.sort_by_key(|&i| self.slots[i].offset);
        idx
    }

    pub fn slots_for_list(&self, list_index: usize) -> Vec<&ArraySlot> {
        self.slots.iter().filter(|s| s.list_index == list_index).collect()
    }

    /// Lay the list's arrays out the way the original serializer does.
    fn layout(&self, cluster: &Cluster, list_index: usize) -> Option<(Vec<u8>, Vec<usize>)> {
        let il = &cluster.instance_lists[list_index];
        let order = self.sorted_slots(list_index);
        if order.is_empty() {
            return None;
        }
        let mut arrays = Vec::new();
        let mut offsets = Vec::new();
        for &i in &order {
            arrays.resize(align(arrays.len(), ARRAY_ALIGNMENT), 0);
            offsets.push(arrays.len());
            arrays.extend_from_slice(&self.slots[i].data);
        }
        let is_last = list_index == cluster.instance_lists.len() - 1;
        if !is_last {
            let objects = il.objects_size as usize;
            let total = align(objects + arrays.len(), LIST_ALIGNMENT);
            arrays.resize(total - objects, 0);
        }
        Some((arrays, offsets))
    }

    /// True if this list's arrays can be re-laid-out byte-identically.
    pub fn can_resize(&self, cluster: &Cluster, list_index: usize) -> bool {
        if self.encode() != cluster.array_fixups {
            return false;
        }
        let order = self.sorted_slots(list_index);
        let Some((arrays, offsets)) = self.layout(cluster, list_index) else {
            return false;
        };
        if offsets != order.iter().map(|&i| self.slots[i].offset).collect::<Vec<_>>() {
            return false;
        }
        arrays == cluster.instance_lists[list_index].arrays()
    }

    /// Where the element count of a `PArray<PUInt8>` lives, if applicable.
    pub fn count_field_offset(&self, cluster: &Cluster, slot: usize) -> Option<usize> {
        let s = &self.slots[slot];
        if !s.explicit_size || s.container_type != "PArray<PUInt8>" {
            return None;
        }
        let il = &cluster.instance_lists[s.list_index];
        let pos = (s.object_index * il.stride + s.member_offset).checked_sub(4)?;
        let current = u32_at(&il.data, pos).ok()?;
        (current as usize == s.data.len()).then_some(pos)
    }

    pub fn is_editable(&self, cluster: &Cluster, slot: usize) -> bool {
        if !self.can_resize(cluster, self.slots[slot].list_index) {
            return false;
        }
        if self.slots[slot].explicit_size {
            return self.count_field_offset(cluster, slot).is_some();
        }
        true
    }

    pub fn set_data(&mut self, cluster: &mut Cluster, slot: usize, mut data: Vec<u8>) -> Result<()> {
        if self.slots[slot].is_string() && data.last() != Some(&0) {
            data.push(0);
        }
        if !self.is_editable(cluster, slot) {
            return value("this array cannot be safely resized in this file");
        }
        let count_pos = self.count_field_offset(cluster, slot);
        let list_index = self.slots[slot].list_index;
        let len = data.len();
        self.slots[slot].data = data;
        if let Some(pos) = count_pos {
            put_u32(&mut cluster.instance_lists[list_index].data, pos, len as u32);
        }
        self.relayout(cluster, list_index);
        Ok(())
    }

    fn relayout(&mut self, cluster: &mut Cluster, list_index: usize) {
        let order = self.sorted_slots(list_index);
        let (arrays, offsets) = self.layout(cluster, list_index).expect("list has arrays");
        for (&i, off) in order.iter().zip(offsets) {
            self.slots[i].offset = off;
        }
        let il = &mut cluster.instance_lists[list_index];
        let objects = il.objects_size as usize;
        il.data.truncate(objects);
        il.data.extend_from_slice(&arrays);
        il.arrays_size = arrays.len() as u32;
        il.size = il.data.len() as u32;
        cluster.array_fixups = self.encode();
    }
}
