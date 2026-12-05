//! 3D model viewer: an orbit camera over the decoded meshes, drawn by [`super::viewport`] into
//! an effect slot.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Cx, Drag, El, Phase, PointerButton, Tx, WheelEvent, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Kit};
use smbedit_core::assets::model::Model;
use smbedit_core::assets::texture::Texture;
use smbedit_core::phyre::Cluster;

use super::State;
use super::viewport::MODEL_SLOT;

/// Floats per vertex: position 3, normal 3, uv 2, uv2 2, colour 3.
pub const VERTEX_FLOATS: usize = 13;
/// Largest texture edge uploaded to the GPU (higher mips are skipped).
const MAX_TEXTURE: usize = 1024;

pub struct Draw {
    pub first_index: u32,
    pub index_count: u32,
    pub base_vertex: i32,
    pub material: usize,
    pub sky: bool,
}

pub struct MaterialData {
    pub diffuse: Option<usize>,
    pub lightmap: Option<usize>,
    pub colour: [f32; 4],
}

/// Everything the GPU needs, flattened once when the file opens.
pub struct SceneData {
    /// Unique per scene so the compositor knows when to upload again.
    pub id: u64,
    pub vertices: Vec<f32>,
    pub indices: Vec<u32>,
    pub draws: Vec<Draw>,
    pub materials: Vec<MaterialData>,
    /// RGBA8, top-down.
    pub textures: Vec<(u32, u32, Vec<u8>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub target: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub textures: bool,
    pub lightmaps: bool,
    pub sky: bool,
}

/// What the view asks the compositor to draw this frame.
pub struct Request {
    pub scene: Arc<SceneData>,
    pub camera: Camera,
    pub options: Options,
}

/// Written by the view each time it builds, read by the compositor when it draws the slot.
pub static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

pub struct ModelView {
    pub scene: Arc<SceneData>,
    pub camera: Camera,
    pub home: Camera,
    pub options: Options,
    pub summary: String,
    pub has_sky: bool,
    pub has_lightmaps: bool,
    /// Camera at the start of a drag.
    grab: Camera,
}

fn media_root(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("D3D11"))).map(Path::to_path_buf)
}

fn load_texture(root: &Path, rel: &str) -> Option<(u32, u32, Vec<u8>)> {
    let c = Cluster::load(root.join(format!("{rel}.mt"))).ok()?;
    let t = Texture::new(&c).ok()?;
    let info = t.info(&c);
    let level = (0..info.levels).find(|&l| {
        let (w, h) = info.level_size(l);
        w.max(h) <= MAX_TEXTURE
    })?;
    let img = t.to_image(&c, level);
    Some((img.width(), img.height(), img.into_raw()))
}

impl ModelView {
    pub fn new(path: &Path, cluster: &Cluster) -> smbedit_core::Result<ModelView> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let model = Model::parse(cluster)?;
        let root = media_root(path);

        let mut textures = Vec::new();
        let mut by_path: std::collections::HashMap<String, Option<usize>> = Default::default();
        let mut texture = |rel: Option<&str>| -> Option<usize> {
            let rel = rel?;
            *by_path.entry(rel.to_string()).or_insert_with(|| {
                let t = load_texture(root.as_deref()?, rel)?;
                textures.push(t);
                Some(textures.len() - 1)
            })
        };
        let materials: Vec<MaterialData> = model
            .materials
            .iter()
            .map(|m| {
                let lm = m.textures.iter().find(|(k, _)| k == "LightMapSampler").map(|(_, v)| v.as_str());
                MaterialData { diffuse: texture(m.diffuse()), lightmap: texture(lm), colour: m.colour.unwrap_or([1.0; 4]) }
            })
            .collect();
        let is_sky: Vec<bool> = model.materials.iter().map(|m| m.name.to_ascii_lowercase().contains("sky")).collect();

