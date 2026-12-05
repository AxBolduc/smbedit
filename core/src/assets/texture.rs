//! 2D textures stored in `PTexture2D` clusters (`*.dds.mt`, `*.png.mt`, imagesets).
//!
//! Object layout of the packed `PTexture2D` (22 bytes):
//!
//! ```text
//! 0x00 u8   m_format       placeholder -> user fixup "DXT1"/"DXT3"/"DXT5"/"RGBA8"/"ARGB8"
//! 0x01 u8   m_memoryType
//! 0x02 u32  m_mipmapCount  number of mips *below* the top level (0 = no mips)
//! 0x06 u32  m_maxMipLevel  floor(log2(max(width, height)))
//! 0x0A u32  m_textureFlags
//! 0x0E u32  m_width
//! 0x12 u32  m_height
//! ```
//!
//! The pixel data is the cluster's GPU tail: a standard mip chain, level 0 first. Rows are stored
//! **bottom-up**; everything this module returns or accepts (images, DDS files) is top-down, i.e.
//! the way the art was authored.

use image::{Rgba32FImage, RgbaImage, imageops};

use super::dds::{Format, build_dds, chain_size, flip_chain, mip_dimensions, parse_dds};
use crate::error::{Error, Result};
use crate::phyre::Cluster;
use crate::phyre::binary::{put_u32, u32_at};
use crate::phyre::cluster::h;

const OBJ_SIZE: usize = 22;

