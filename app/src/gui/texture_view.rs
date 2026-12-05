//! Texture viewer/editor with zoom and pan, mip levels and imageset region overlays.

use std::borrow::Cow;
use std::cell::Cell as StdCell;
use std::path::Path;

use image::RgbaImage;
use rune::{Color, Cx, El, FileDialogOptions, ImageFilter, Pixels, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, Canvas, Cell, Checkbox, Kit, Select, SplitPane, Table, TableColumn, TableState, ZoomPan,
};
use smbedit_core::Result;
use smbedit_core::assets::imageset::{self, Region};
use smbedit_core::assets::texture::{Texture, TextureInfo};
use smbedit_core::phyre::Cluster;

use super::modal::{ImportOptions, Modal};
use super::{State, actions};

pub const IMAGE_EXTS: &[&str] = &["png", "tga", "jpg", "jpeg", "bmp", "webp", "dds"];

pub struct TextureView {
    pub tex: Texture,
    pub info: TextureInfo,
    pub regions: Vec<Region>,
    pub level: usize,
    pub mip_open: bool,
    pub show_regions: bool,
    pub selected: Option<usize>,
    /// Level 0, upright (kept for region export/replace).
    pub full: RgbaImage,
    /// The level being shown.
    pub pixels: Pixels,
    pub checker: Pixels,
    pub zoom: ZoomPan,
    pub dirty: bool,
    pub region_table: TableState,
    pub split: f32,
    /// Size of the canvas pane at the last layout (for fitting a region).
    pub pane: StdCell<[f32; 2]>,
}

fn checker() -> Pixels {
    const N: u32 = 16;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let light = ((x / 8) + (y / 8)) % 2 == 0;
            let v = if light { 0x66 } else { 0x4a };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    Pixels::from_rgba(N, N, rgba)
}

fn to_pixels(img: &RgbaImage) -> Pixels {
    Pixels::from_rgba(img.width(), img.height(), img.as_raw().clone())
}

impl TextureView {
    pub fn new(c: &Cluster, tex: Texture, imageset_xml: Option<&str>) -> TextureView {
        let info = tex.info(c);
        let full = tex.to_image(c, 0);
        let regions = imageset_xml.map(|x| imageset::sorted(&imageset::parse_regions(x))).unwrap_or_default();
        TextureView {
            pixels: to_pixels(&full),
            tex,
            info,
            regions,
            level: 0,
            mip_open: false,
            show_regions: true,
            selected: None,
            full,
            checker: checker(),
            zoom: ZoomPan::new(),
            dirty: false,
            region_table: TableState::new().key("regions"),
            split: 0.78,
            pane: StdCell::new([800.0, 600.0]),
        }
    }

    /// Re-read everything from the cluster (after a replace).
    pub fn reload(&mut self, c: &Cluster) {
        self.info = self.tex.info(c);
        self.full = self.tex.to_image(c, 0);
        self.level = self.level.min(self.info.levels.saturating_sub(1));
        self.show_level(c, self.level);
    }

    pub fn show_level(&mut self, c: &Cluster, level: usize) {
        self.level = level;
        self.pixels = if level == 0 { to_pixels(&self.full) } else { to_pixels(&self.tex.to_image(c, level)) };
    }

    fn level_label(&self, i: usize) -> String {
        let (w, h) = self.info.level_size(i);
        format!("{i}  ({w}×{h})")
    }
}

fn tv(s: &State) -> &TextureView {
    s.editor.as_ref().and_then(|e| e.texture.as_ref()).expect("texture view")
}

fn tv_mut(s: &mut State) -> &mut TextureView {
    s.ed().texture.as_mut().expect("texture view")
}

/// Run `f` with the texture view and its cluster.
fn with_cluster<R>(s: &mut State, f: impl FnOnce(&mut TextureView, &mut Cluster) -> R) -> R {
    let ed = s.ed();
    let (Some(v), Some(pkg)) = (ed.texture.as_mut(), ed.package.as_mut()) else { panic!("texture without a package") };
    f(v, &mut pkg.cluster)
}

fn after_replace(s: &mut State, tx: &mut Tx) {
    with_cluster(s, |v, c| {
        v.reload(c);
        v.dirty = true;
        v.zoom.fit(tx);
    });
    s.ed().rebuild_structure();
    actions::sync_title(s, tx);
}

