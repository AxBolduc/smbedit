//! Decoding of the packed fixup streams that resolve 1-byte placeholders in packed objects:
//! *pointer fixups* (where a pointer points), *pointer-array fixups* (arrays of pointers) and
//! *array fixups* (where an array's elements live in the list's arrays region).
//!
//! All three streams share one grammar. Per instance list (in list order), groups follow until
//! the list's fixup count for that stream is reached:
//!
//! ```text
//! u8      header
//! LEB128  member     even: global data-member index << 1 (index into the flattened schema
//!                    member table, class order); odd: (byte offset in the object << 1) | 1
//! [...]              stream specific prefix (pointer fixups: shared target list)
//! presence           which objects of the list carry this member (header & 7):
//!                      0  every object
//!                      1  runs sharing one entry: `u8 kind, entry, objects` repeated until
//!                         every object is covered; kind 2/5 = LEB k + indices, 3 = all but
//!                         the listed ones, 4 = bitmask, 6 = start, stride, count
//!                      2  LEB k, k object indices; then one entry per listed object
//!                      3  LEB k, k indices of objects *without* it; then entries for the rest
//!                      4  bitmask, ceil(n/8) bytes, LSB first; then entries for set bits
//!                      5  LEB k, then k x (LEB object, entry); the object index is omitted
//!                         when the list has a single object
//!                      6  LEB start, LEB stride, LEB count; then one entry per object
//! entries            stream specific
//! ```
//!
//! ## Pointer fixups
//!
//! Header bits above the presence mode:
//!
//! | bit | meaning |
//! |---|---|
//! | 0x08 | SINGLE: one pointer, no element count |
//! | 0x10 | TARGETS_LIST: the target is an instance-list object (otherwise a user fixup) |
//! | 0x20 | SHARED_LIST: the target list follows the member, once for the whole group |
//! | 0x40 | OBJECT_START: points at the start of the object (otherwise an offset follows) |
//!
//! Entry: `index` (user fixups: 1-based), `[list]` unless shared, `[offset]` unless
//! OBJECT_START, `[count]` unless SINGLE. For members that are arrays of pointers (listed in the
//! pointer-array stream) there is no count; instead the element index follows.
//!
//!
//! ## Pointer-array fixups
//!
//! Entry: `LEB count, LEB offset` (pointer count and location of the array).
//!
//! ## Array fixups
//!
//! Header bit 0x08 marks NUL-terminated strings: the entry is just `LEB offset` into the
//! list's arrays region. Otherwise the entry is `LEB count, LEB offset` with the count in
//! elements.

use super::binary::read_leb128;
use super::cluster::Cluster;
use crate::error::{Result, value};

pub const SINGLE: u8 = 0x08;
pub const TARGETS_LIST: u8 = 0x10;
pub const SHARED_LIST: u8 = 0x20;
pub const OBJECT_START: u8 = 0x40;
pub const STRING: u8 = 0x08;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// An object (or `count` consecutive objects) of an instance list.
    Object { list: usize, index: usize, offset: usize, count: usize },
    /// A user fixup (0-based index into `Cluster::user_fixups`).
    User(usize),
}

#[derive(Debug, Clone)]
pub struct Pointer {
    pub list: usize,
    pub object: usize,
    /// Byte offset of the placeholder inside the (packed) object.
    pub member_offset: usize,
    /// Element index when the placeholder is an array of pointers.
    pub element: usize,
    pub header: u8,
    pub target: Target,
}