        let (mut vertices, mut indices, mut draws) = (Vec::new(), Vec::new(), Vec::new());
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &model.parts {
            if p.indices.is_empty() {
                continue;
            }
            let sky = p.material.is_some_and(|m| is_sky[m]);
            let base = vertices.len() / VERTEX_FLOATS;
            for i in 0..p.positions.len() {
                let pos = p.positions[i];
                if !sky {
                    for k in 0..3 {
                        lo[k] = lo[k].min(pos[k]);
                        hi[k] = hi[k].max(pos[k]);
                    }
                }
                let n = p.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                let uv = p.uvs.get(i).copied().unwrap_or([0.0; 2]);
                let uv2 = p.uvs2.get(i).copied().unwrap_or(uv);
                let c = p.colors.get(i).copied().unwrap_or([1.0; 3]);
                vertices.extend_from_slice(&[pos[0], pos[1], pos[2], n[0], n[1], n[2], uv[0], uv[1], uv2[0], uv2[1], c[0], c[1], c[2]]);
            }
            draws.push(Draw {
                first_index: indices.len() as u32,
                index_count: p.indices.len() as u32,
                base_vertex: base as i32,
                material: p.material.unwrap_or(usize::MAX),
                sky,
            });
            indices.extend_from_slice(&p.indices);
        }
        if lo[0] > hi[0] {
            (lo, hi) = ([-1.0; 3], [1.0; 3]);
        }
        // Frame the bulk of the geometry: a few huge pieces (ground planes) would otherwise push
        // the camera far out.
        let (flo, fhi) = framing_bounds(&vertices, &draws, (lo, hi));
        let center = [(flo[0] + fhi[0]) / 2.0, (flo[1] + fhi[1]) / 2.0, (flo[2] + fhi[2]) / 2.0];
        let radius = (((fhi[0] - flo[0]).powi(2) + (fhi[1] - flo[1]).powi(2) + (fhi[2] - flo[2]).powi(2)).sqrt() / 2.0).max(0.01);
        let home = Camera { target: center, yaw: (-60f32).to_radians(), pitch: 20f32.to_radians(), distance: radius * 2.4 };

        let textured = materials.iter().filter(|m| m.diffuse.is_some()).count();
        let summary = format!(
            "{} parts   {} vertices   {} triangles   {} materials ({} textured)   {:.1} × {:.1} × {:.1} units",
            model.parts.len(),
            thousands(model.vertex_count()),
            thousands(model.triangle_count()),
            model.materials.len(),
            textured,
            hi[0] - lo[0],
            hi[1] - lo[1],
            hi[2] - lo[2],
        );
        let has_lightmaps = materials.iter().any(|m| m.lightmap.is_some());
        let scene = SceneData { id: NEXT.fetch_add(1, Ordering::Relaxed), vertices, indices, draws, materials, textures };
        Ok(ModelView {
            has_sky: scene.draws.iter().any(|d| d.sky),
            has_lightmaps,
            scene: Arc::new(scene),
            camera: home,
            home,
            grab: home,
            options: Options { textures: true, lightmaps: true, sky: false },
            summary,
        })
    }

    fn orbit(&mut self, d: &Drag, tx: &Tx) {
        if d.phase == Phase::Down {
            self.grab = self.camera;
            return;
        }
        let g = self.grab;
        if matches!(tx.button(), PointerButton::Secondary | PointerButton::Middle) {
            // Pan in the view plane, scaled so the model follows the pointer.
            let scale = g.distance * 2.0 * (FOV_Y / 2.0).tan() / d.h.max(1.0);
            let (sy, cy) = g.yaw.sin_cos();
            let (sp, cp) = g.pitch.sin_cos();
            let right = [-sy, cy, 0.0];
            let up = [-sp * cy, -sp * sy, cp];
            let mut t = g.target;
            for k in 0..3 {
                t[k] += (-d.dx * right[k] + d.dy * up[k]) * scale;
            }
            self.camera.target = t;
        } else {
            self.camera.yaw = g.yaw - d.dx * 0.01;
            self.camera.pitch = (g.pitch + d.dy * 0.01).clamp(-1.55, 1.55);
        }
    }

    fn zoom(&mut self, e: &WheelEvent) {
        let f = (1.0015f32).powf(e.dy.clamp(-400.0, 400.0));
        self.camera.distance = (self.camera.distance * f).clamp(self.home.distance * 0.002, self.home.distance * 20.0);
    }
}

