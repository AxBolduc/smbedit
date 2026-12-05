//! Minimal DDS reading/writing for the texture formats the game uses.

use crate::error::{Error, Result};

pub const DDSD_CAPS: u32 = 0x1;
pub const DDSD_HEIGHT: u32 = 0x2;
pub const DDSD_WIDTH: u32 = 0x4;
pub const DDSD_PITCH: u32 = 0x8;
pub const DDSD_PIXELFORMAT: u32 = 0x1000;
pub const DDSD_MIPMAPCOUNT: u32 = 0x20000;
pub const DDSD_LINEARSIZE: u32 = 0x80000;
pub const DDPF_ALPHAPIXELS: u32 = 0x1;
pub const DDPF_FOURCC: u32 = 0x4;
pub const DDPF_RGB: u32 = 0x40;
pub const DDSCAPS_COMPLEX: u32 = 0x8;
pub const DDSCAPS_TEXTURE: u32 = 0x1000;
pub const DDSCAPS_MIPMAP: u32 = 0x40_0000;

/// The pixel formats the game uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Dxt1,
    Dxt3,
    Dxt5,
    Rgba8,
    Argb8,
}

impl Format {
    pub const ALL: [Format; 5] = [Format::Dxt1, Format::Dxt3, Format::Dxt5, Format::Rgba8, Format::Argb8];