/// One array: `count` elements at `offset` in the list's arrays region.
#[derive(Debug, Clone)]
pub struct ArrayRef {
    pub list: usize,
    pub object: usize,
    pub member_offset: usize,
    pub header: u8,
    /// Element count; `None` for NUL-terminated strings.
    pub count: Option<usize>,
    pub offset: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Fixups {
    pub pointers: Vec<Pointer>,
    pub pointer_arrays: Vec<ArrayRef>,
    pub arrays: Vec<ArrayRef>,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8> {
        let Some(&b) = self.buf.get(self.pos) else { return value("truncated fixup stream") };
        self.pos += 1;
        Ok(b)
    }
    fn leb(&mut self) -> Result<usize> {
        let (v, p) = read_leb128(self.buf, self.pos)?;
        self.pos = p;
        Ok(v as usize)
    }
    /// An object index in a presence list of a list with `n` objects: one byte when the list
    /// has at most 256 objects, LEB128 otherwise.
    fn index(&mut self, n: usize) -> Result<usize> {
        if n <= 0x100 { Ok(self.byte()? as usize) } else { self.leb() }
    }
    fn indices(&mut self, k: usize, n: usize) -> Result<Vec<usize>> {
        (0..k).map(|_| self.index(n)).collect()
    }
    fn bitmask(&mut self, n: usize) -> Result<Vec<usize>> {
        let mut bits = Vec::with_capacity(n.div_ceil(8));
        for _ in 0..n.div_ceil(8) {
            bits.push(self.byte()?);
        }
        Ok((0..n).filter(|&i| bits[i / 8] >> (i % 8) & 1 == 1).collect())
    }
    fn done(&self, what: &str) -> Result<()> {
        if self.pos != self.buf.len() {
            return value(format!("{} trailing bytes in {what} stream", self.buf.len() - self.pos));
        }
        Ok(())
    }
}

/// Decode the presence block of one group, reading an entry (`read`) for each present object
/// and handing it to `emit`. Returns the number of entries emitted.
fn decode_group<T: Clone>(
    r: &mut Reader,
    mode: u8,
    n: usize,
    mut read: impl FnMut(&mut Reader) -> Result<T>,
    mut emit: impl FnMut(usize, T),
) -> Result<usize> {
    let objects: Vec<usize> = match mode {
        0 => (0..n).collect(),
        1 => {
            // Runs sharing one entry: [kind][entry][objects of kind], until all are covered.
            let (mut covered, mut emitted) = (0usize, 0usize);
            while covered < n {
                let kind = r.byte()?;
                let e = read(r)?;
                let objects: Vec<usize> = match kind {
                    2 | 5 => {
                        let k = r.leb()?;
                        r.indices(k, n)?
                    }
                    3 => {
                        let k = r.leb()?;
                        let absent = r.indices(k, n)?;
                        covered = n;
                        (0..n).filter(|i| !absent.contains(i)).collect()
                    }
                    4 => r.bitmask(n)?,
                    6 => {
                        let (start, stride, count) = (r.index(n)?, r.index(n)?, r.index(n)?);
                        (0..count).map(|i| start + i * stride).collect()
                    }
                    k => return value(format!("unsupported fixup run kind {k}")),
                };
                if kind != 3 {
                    if objects.is_empty() {
                        return value("empty fixup run");
                    }
                    covered += objects.len();
                }
                emitted += objects.len();
                for object in objects {
                    emit(object, e.clone());
                }
            }
            return Ok(emitted);
        }
        2 => {
            let k = r.leb()?;
            r.indices(k, n)?
        }
        3 => {
            let k = r.leb()?;
            let absent = r.indices(k, n)?;
            (0..n).filter(|i| !absent.contains(i)).collect()
        }
        4 => r.bitmask(n)?,
        5 => {
            let k = r.leb()?;
            for _ in 0..k {
                let object = if n > 1 { r.leb()? } else { 0 };
                let e = read(r)?;
                emit(object, e);
            }
            return Ok(k);
        }
        6 => {
            let (start, stride, count) = (r.index(n)?, r.index(n)?, r.index(n)?);
            (0..count).map(|i| start + i * stride).collect()
        }
        m => return value(format!("unsupported fixup presence mode {m}")),
    };
    for &object in &objects {
        let e = read(r)?;
        emit(object, e);
    }
    Ok(objects.len())
}

impl Fixups {
    pub fn parse(cluster: &Cluster) -> Result<Fixups> {
        let offsets: Vec<usize> =
            cluster.namespace.classes.iter().flat_map(|c| c.members.iter().map(|m| m.offset as usize)).collect();
        let member = |r: &mut Reader| -> Result<usize> {
            let code = r.leb()?;
            if code & 1 == 1 {
                return Ok(code >> 1);
            }
            match offsets.get(code >> 1) {
                Some(&o) => Ok(o),
                None => value(format!("fixup member index {} out of range", code >> 1)),
            }
        };

        // Pointer arrays first: pointer fixups need to know which members they are.
        let mut pointer_arrays = Vec::new();
        let mut r = Reader { buf: &cluster.pointer_array_fixups, pos: 0 };
        for (li, il) in cluster.instance_lists.iter().enumerate() {
            let mut remaining = il.pointer_array_fixup_count as usize;
            while remaining > 0 {
                let header = r.byte()?;
                let member_offset = member(&mut r)?;
                if header & !0x07 != 0 {
                    return value(format!("unsupported pointer-array fixup header {header:#x}"));
                }
                let k = decode_group(
                    &mut r,
                    header & 7,
                    il.count as usize,
                    |r| Ok((r.leb()?, r.leb()?)),
                    |object, (count, offset)| {
                        pointer_arrays.push(ArrayRef { list: li, object, member_offset, header, count: Some(count), offset })
                    },
                )?;
                remaining = remaining.checked_sub(k).ok_or_else(|| crate::Error::Value("pointer-array fixup count mismatch".into()))?;
            }
        }
        r.done("pointer-array fixup")?;

        let mut pointers = Vec::new();
        let mut r = Reader { buf: &cluster.pointer_fixups, pos: 0 };
        for (li, il) in cluster.instance_lists.iter().enumerate() {
            let mut remaining = il.pointer_fixup_count as usize;
            let n = il.count as usize;
            while remaining > 0 {
                let header = r.byte()?;
                let member_offset = member(&mut r)?;
                let shared = if header & SHARED_LIST != 0 { Some(r.leb()?) } else { None };
                let in_array = pointer_arrays.iter().any(|a| a.list == li && a.member_offset == member_offset);
                let read_entry = |r: &mut Reader| -> Result<(Target, usize)> {
                    let index = r.leb()?;
                    let target = if header & TARGETS_LIST != 0 {
                        let list = match shared {
                            Some(l) => l,
                            None => r.leb()?,
                        };
                        let offset = if header & OBJECT_START == 0 { r.leb()? } else { 0 };
                        let count = if header & SINGLE == 0 && !in_array { r.leb()? } else { 1 };
                        Target::Object { list, index, offset, count }
                    } else {
                        if header & OBJECT_START == 0 || (header & SINGLE == 0 && !in_array) {
                            return value(format!("unsupported user pointer fixup header {header:#x}"));
                        }
                        let Some(i) = index.checked_sub(1) else { return value("null user fixup reference") };
                        Target::User(i)
                    };
                    let element = if in_array { r.leb()? } else { 0 };
                    Ok((target, element))
                };
                let before = pointers.len();
                decode_group(&mut r, header & 7, n, read_entry, |object, (target, element)| {
                    pointers.push(Pointer { list: li, object, member_offset, element, header, target })
                })
                .map_err(|e| crate::Error::Value(format!("{e} (pointer header {header:#x})")))?;
                let k = pointers.len() - before;
                remaining = remaining.checked_sub(k).ok_or_else(|| crate::Error::Value("pointer fixup count mismatch".into()))?;
            }
        }
        r.done("pointer fixup")?;

        let mut arrays = Vec::new();
        let mut r = Reader { buf: &cluster.array_fixups, pos: 0 };
        for (li, il) in cluster.instance_lists.iter().enumerate() {
            let mut remaining = il.array_fixup_count as usize;
            while remaining > 0 {
                let header = r.byte()?;
                let member_offset = member(&mut r)?;
                if header & !(0x07 | STRING) != 0 {
                    return value(format!("unsupported array fixup header {header:#x}"));
                }
                let k = decode_group(
                    &mut r,
                    header & 7,
                    il.count as usize,
                    |r| {
                        let count = if header & STRING == 0 { Some(r.leb()?) } else { None };
                        Ok((count, r.leb()?))
                    },
                    |object, (count, offset)| arrays.push(ArrayRef { list: li, object, member_offset, header, count, offset }),
                )
                .map_err(|e| crate::Error::Value(format!("{e} (array header {header:#x})")))?;
                remaining = remaining.checked_sub(k).ok_or_else(|| crate::Error::Value("array fixup count mismatch".into()))?;
            }
        }
        r.done("array fixup")?;

        Ok(Fixups { pointers, pointer_arrays, arrays })
    }

    /// The (first) pointer stored at `member_offset` of object `object` in list `list`.
    pub fn pointer(&self, list: usize, object: usize, member_offset: usize) -> Option<&Target> {
        self.pointers
            .iter()
            .find(|p| p.list == list && p.object == object && p.member_offset == member_offset)
            .map(|p| &p.target)
    }

    /// All element pointers of a pointer array, ordered by element index.
    pub fn pointer_elements(&self, list: usize, object: usize, member_offset: usize) -> Vec<Target> {
        let mut v: Vec<&Pointer> =
            self.pointers.iter().filter(|p| p.list == list && p.object == object && p.member_offset == member_offset).collect();
        v.sort_by_key(|p| p.element);
        v.into_iter().map(|p| p.target).collect()
    }

    pub fn array(&self, list: usize, object: usize, member_offset: usize) -> Option<&ArrayRef> {
        self.arrays.iter().find(|a| a.list == list && a.object == object && a.member_offset == member_offset)
    }
}
