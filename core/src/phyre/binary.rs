//! Small binary helpers shared by the Phyre readers/writers.

use crate::error::{Result, phyre, value as value_err};

/// Round `value` up to a multiple of `alignment`.
pub fn align(value: usize, alignment: usize) -> usize {
    if alignment <= 1 {
        return value;
    }
    value.div_ceil(alignment) * alignment
}

/// Decode an unsigned LEB128 varint. Returns `(value, new_pos)`.
pub fn read_leb128(buf: &[u8], mut pos: usize) -> Result<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    loop {
        let Some(&byte) = buf.get(pos) else {
            return value_err("truncated LEB128 value");
        };
        pos += 1;
        if shift < 64 {
            value |= u64::from(byte & 0x7F) << shift;
        } else if byte & 0x7F != 0 {
            return value_err("LEB128 value too large");
        }
        shift += 7;
        if byte & 0x80 == 0 {
            return Ok((value, pos));
        }
    }
}

/// Encode an unsigned LEB128 varint.
pub fn write_leb128(mut value: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            out.push(byte | 0x80);
        } else {
            out.push(byte);
            return out;
        }
    }
}

pub fn u32_at(buf: &[u8], pos: usize) -> Result<u32> {
    match buf.get(pos..pos + 4) {
        Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        None => phyre("file truncated"),
    }
}

pub fn put_u32(buf: &mut [u8], pos: usize, v: u32) {
    buf[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
}

/// NUL-terminated Latin-1 string at `pos` (to the end of `buf` if unterminated).
pub fn cstring(buf: &[u8], pos: usize) -> String {
    let tail = buf.get(pos..).unwrap_or(&[]);
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    latin1(&tail[..end])
}

pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// `bytes.find(b"\0", start)`.
pub fn find_nul(buf: &[u8], start: usize) -> Option<usize> {
    buf.get(start..)?.iter().position(|&b| b == 0).map(|i| i + start)
}

/// Strip trailing NULs (`bytes.rstrip(b"\0")`).
pub fn rstrip_nul(b: &[u8]) -> &[u8] {
    let end = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
    &b[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leb128_roundtrip() {
        for v in [0u64, 1, 0x7F, 0x80, 300, 0x5FC00, (1 << 31) - 1] {
            let enc = write_leb128(v);
            assert_eq!(read_leb128(&enc, 0).unwrap(), (v, enc.len()));
        }
    }

    #[test]
    fn known_leb128() {
        // Size of the game database as stored in its array fixup.
        assert_eq!(write_leb128(392192), [0x80, 0xf8, 0x17]);
    }

    #[test]
    fn alignment() {
        assert_eq!([0, 1, 8, 9].map(|v| align(v, 8)), [0, 8, 8, 16]);
    }

    #[test]
    fn truncated_leb128() {
        assert!(read_leb128(&[0x80], 0).is_err());
    }
}
