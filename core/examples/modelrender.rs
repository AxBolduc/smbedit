//! Research tool: decode a model and software-render it to a PNG (and optionally an OBJ).
//! cargo run --release -p smbedit-core --example modelrender -- <file.DAE.mt> <out.png> [out.obj] [yaw] [pitch]
use smbedit_core::assets::model::Model;
use smbedit_core::assets::texture::Texture;
use smbedit_core::phyre::Cluster;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn media_root(file: &Path) -> Option<PathBuf> {
    let mut p = file.parent();
    while let Some(d) = p {
        if d.file_name().is_some_and(|n| n == "D3D11") { return Some(d.to_path_buf()); }
        p = d.parent();
    }
    None
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let file = Path::new(&a[1]);
    let c = Cluster::load(file).unwrap();
    let mut m = Model::parse(&c).unwrap();
    let sky: Vec<bool> = m.materials.iter().map(|mt| mt.name.to_lowercase().contains("sky")).collect();
    m.parts.retain(|p| !p.material.is_some_and(|i| sky[i]));
    let (lo, hi) = m.bounds().unwrap();
    println!("parts {} verts {} tris {} bounds {:?} {:?}", m.parts.len(), m.vertex_count(), m.triangle_count(), lo, hi);
    for (i, mat) in m.materials.iter().enumerate() {
        println!("mat {i}: {} effect={} colour={:?} tex={:?}", mat.name, mat.effect.rsplit('/').next().unwrap_or(""), mat.colour, mat.textures);
    }
    for p in m.parts.iter().take(12) {
        println!("part {:<30} mat {:?} v {} i {} uv {} uv2 {} n {} col {} skinned {}", p.name, p.material, p.positions.len(), p.indices.len(), p.uvs.len(), p.uvs2.len(), p.normals.len(), p.colors.len(), p.skinned);
    }
    if let Some(o) = a.get(3).filter(|s| s.ends_with(".obj")) { std::fs::write(o, m.to_obj(None)).unwrap(); }
    let yaw: f32 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(35.0f32).to_radians();
    let pitch: f32 = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(25.0f32).to_radians();

    // textures
    let root = media_root(file);
    let mut texcache: HashMap<String, Option<image::RgbaImage>> = HashMap::new();
    let mut tex_for = |path: &str| -> Option<image::RgbaImage> {
        texcache.entry(path.to_string()).or_insert_with(|| {
            let f = root.as_ref()?.join(format!("{path}.mt"));
            let c = Cluster::load(&f).ok()?;
            let t = Texture::new(&c).ok()?;
            Some(t.to_image(&c, 0))
        }).clone()
    };
    let mats: Vec<Option<image::RgbaImage>> = m.materials.iter().map(|mt| mt.diffuse().and_then(|p| tex_for(p))).collect();

    let (w, h) = (900usize, 700usize);
    let center = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
    let radius = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt() / 2.0;
    let (cy, sy, cp, sp) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin());
    // view: rotate around Y (yaw) then X (pitch); Y up.
    let view = |p: [f32; 3]| -> [f32; 3] {
        // Z-up -> Y-up
        let (x, y, z) = (p[0] - center[0], p[2] - center[2], -(p[1] - center[1]));
        let (x1, z1) = (x * cy - z * sy, x * sy + z * cy);
        let (y2, z2) = (y * cp - z1 * sp, y * sp + z1 * cp);
        [x1, y2, z2]
    };
    let zoom: f32 = a.get(6).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let scale = (w.min(h) as f32) * 0.45 / radius * zoom;
    let mut color = vec![[40u8, 40, 48]; w * h];
    let mut depth = vec![f32::INFINITY; w * h];
    let light = { let l = [0.4f32, 0.8, 0.45]; let n = (l[0]*l[0]+l[1]*l[1]+l[2]*l[2]).sqrt(); [l[0]/n, l[1]/n, l[2]/n] };
    for p in &m.parts {
        let tex = p.material.and_then(|i| mats[i].as_ref());
        let vs: Vec<[f32; 3]> = p.positions.iter().map(|&v| { let q = view(v); [w as f32 / 2.0 + q[0] * scale, h as f32 / 2.0 - q[1] * scale, q[2]] }).collect();
        for t in p.indices.chunks_exact(3) {
            let (i0, i1, i2) = (t[0] as usize, t[1] as usize, t[2] as usize);
            let (a, b, cc) = (vs[i0], vs[i1], vs[i2]);
            let area = (b[0] - a[0]) * (cc[1] - a[1]) - (b[1] - a[1]) * (cc[0] - a[0]);
            if area.abs() < 1e-6 { continue; }
            // flat lighting from geometric normal (world)
            let (pa, pb, pc) = (p.positions[i0], p.positions[i1], p.positions[i2]);
            let u = [pb[0]-pa[0], pb[1]-pa[1], pb[2]-pa[2]]; let v = [pc[0]-pa[0], pc[1]-pa[1], pc[2]-pa[2]];
            let mut nrm = [u[1]*v[2]-u[2]*v[1], u[2]*v[0]-u[0]*v[2], u[0]*v[1]-u[1]*v[0]];
            let nl = (nrm[0]*nrm[0]+nrm[1]*nrm[1]+nrm[2]*nrm[2]).sqrt().max(1e-12); for k in 0..3 { nrm[k] /= nl; }
            let shade = 0.35 + 0.65 * (nrm[0]*light[0]+nrm[1]*light[1]+nrm[2]*light[2]).abs();
            let minx = a[0].min(b[0]).min(cc[0]).floor().max(0.0) as usize; let maxx = (a[0].max(b[0]).max(cc[0]).ceil() as usize).min(w - 1);
            let miny = a[1].min(b[1]).min(cc[1]).floor().max(0.0) as usize; let maxy = (a[1].max(b[1]).max(cc[1]).ceil() as usize).min(h - 1);
            if minx > maxx || miny > maxy { continue; }
            for y in miny..=maxy { for x in minx..=maxx {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((b[0]-px)*(cc[1]-py) - (b[1]-py)*(cc[0]-px)) / area;
                let w1 = ((cc[0]-px)*(a[1]-py) - (cc[1]-py)*(a[0]-px)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 { continue; }
                let z = w0*a[2] + w1*b[2] + w2*cc[2];
                let idx = y*w + x;
                if z >= depth[idx] { continue; }
                depth[idx] = z;
                let mut base = [200.0f32, 200.0, 200.0];
                if let (Some(t), true) = (tex, p.uvs.len() == p.positions.len()) {
                    let (ua, ub, uc) = (p.uvs[i0], p.uvs[i1], p.uvs[i2]);
                    let uu = w0*ua[0]+w1*ub[0]+w2*uc[0]; let vv = w0*ua[1]+w1*ub[1]+w2*uc[1];
                    let tx = ((uu.rem_euclid(1.0)) * t.width() as f32) as u32 % t.width();
                    let ty = (((1.0 - vv).rem_euclid(1.0)) * t.height() as f32) as u32 % t.height();
                    let px = t.get_pixel(tx, ty).0; base = [px[0] as f32, px[1] as f32, px[2] as f32];
                }
                color[idx] = [(base[0]*shade).min(255.0) as u8, (base[1]*shade).min(255.0) as u8, (base[2]*shade).min(255.0) as u8];
            }}
        }
    }
    let mut img = image::RgbImage::new(w as u32, h as u32);
    for (i, c) in color.iter().enumerate() { img.put_pixel((i % w) as u32, (i / w) as u32, image::Rgb(*c)); }
    img.save(&a[2]).unwrap();
}