    pub fn name(self) -> &'static str {
        match self {
            Format::Dxt1 => "DXT1",
            Format::Dxt3 => "DXT3",
            Format::Dxt5 => "DXT5",
            Format::Rgba8 => "RGBA8",
            Format::Argb8 => "ARGB8",
        }
    }

    pub fn parse(name: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.name().eq_ignore_ascii_case(name))
    }

    pub fn description(self) -> &'static str {
        match self {
            Format::Dxt1 => "DXT1 / BC1 - no or 1-bit alpha, 4 bpp",
            Format::Dxt3 => "DXT3 / BC2 - sharp alpha, 8 bpp",
            Format::Dxt5 => "DXT5 / BC3 - smooth alpha, 8 bpp",
            Format::Rgba8 => "RGBA8 - uncompressed, 32 bpp",
            Format::Argb8 => "ARGB8 - uncompressed (BGRA in memory), 32 bpp",
        }
    }

    /// Bytes per 4x4 block for block-compressed formats.
    pub fn block_bytes(self) -> Option<usize> {
        match self {
            Format::Dxt1 => Some(8),
            Format::Dxt3 | Format::Dxt5 => Some(16),
            _ => None,
        }
    }

    pub fn is_block(self) -> bool {
        self.block_bytes().is_some()
    }

    /// Channel masks (R, G, B, A) for the uncompressed formats, as stored in memory.
    pub fn rgba_masks(self) -> Option<[u32; 4]> {
        match self {
            Format::Rgba8 => Some([0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000]), // bytes R,G,B,A
            Format::Argb8 => Some([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]), // bytes B,G,R,A
            _ => None,
        }
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

fn dxgi_to_format(dxgi: u32) -> Option<Format> {
    Some(match dxgi {
        71 | 72 => Format::Dxt1,
        74 | 75 => Format::Dxt3,
        77 | 78 => Format::Dxt5,
        28 | 29 => Format::Rgba8,
        87 | 91 => Format::Argb8,
        _ => return None,
    })
}

pub fn mip_size(fmt: Format, width: usize, height: usize) -> usize {
    match fmt.block_bytes() {
        Some(b) => width.div_ceil(4).max(1) * height.div_ceil(4).max(1) * b,
        None => width * height * 4,
    }
}

pub fn mip_dimensions(width: usize, height: usize, levels: usize) -> Vec<(usize, usize)> {
    (0..levels).map(|i| ((width >> i).max(1), (height >> i).max(1))).collect()
}

pub fn chain_size(fmt: Format, width: usize, height: usize, levels: usize) -> usize {
    mip_dimensions(width, height, levels).into_iter().map(|(w, h)| mip_size(fmt, w, h)).sum()
}

/// Vertically flip one mip level without re-encoding (lossless for DXT).
///
/// The game stores textures bottom row first; tools expect top row first. The operation is its
/// own inverse.
pub fn flip_level(fmt: Format, width: usize, height: usize, data: &[u8]) -> Vec<u8> {
    let Some(size) = fmt.block_bytes() else {
        let stride = width * 4;
        let mut out = Vec::with_capacity(stride * height);
        for row in data[..(stride * height).min(data.len())].chunks(stride).rev() {
            out.extend_from_slice(row);
        }
        return out;
    };
    let (bw, bh) = (width.div_ceil(4).max(1), height.div_ceil(4).max(1));
    let stride = bw * size;
    let used = height.min(4); // tiny mips only use the first rows of a block
    let mut out = Vec::with_capacity(stride * bh);
    for row in data[..(stride * bh).min(data.len())].chunks(stride).rev() {
        for block in row.chunks(size) {
            out.extend(flip_block(fmt, block, used));
        }
    }
    out
}

fn flip_rows<T: Copy>(rows: &mut [T], used: usize) {
    rows[..used].reverse();
}

fn flip_color_block(block: &[u8], used: usize) -> Vec<u8> {
    let mut out = block[..4].to_vec();
    let mut rows = [block[4], block[5], block[6], block[7]];
    flip_rows(&mut rows, used);
    out.extend_from_slice(&rows);
    out
}

fn flip_block(fmt: Format, block: &[u8], used: usize) -> Vec<u8> {
    if block.len() < fmt.block_bytes().unwrap_or(0) {
        return block.to_vec();
    }
    match fmt {
        Format::Dxt1 => flip_color_block(block, used),
        Format::Dxt3 => {
            let mut rows: Vec<[u8; 2]> = (0..4).map(|r| [block[2 * r], block[2 * r + 1]]).collect();
            flip_rows(&mut rows, used);
            let mut out: Vec<u8> = rows.into_iter().flatten().collect();
            out.extend(flip_color_block(&block[8..], used));
            out
        }
        _ => {
            // DXT5: two endpoints then 16 x 3-bit indices (4 rows of 12 bits).
            let mut bits = 0u64;
            for (i, &b) in block[2..8].iter().enumerate() {
                bits |= u64::from(b) << (8 * i);
            }
            let mut rows: Vec<u64> = (0..4).map(|r| (bits >> (12 * r)) & 0xFFF).collect();
            flip_rows(&mut rows, used);
            let packed: u64 = rows.iter().enumerate().map(|(r, v)| v << (12 * r)).sum();
            let mut out = block[..2].to_vec();
            out.extend_from_slice(&packed.to_le_bytes()[..6]);
            out.extend(flip_color_block(&block[8..], used));
            out
        }
    }
}

pub fn flip_chain(fmt: Format, width: usize, height: usize, levels: usize, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut pos = 0;
    for (w, h) in mip_dimensions(width, height, levels) {
        let n = mip_size(fmt, w, h);
        let end = (pos + n).min(data.len());
        out.extend(flip_level(fmt, w, h, &data[pos.min(end)..end]));
        pos += n;
    }
    out
}

#[derive(Debug, Clone)]
pub struct DdsImage {
    pub fmt: Format,
    pub width: usize,
    pub height: usize,
    pub levels: usize,
    /// Mip chain, level 0 first.
    pub data: Vec<u8>,
}

fn push_u32s(out: &mut Vec<u8>, vals: &[u32]) {
    for v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

pub fn build_dds(fmt: Format, width: usize, height: usize, levels: usize, data: &[u8]) -> Vec<u8> {
    let mut flags = DDSD_CAPS | DDSD_HEIGHT | DDSD_WIDTH | DDSD_PIXELFORMAT;
    let mut caps = DDSCAPS_TEXTURE;
    if levels > 1 {
        flags |= DDSD_MIPMAPCOUNT;
        caps |= DDSCAPS_COMPLEX | DDSCAPS_MIPMAP;
    }
    let mut pf = Vec::with_capacity(32);
    let pitch;
    if fmt.is_block() {
        flags |= DDSD_LINEARSIZE;
        pitch = mip_size(fmt, width, height) as u32;
        push_u32s(&mut pf, &[32, DDPF_FOURCC]);
        pf.extend_from_slice(fmt.name().as_bytes());
        push_u32s(&mut pf, &[0, 0, 0, 0, 0]);
    } else {
        flags |= DDSD_PITCH;
        pitch = (width * 4) as u32;
        let [r, g, b, a] = fmt.rgba_masks().expect("uncompressed format");
        push_u32s(&mut pf, &[32, DDPF_RGB | DDPF_ALPHAPIXELS, 0, 32, r, g, b, a]);
    }
    let mut out = Vec::with_capacity(128 + data.len());
    out.extend_from_slice(b"DDS ");
    push_u32s(&mut out, &[124, flags, height as u32, width as u32, pitch, 0, levels as u32]);
    out.extend_from_slice(&[0u8; 44]);
    out.extend_from_slice(&pf);
    push_u32s(&mut out, &[caps, 0, 0, 0, 0]);
    debug_assert_eq!(out.len(), 128);
    out.extend_from_slice(data);
    out
}

pub fn parse_dds(blob: &[u8]) -> Result<DdsImage> {
    let err = |m: &str| Error::Texture(m.to_string());
    if blob.len() < 128 || &blob[..4] != b"DDS " {
        return Err(err("not a DDS file"));
    }
    let u = |pos: usize| u32::from_le_bytes([blob[pos], blob[pos + 1], blob[pos + 2], blob[pos + 3]]);
    let (height, width, levels) = (u(12) as usize, u(16) as usize, u(28) as usize);
    let levels = levels.max(1);
    let (pf_flags, fourcc, bits) = (u(80), &blob[84..88], u(88));
    let masks = [u(92), u(96), u(100), u(104)];
    let mut offset = 128;
    let fmt = if pf_flags & DDPF_FOURCC != 0 {
        let code: String = fourcc.iter().map(|&b| b as char).collect();
        if code == "DX10" {
            if blob.len() < 148 {
                return Err(err("DDS file is truncated"));
            }
            let dxgi = u(128);
            offset = 148;
            dxgi_to_format(dxgi).ok_or_else(|| Error::Texture(format!("unsupported DXGI format {dxgi}")))?
        } else {
            match Format::parse(&code).filter(|f| f.is_block()) {
                Some(f) => f,
                None => return Err(Error::Texture(format!("unsupported DDS FourCC {code:?} (use DXT1, DXT3 or DXT5)"))),
            }
        }
    } else if pf_flags & DDPF_RGB != 0 && bits == 32 {
        [Format::Rgba8, Format::Argb8]
            .into_iter()
            .find(|f| f.rgba_masks() == Some(masks))
            .ok_or_else(|| err("unsupported 32-bit DDS channel layout"))?
    } else {
        return Err(err("unsupported DDS pixel format"));
    };
    let need = chain_size(fmt, width, height, levels);
    let data = blob.get(offset..offset + need).ok_or_else(|| err("DDS file is truncated"))?;
    Ok(DdsImage { fmt, width, height, levels, data: data.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    #[test]
    fn flip_is_involution() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        for fmt in Format::ALL {
            for (w, h) in [(16, 8), (4, 4), (2, 2), (1, 1), (8, 2)] {
                let n = chain_size(fmt, w, h, 1);
                let data: Vec<u8> = (0..n).map(|_| rng.r#gen()).collect();
                assert_eq!(flip_level(fmt, w, h, &flip_level(fmt, w, h, &data)), data, "{fmt} {w}x{h}");
            }
        }
    }

    #[test]
    fn dds_roundtrip() {
        let data: Vec<u8> = (0..64u8).collect();
        let blob = build_dds(Format::Dxt5, 8, 8, 1, &data);
        let parsed = parse_dds(&blob).unwrap();
        assert_eq!((parsed.fmt, parsed.width, parsed.height, parsed.levels), (Format::Dxt5, 8, 8, 1));
        assert_eq!(parsed.data, data);
        let rgba = build_dds(Format::Argb8, 2, 2, 2, &[7u8; 20]);
        assert_eq!(parse_dds(&rgba).unwrap().fmt, Format::Argb8);
    }
}