fn focus_region(s: &mut State, tx: &mut Tx, i: usize) {
    let v = tv_mut(s);
    v.selected = Some(i);
    let r = &v.regions[i];
    let [pw, ph] = v.pane.get();
    let (rw, rh) = (r.w.max(1) as f32 * 1.5, r.h.max(1) as f32 * 1.5);
    let scale = (pw / rw).min(ph / rh).clamp(0.05, 32.0);
    v.zoom.zoom_at(scale, [pw / 2.0, ph / 2.0], tx);
    let centre = [r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0];
    let at = v.zoom.to_viewport(centre);
    v.zoom.pan_by([pw / 2.0 - at[0], ph / 2.0 - at[1]], tx);
}

// ------------------------------------------------------------------ actions

fn save_image(img: &RgbaImage, path: &Path) -> Result<()> {
    let mut path = path.to_path_buf();
    if path.extension().is_none() {
        path.set_extension("png");
    }
    img.save(&path)?;
    Ok(())
}

fn export_image(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions { title: "Export image".into(), file_name: Some("texture.png".into()), ..Default::default() }
        .filter("PNG", &["png"])
        .filter("TGA", &["tga"]);
    tx.save_file(opts, |s: &mut State, res, _tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let result = with_cluster(s, |v, c| {
            if v.level == 0 { save_image(&v.full, &path) } else { save_image(&v.tex.to_image(c, v.level), &path) }
        });
        match result {
            Ok(()) => s.status = format!("Exported {}", path.display()),
            Err(e) => s.modal = Some(Modal::error("Export failed", e)),
        }
    });
}

fn export_dds(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions { title: "Export DDS".into(), file_name: Some("texture.dds".into()), ..Default::default() }.filter("DDS", &["dds"]);
    tx.save_file(opts, |s: &mut State, res, _tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let blob = with_cluster(s, |v, c| v.tex.to_dds(c));
        match std::fs::write(&path, blob) {
            Ok(()) => s.status = format!("Exported {}", path.display()),
            Err(e) => s.modal = Some(Modal::error("Export failed", e)),
        }
    });
}

fn image_dialog(title: &str) -> FileDialogOptions {
    FileDialogOptions { title: title.into(), ..Default::default() }.filter("Images", IMAGE_EXTS).filter("All files", &["*"])
}

fn import_texture(_s: &mut State, tx: &mut Tx) {
    tx.open_file(image_dialog("Replace texture"), |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let is_dds = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds"));
        if is_dds {
            let result = std::fs::read(&path).map_err(smbedit_core::Error::from).and_then(|blob| with_cluster(s, |v, c| v.tex.replace_from_dds(c, &blob)));
            match result {
                Ok(()) => after_replace(s, tx),
                Err(e) => s.modal = Some(Modal::error("Import failed", e)),
            }
            return;
        }
        match image::open(&path) {
            Ok(img) => {
                let image = img.to_rgba8();
                let v = tv(s);
                let size_differs = image.dimensions() != (v.info.width as u32, v.info.height as u32);
                s.modal = Some(Modal::Import(Box::new(ImportOptions {
                    image,
                    current: v.info.fmt,
                    fmt: v.info.fmt,
                    fmt_open: false,
                    mips: v.info.has_mips(),
                    keep: size_differs,
                    size_differs,
                    is_imageset: !v.regions.is_empty(),
                })));
            }
            Err(e) => s.modal = Some(Modal::error("Import failed", e)),
        }
    });
}

/// Finish a "Replace texture" after the import options dialog.
pub fn apply_import(s: &mut State, tx: &mut Tx, o: ImportOptions) {
    let result = with_cluster(s, |v, c| v.tex.replace_from_image(c, &o.image, Some(o.fmt), Some(o.mips), o.keep && o.size_differs));
    match result {
        Ok(()) => after_replace(s, tx),
        Err(e) => s.modal = Some(Modal::error("Import failed", e)),
    }
}

fn selected_region(s: &mut State) -> Option<Region> {
    let v = tv(s);
    match v.selected.and_then(|i| v.regions.get(i)) {
        Some(r) => Some(r.clone()),
        None => {
            s.modal = Some(Modal::info("Select a region", "Select a region in the list first."));
            None
        }
    }
}