/// 2nd..98th percentile of the non-sky vertex positions per axis (full bounds for small meshes).
fn framing_bounds(vertices: &[f32], draws: &[Draw], full: ([f32; 3], [f32; 3])) -> ([f32; 3], [f32; 3]) {
    let mut axes: [Vec<f32>; 3] = Default::default();
    let mut seen = std::collections::HashSet::new();
    for d in draws.iter().filter(|d| !d.sky) {
        if !seen.insert(d.base_vertex) {
            continue;
        }
        let end = draws.iter().map(|o| o.base_vertex).filter(|&b| b > d.base_vertex).min().map(|b| b as usize).unwrap_or(vertices.len() / VERTEX_FLOATS);
        for v in d.base_vertex as usize..end {
            for k in 0..3 {
                axes[k].push(vertices[v * VERTEX_FLOATS + k]);
            }
        }
    }
    if axes[0].len() < 1000 {
        return full;
    }
    let (mut lo, mut hi) = ([0.0; 3], [0.0; 3]);
    for k in 0..3 {
        let a = &mut axes[k];
        a.sort_by(f32::total_cmp);
        lo[k] = a[a.len() * 2 / 100];
        hi[k] = a[a.len() * 98 / 100];
    }
    (lo, hi)
}

/// Vertical field of view of the viewport camera.
pub const FOV_Y: f32 = 0.8;

fn thousands(n: usize) -> String {
    smbedit_core::util::thousands(n as u64)
}

fn mv(s: &mut State) -> &mut ModelView {
    s.ed().model.as_mut().expect("model view")
}

pub fn view(s: &State, k: &Kit, _cx: &mut Cx<State>) -> El {
    let v = s.editor.as_ref().and_then(|e| e.model.as_ref()).expect("model view");
    *REQUEST.lock().unwrap() = Some(Request { scene: Arc::clone(&v.scene), camera: v.camera, options: v.options });

    let mut top = row()
        .key("model-head")
        .w_full()
        .gap(10.0)
        .center_y()
        .child(text(v.summary.clone()).font(k.ty.ui_medium).color(k.c.text_base).truncate().shrink())
        .child(el().grow(1.0))
        .child(
            Checkbox::new(v.options.textures)
                .label("Textures")
                .on_toggle(|s: &mut State| mv(s).options.textures ^= true)
                .build(k)
                .key("model-textures"),
        );
    if v.has_lightmaps {
        top = top.child(
            Checkbox::new(v.options.lightmaps)
                .label("Lightmaps")
                .on_toggle(|s: &mut State| mv(s).options.lightmaps ^= true)
                .build(k)
                .key("model-lightmaps"),
        );
    }
    if v.has_sky {
        top = top.child(Checkbox::new(v.options.sky).label("Sky").on_toggle(|s: &mut State| mv(s).options.sky ^= true).build(k).key("model-sky"));
    }
    top = top.child(
        Button::new("Reset view")
            .variant(ButtonVariant::Outline)
            .on_press(|s: &mut State| {
                let v = mv(s);
                v.camera = v.home;
            })
            .build(k)
            .key("model-reset"),
    );

    let c = v.camera;
    // The camera rides in the slot's payload so a change repaints it.
    let data = [c.yaw, c.pitch, c.distance, c.target[0] + c.target[1] * 1.3 + c.target[2] * 1.7 + v.options_bits()];
    let viewport = rune::effect(MODEL_SLOT)
        .key("model-viewport")
        .w_full()
        .h_full()
        .effect_data(data)
        .pointer_buttons([PointerButton::Primary, PointerButton::Secondary, PointerButton::Middle])
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| mv(s).orbit(d, tx))
        .on_wheel(|s: &mut State, e: WheelEvent, _tx: &mut Tx| {
            mv(s).zoom(&e);
            true
        })
        .on_double_press(|s: &mut State| {
            let v = mv(s);
            v.camera = v.home;
        });
    let pane = el().key("model-pane").w_full().h_full().min_h(0.0).radius(4.0).child(viewport).grow(1.0);
    let hint = text("Drag to orbit · right-drag to pan · wheel to zoom · double-click to reset")
        .font(k.ty.text_small)
        .color(k.c.text_muted);
    col().key("model-view").w_full().h_full().min_h(0.0).gap(8.0).child(top).child(pane).child(hint)
}

impl ModelView {
    fn options_bits(&self) -> f32 {
        (self.options.textures as u8 + 2 * self.options.lightmaps as u8 + 4 * self.options.sky as u8) as f32 * 1000.0
    }
}