fn tex_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Texture(msg.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureInfo {
    pub fmt: Format,
    pub width: usize,
    pub height: usize,
    pub levels: usize,
    pub memory_type: u8,
    pub flags: u32,
}

impl TextureInfo {
    pub fn has_mips(&self) -> bool {
        self.levels > 1
    }

    pub fn level_size(&self, level: usize) -> (usize, usize) {
        ((self.width >> level).max(1), (self.height >> level).max(1))
    }
}

/// Handle to the single `PTexture2D` inside a cluster. Methods take that cluster.
#[derive(Debug, Clone, Copy)]
pub struct Texture {
    list: usize,
    format_fixup: usize,
}

fn floor_log2(v: usize) -> usize {
    (usize::BITS - 1 - v.max(1).leading_zeros()) as usize
}

impl Texture {
    pub fn is_texture(cluster: &Cluster) -> bool {
        let lists = cluster.lists_of("PTexture2D", false);
        lists.len() == 1 && cluster.instance_lists[lists[0]].count == 1
    }

    pub fn new(cluster: &Cluster) -> Result<Texture> {
        let lists = cluster.lists_of("PTexture2D", false);
        if lists.len() != 1 || cluster.instance_lists[lists[0]].count != 1 {
            return tex_err("file does not contain exactly one PTexture2D");
        }
        if cluster.instance_lists[lists[0]].data.len() < OBJ_SIZE {
            return tex_err("PTexture2D object is truncated");
        }
        let formats: Vec<usize> = (0..cluster.user_fixups.len())
            .filter(|&i| cluster.namespace.type_name(cluster.user_fixups[i].type_id) == "PTextureFormatBase")
            .collect();
        if formats.len() != 1 {
            return tex_err("could not determine the texture format");
        }
        let tex = Texture { list: lists[0], format_fixup: formats[0] };
        let name = cluster.user_fixups[tex.format_fixup].text();
        if Format::parse(&name).is_none() {
            return tex_err(format!("unsupported texture format {name}"));
        }
        let info = tex.info(cluster);
        if chain_size(info.fmt, info.width, info.height, info.levels) != cluster.gpu_data.len() {
            return tex_err("texture data size does not match its header");
        }
        Ok(tex)
    }

    // ------------------------------------------------------------------ read
    pub fn info(&self, cluster: &Cluster) -> TextureInfo {
        let d = &cluster.instance_lists[self.list].data;
        let fmt = Format::parse(&cluster.user_fixups[self.format_fixup].text()).unwrap_or(Format::Rgba8);
        let mips = u32_at(d, 2).unwrap_or(0) as usize;
        TextureInfo {
            fmt,
            width: u32_at(d, 0x0E).unwrap_or(0) as usize,
            height: u32_at(d, 0x12).unwrap_or(0) as usize,
            levels: mips + 1,
            memory_type: d[1],
            flags: u32_at(d, 0x0A).unwrap_or(0),
        }
    }

    pub fn level_data<'a>(&self, cluster: &'a Cluster, level: usize) -> &'a [u8] {
        let info = self.info(cluster);
        let offset = chain_size(info.fmt, info.width, info.height, level);
        let (w, h) = info.level_size(level);
        let size = chain_size(info.fmt, w, h, 1);
        let gpu = &cluster.gpu_data;
        &gpu[offset.min(gpu.len())..(offset + size).min(gpu.len())]
    }

    /// An upright DDS with the full mip chain (lossless).
    pub fn to_dds(&self, cluster: &Cluster) -> Vec<u8> {
        let i = self.info(cluster);
        let data = flip_chain(i.fmt, i.width, i.height, i.levels, &cluster.gpu_data);
        build_dds(i.fmt, i.width, i.height, i.levels, &data)
    }

    /// Decode a mip level to an upright RGBA image.
    pub fn to_image(&self, cluster: &Cluster, level: usize) -> RgbaImage {
        let info = self.info(cluster);
        let (w, h) = info.level_size(level);
        let mut img = decode_level(info.fmt, w, h, self.level_data(cluster, level));
        imageops::flip_vertical_in_place(&mut img);
        img
    }

    // ----------------------------------------------------------------- write
    pub fn replace_from_dds(&self, cluster: &mut Cluster, blob: &[u8]) -> Result<()> {
        let dds = parse_dds(blob)?;
        let data = flip_chain(dds.fmt, dds.width, dds.height, dds.levels, &dds.data);
        self.apply(cluster, dds.fmt, dds.width, dds.height, dds.levels, data)
    }

    /// Re-encode the texture from an upright image.
    ///
    /// `fmt` defaults to the current format and `mipmaps` to whether the texture has mips now.
    pub fn replace_from_image(
        &self,
        cluster: &mut Cluster,
        image: &RgbaImage,
        fmt: Option<Format>,
        mipmaps: Option<bool>,
        resize_to_original: bool,
    ) -> Result<()> {
        let info = self.info(cluster);
        let fmt = fmt.unwrap_or(info.fmt);
        let mipmaps = mipmaps.unwrap_or(info.has_mips());
        let resized;
        let mut image = image;
        if resize_to_original && image.dimensions() != (info.width as u32, info.height as u32) {
            resized = resize_rgba(image, info.width as u32, info.height as u32);
            image = &resized;
        }
        let (width, height) = (image.width() as usize, image.height() as usize);
        if width == 0 || height == 0 {
            return tex_err("the image is empty");
        }
        if fmt.is_block() && (width % 4 != 0 || height % 4 != 0) {
            return tex_err("DXT textures need width and height that are multiples of 4");
        }
        let levels = if mipmaps { floor_log2(width.max(height)) + 1 } else { 1 };
        let mut data = Vec::with_capacity(chain_size(fmt, width, height, levels));
        for (i, (w, h)) in mip_dimensions(width, height, levels).into_iter().enumerate() {
            if i == 0 {
                data.extend(encode_level(image, fmt));
            } else {
                data.extend(encode_level(&resize_rgba(image, w as u32, h as u32), fmt));
            }
        }
        self.apply(cluster, fmt, width, height, levels, data)
    }

    fn apply(&self, cluster: &mut Cluster, fmt: Format, width: usize, height: usize, levels: usize, data: Vec<u8>) -> Result<()> {
        if data.len() != chain_size(fmt, width, height, levels) {
            return tex_err("pixel data size does not match dimensions");
        }
        // Matches every shipped texture: last mip index, or log2(size) without mips.
        let max_mip = if levels > 1 { levels - 1 } else { floor_log2(width.max(height)) };
        let obj = &mut cluster.instance_lists[self.list].data;
        put_u32(obj, 2, (levels - 1) as u32);
        put_u32(obj, 6, max_mip as u32);
        put_u32(obj, 0x0E, width as u32);
        put_u32(obj, 0x12, height as u32);
        if fmt.name() != cluster.user_fixups[self.format_fixup].text() {
            let mut value = fmt.name().as_bytes().to_vec();
            value.push(0);
            cluster.user_fixups[self.format_fixup].value = value;
            cluster.rebuild_user_fixups();
        }
        cluster.gpu_data = data;
        cluster.header[h::MAX_TEXTURE_BUFFER_SIZE] = chain_size(fmt, width, height, 1) as u32;
        Ok(())
    }
}