fn export_region(s: &mut State, tx: &mut Tx) {
    let Some(r) = selected_region(s) else { return };
    let opts = FileDialogOptions { title: "Export region".into(), file_name: Some(format!("{}.png", r.name)), ..Default::default() }
        .filter("PNG", &["png"]);
    tx.save_file(opts, move |s: &mut State, res, _tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        match imageset::crop(&tv(s).full, &r).and_then(|img| save_image(&img, &path)) {
            Ok(()) => s.status = format!("Exported {}", path.display()),
            Err(e) => s.modal = Some(Modal::error("Export failed", e)),
        }
    });
}

fn replace_region(s: &mut State, tx: &mut Tx) {
    let Some(r) = selected_region(s) else { return };
    let title = format!("Replace region '{}'", r.name);
    tx.open_file(image_dialog(&title), move |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let result = image::open(&path).map_err(smbedit_core::Error::from).and_then(|patch| {
            with_cluster(s, |v, c| {
                let full = imageset::paste_into_region(&v.full, &r, &patch.to_rgba8())?;
                v.tex.replace_from_image(c, &full, Some(v.info.fmt), Some(v.info.has_mips()), false)
            })
        });
        match result {
            Ok(()) => after_replace(s, tx),
            Err(e) => s.modal = Some(Modal::error("Replace failed", e)),
        }
    });
}

// ------------------------------------------------------------------ view

/// `#rrggbb` (sRGB) to Rune's linear colour.
fn rgb(hex: &str) -> Color {
    let ch = |i: usize| {
        let v = u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0) as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    Color { r: ch(1), g: ch(3), b: ch(5), a: 1.0 }
}

fn regions_panel(s: &State, v: &TextureView, k: &Kit) -> El {
    let table = Table::new(
        |s: &State| &tv(s).region_table,
        |s: &mut State| &mut tv_mut(s).region_table,
        |s: &State| tv(s).regions.len(),
        |_s: &State, i| Cow::Owned(i.to_string()),
    )
    .column(TableColumn::new("name", "Region").flex(1.0).min(100.0))
    .column(TableColumn::new("size", "Size @ position").width(150.0))
    .cell(|s: &State, i, col| {
        let r = &tv(s).regions[i];
        if col == "name" { Cell::text(r.name.clone()) } else { Cell::text(format!("{}×{} @ {},{}", r.w, r.h, r.x, r.y)).muted() }
    })
    .on_select(|s: &mut State, id: &str, tx: &mut Tx| {
        if let Ok(i) = id.parse() {
            focus_region(s, tx, i);
        }
    })
    .scroll_bar(true)
    .name("Imageset regions")
    .build(s, k)
    .key("region-table")
    .grow(1.0)
    .min_h(0.0);
    col()
        .key("regions-panel")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(6.0)
        .child(text(format!("{} imageset regions", v.regions.len())).font(k.ty.ui_medium).color(k.c.text_base))
        .child(table)
        .child(Button::new("Export region…").variant(ButtonVariant::Outline).on_press_tx(export_region).build(k).key("btn-export-region").w_full())
        .child(
            Button::new("Replace region…")
                .variant(ButtonVariant::Outline)
                .help("Paste an image into the selected region (scaled to fit) and re-encode the texture")
                .on_press_tx(replace_region)
                .build(k)
                .key("btn-replace-region")
                .w_full(),
        )
}

