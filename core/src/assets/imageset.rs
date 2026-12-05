//! CEGUI imageset regions: named sub-images of a texture addressed by pixel position.

use image::{RgbaImage, imageops};
use regex::Regex;

use super::texture::resize_rgba;
use crate::error::{Result, value};
use crate::util::natural_cmp;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub name: String,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Region {
    pub fn label(&self) -> String {
        format!("{}   ({}×{} @ {},{})", self.name, self.w, self.h, self.x, self.y)
    }
}

/// Every `<Image Name=".." XPos=".." YPos=".." Width=".." Height=".."/>` in imageset XML.
pub fn parse_regions(xml: &str) -> Vec<Region> {
    let tag = Regex::new(r"<Image\b([^>]*)/?>").expect("regex");
    let attr = Regex::new(r#"(\w+)\s*=\s*"([^"]*)""#).expect("regex");
    let mut out = Vec::new();
    for t in tag.captures_iter(xml) {
        let mut get = std::collections::HashMap::new();
        for a in attr.captures_iter(&t[1]) {
            get.insert(a[1].to_string(), a[2].to_string());
        }
        let num = |k: &str| get.get(k).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0);
        if let (Some(x), Some(y), Some(w), Some(h)) = (num("XPos"), num("YPos"), num("Width"), num("Height")) {
            out.push(Region {
                name: get.get("Name").cloned().unwrap_or_else(|| "?".into()),
                x: x as u32,
                y: y as u32,
                w: w as u32,
                h: h as u32,
            });
        }
    }
    out
}

/// Regions in natural name order (`"2"` before `"10"`).
pub fn sorted(regions: &[Region]) -> Vec<Region> {
    let mut v = regions.to_vec();
    v.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    v
}

/// The region cut out of the full upright texture.
pub fn crop(full: &RgbaImage, r: &Region) -> Result<RgbaImage> {
    if r.w == 0 || r.h == 0 || r.x + r.w > full.width() || r.y + r.h > full.height() {
        return value(format!("region '{}' lies outside the texture", r.name));
    }
    Ok(imageops::crop_imm(full, r.x, r.y, r.w, r.h).to_image())
}

/// Paste `patch` into `r` on a copy of `full`: scaled to fit keeping its aspect ratio, centred,
/// on a transparent background.
pub fn paste_into_region(full: &RgbaImage, r: &Region, patch: &RgbaImage) -> Result<RgbaImage> {
    if r.w == 0 || r.h == 0 || r.x + r.w > full.width() || r.y + r.h > full.height() {
        return value(format!("region '{}' lies outside the texture", r.name));
    }
    if patch.width() == 0 || patch.height() == 0 {
        return value("the image is empty");
    }
    let scale = (r.w as f64 / patch.width() as f64).min(r.h as f64 / patch.height() as f64);
    let size = (((patch.width() as f64 * scale).round() as u32).max(1), ((patch.height() as f64 * scale).round() as u32).max(1));
    let patch = if size != patch.dimensions() { resize_rgba(patch, size.0, size.1) } else { patch.clone() };
    let mut tile = RgbaImage::new(r.w, r.h);
    imageops::replace(&mut tile, &patch, ((r.w - patch.width()) / 2) as i64, ((r.h - patch.height()) / 2) as i64);
    let mut out = full.clone();
    imageops::replace(&mut out, &tile, r.x as i64, r.y as i64);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_regions() {
        let xml = r#"<Imageset><Image Name="8" XPos="17" YPos="514" Width="500" Height="500.0" /><Image Name="bad" XPos="x"/></Imageset>"#;
        let r = parse_regions(xml);
        assert_eq!(r, [Region { name: "8".into(), x: 17, y: 514, w: 500, h: 500 }]);
    }

    #[test]
    fn pastes_centred() {
        let full = RgbaImage::new(8, 8);
        let r = Region { name: "a".into(), x: 2, y: 2, w: 4, h: 2 };
        let patch = RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        let out = paste_into_region(&full, &r, &patch).unwrap();
        assert_eq!(out.get_pixel(2, 2)[3], 0); // left of the centred 2x2
        assert_eq!(out.get_pixel(3, 3), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(out.get_pixel(5, 2)[3], 0);
        assert_eq!(out.get_pixel(0, 0)[3], 0);
    }
}