fn texpresso_format(fmt: Format) -> Option<texpresso::Format> {
    match fmt {
        Format::Dxt1 => Some(texpresso::Format::Bc1),
        Format::Dxt3 => Some(texpresso::Format::Bc2),
        Format::Dxt5 => Some(texpresso::Format::Bc3),
        _ => None,
    }
}

/// Decode one stored (bottom-up) mip level to RGBA, without flipping.
pub fn decode_level(fmt: Format, w: usize, h: usize, data: &[u8]) -> RgbaImage {
    let mut px = vec![0u8; w * h * 4];
    match fmt {
        Format::Rgba8 => {
            let n = px.len().min(data.len());
            px[..n].copy_from_slice(&data[..n]);
        }
        Format::Argb8 => {
            for (dst, src) in px.chunks_exact_mut(4).zip(data.chunks_exact(4)) {
                dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
            }
        }
        _ => {
            let tf = texpresso_format(fmt).expect("block format");
            if data.len() >= tf.compressed_size(w, h) {
                tf.decompress(data, w, h, &mut px);
            }
        }
    }
    RgbaImage::from_raw(w as u32, h as u32, px).expect("buffer size matches")
}

/// Encode one upright mip level into the game's bottom-up texel data.
pub fn encode_level(image: &RgbaImage, fmt: Format) -> Vec<u8> {
    let flipped = imageops::flip_vertical(image);
    let (w, h) = (flipped.width() as usize, flipped.height() as usize);
    match fmt {
        Format::Rgba8 => flipped.into_raw(),
        Format::Argb8 => {
            let mut raw = flipped.into_raw();
            for px in raw.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            raw
        }
        _ => {
            let tf = texpresso_format(fmt).expect("block format");
            let mut out = vec![0u8; tf.compressed_size(w, h)];
            tf.compress(flipped.as_raw(), w, h, texpresso::Params::default(), &mut out);
            out
        }
    }
}

/// High-quality (Lanczos3) resize that premultiplies alpha so transparent pixels don't bleed
/// colour into their neighbours.
pub fn resize_rgba(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    if image.dimensions() == (width, height) {
        return image.clone();
    }
    let mut f = Rgba32FImage::new(image.width(), image.height());
    for (dst, src) in f.pixels_mut().zip(image.pixels()) {
        let a = src[3] as f32 / 255.0;
        *dst = image::Rgba([src[0] as f32 / 255.0 * a, src[1] as f32 / 255.0 * a, src[2] as f32 / 255.0 * a, a]);
    }
    let scaled = imageops::resize(&f, width, height, imageops::FilterType::Lanczos3);
    let mut out = RgbaImage::new(width, height);
    for (dst, src) in out.pixels_mut().zip(scaled.pixels()) {
        let a = src[3].clamp(0.0, 1.0);
        let un = |c: f32| if a > 0.0 { (c / a).clamp(0.0, 1.0) } else { 0.0 };
        let q = |v: f32| (v * 255.0).round() as u8;
        *dst = image::Rgba([q(un(src[0])), q(un(src[1])), q(un(src[2])), q(a)]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::dds::flip_level;

    #[test]
    fn flip_matches_pixel_flip() {
        for fmt in [Format::Dxt1, Format::Dxt5, Format::Rgba8, Format::Argb8] {
            let mut img = RgbaImage::new(16, 16);
            for y in 0..16 {
                for x in 0..16 {
                    img.put_pixel(x, y, image::Rgba([(x * 16) as u8, (y * 16) as u8, 128, 255]));
                }
            }
            let stored = encode_level(&img, fmt); // bottom-up, as the game stores it
            let upright = flip_level(fmt, 16, 16, &stored);
            let decoded = decode_level(fmt, 16, 16, &upright);
            let (top, bottom) = (decoded.get_pixel(0, 0), decoded.get_pixel(0, 15));
            assert!(top[1] < bottom[1], "{fmt}: green grows downwards, like the source image");
        }
    }

    #[test]
    fn resize_keeps_opaque_colour() {
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([200, 10, 30, 255]));
        let small = resize_rgba(&img, 2, 2);
        assert_eq!(small.get_pixel(1, 1), &image::Rgba([200, 10, 30, 255]));
    }
}