pub fn view(s: &State, k: &Kit, cx: &mut Cx<State>, layer: &mut Vec<El>) -> El {
    let v = tv(s);
    let info = &v.info;
    let mips: Vec<String> = (0..info.levels).map(|i| v.level_label(i)).collect();
    let mip_current = v.level_label(v.level);
    let mip = Select::new("mip-level", &mips)
        .current(Some(mip_current.as_str()))
        .open(v.mip_open)
        .label("Mip level")
        .width(150.0)
        .on_toggle(|s: &mut State| {
            let v = tv_mut(s);
            v.mip_open = !v.mip_open;
        })
        .on_close(|s: &mut State| tv_mut(s).mip_open = false)
        .on_choose(|s: &mut State, choice: &str, _tx: &mut Tx| {
            let level = choice.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
            with_cluster(s, |v, c| {
                v.mip_open = false;
                v.show_level(c, level);
            });
        })
        .build(k, layer);

    let mut top = row()
        .key("texture-head")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(format!("{}×{}   {}   {} mip level(s)", info.width, info.height, info.fmt.description(), info.levels))
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .truncate()
                .shrink(),
        )
        .child(el().grow(1.0))
        .child(text("Mip:").font(k.ty.ui).color(k.c.text_muted))
        .child(mip);
    if !v.regions.is_empty() {
        top = top.child(
            Checkbox::new(v.show_regions)
                .label("Show regions")
                .on_toggle(|s: &mut State| {
                    let v = tv_mut(s);
                    v.show_regions = !v.show_regions;
                })
                .build(k)
                .key("show-regions"),
        );
    }
    let ghost = |label: &str| Button::new(label).variant(ButtonVariant::Outline);
    top = top
        .child(ghost("Fit").on_press_tx(|s: &mut State, tx: &mut Tx| tv_mut(s).zoom.fit(tx)).build(k).key("btn-fit"))
        .child(
            ghost("1:1")
                .on_press_tx(|s: &mut State, tx: &mut Tx| {
                    let v = tv_mut(s);
                    let [w, h] = v.pane.get();
                    v.zoom.zoom_at(1.0, [w / 2.0, h / 2.0], tx);
                })
                .build(k)
                .key("btn-100"),
        )
        .child(ghost("Export image…").on_press_tx(export_image).build(k).key("btn-export-image"))
        .child(ghost("Export DDS…").on_press_tx(export_dds).build(k).key("btn-export-dds"))
        .child(
            ghost("Replace texture…")
                .help("Replace the whole texture from a PNG/TGA/… or a DDS file")
                .on_press_tx(import_texture)
                .build(k)
                .key("btn-replace-texture"),
        );

    let pane = cx.layout_size("texture-pane").unwrap_or([800.0, 600.0]);
    v.pane.set(pane);
    let content = {
        let (checker, pixels, regions, show, selected, info) =
            (v.checker.clone(), v.pixels.clone(), v.regions.clone(), v.show_regions, v.selected, v.info.clone());
        let label = k.ty.text_xsmall.clone();
        move |scale: f32| {
            let proxy = Proxy { checker, pixels, regions, show, selected, info, label: label.clone() };
            proxy.content(scale)
        }
    };
    let canvas = Canvas::scaled(|s: &mut State| &mut tv_mut(s).zoom, [info.width as f32, info.height as f32], content)
        .key("texture-canvas")
        .label("Texture")
        .min_scale(0.02)
        .max_scale(64.0)
        .build(&v.zoom, pane);
    let canvas_pane = el().key("texture-pane").w_full().h_full().min_h(0.0).fill(rgb("#282828")).radius(4.0).child(canvas);

    let body = if v.regions.is_empty() {
        canvas_pane
    } else {
        SplitPane::horizontal(v.split, canvas_pane, regions_panel(s, v, k))
            .key("texture-split")
            .min_sizes(300.0, 220.0)
            .label("Resize the region list")
            .on_change(|s: &mut State, r| tv_mut(s).split = r)
            .build(k)
    };
    col().key("texture-view").w_full().h_full().min_h(0.0).gap(8.0).child(top).child(body.grow(1.0).min_h(0.0).w_full())
}

/// The owned bits of a [`TextureView`] the canvas needs to draw at any scale.
struct Proxy {
    checker: Pixels,
    pixels: Pixels,
    regions: Vec<Region>,
    show: bool,
    selected: Option<usize>,
    info: TextureInfo,
    label: rune::TextStyle,
}

impl Proxy {
    fn content(&self, scale: f32) -> El {
        let (w, h) = (self.info.width as f32, self.info.height as f32);
        let inv = 1.0 / scale.max(0.01);
        let mut layers = el()
            .size(w, h)
            .pixels_tile(&self.checker, [16.0 * inv, 16.0 * inv])
            .child(el().absolute(0.0, 0.0).size(w, h).pixels(&self.pixels).image_filter(ImageFilter::Nearest));
        if self.show {
            for (i, r) in self.regions.iter().enumerate() {
                let sel = self.selected == Some(i);
                let mut b = el()
                    .absolute(r.x as f32, r.y as f32)
                    .size(r.w as f32, r.h as f32)
                    .border(if sel { 2.0 * inv } else { inv }, rgb(if sel { "#00ffff" } else { "#ffc800" }));
                if r.w as f32 * scale > 48.0 && r.h as f32 * scale > 14.0 {
                    b = b.child(text(r.name.clone()).font(rune::TextStyle { size: self.label.size * inv, ..self.label.clone() }).color(rgb("#ffdc50")).absolute(2.0 * inv, inv).truncate());
                }
                layers = layers.child(b);
            }
        }
        layers
    }
}
