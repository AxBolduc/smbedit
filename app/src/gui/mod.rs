//! The Rune desktop GUI: asset browser on the left, the open file's editors on the right.

mod actions;
mod audio_view;
mod browser;
mod db_view;
mod editor;
mod modal;
mod model_view;
mod settings;
mod structure_view;
mod text_view;
mod texture_view;
mod viewport;

use std::path::PathBuf;

use rune::{App, AppSpec, CloseResponse, Cx, El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Callout, Kit, SegmentedControl, SplitPane, root};
use smbedit_core::game::{AssetEntry, GameInstall};

pub use editor::AssetEditor;
pub use modal::Modal;

#[cfg(test)]
mod tests;

pub(crate) const APP_NAME: &str = "SMB Asset Editor";

pub struct State {
    pub game: Option<GameInstall>,
    pub entries: Vec<AssetEntry>,
    /// Game-relative paths of files that have a backup (i.e. were changed by the editor).
    pub modified: std::collections::HashSet<String>,
    pub browser: browser::Browser,
    pub editor: Option<AssetEditor>,
    pub status: String,
    pub modal: Option<Modal>,
    /// Width share of the asset browser.
    pub split: f32,
    /// Do not persist settings (headless runs and tests).
    pub ephemeral: bool,
}

impl State {
    fn blank() -> State {
        State {
            game: None,
            entries: Vec::new(),
            modified: Default::default(),
            browser: browser::Browser::default(),
            editor: None,
            status: "Ready".into(),
            modal: None,
            split: 0.26,
            ephemeral: false,
        }
    }

    /// Startup: find the game (hint, saved setting, then auto-detection) and index it.
    pub fn start(hint: Option<PathBuf>, ephemeral: bool) -> State {
        let mut s = State::blank();
        s.ephemeral = ephemeral;
        let saved = if ephemeral { None } else { settings::load_game_root() };
        let hint = hint.or(saved);
        match smbedit_core::game::find_game_root(hint.as_deref()) {
            Some(root) => actions::open_game(&mut s, root),
            None => s.status = "Game folder not found — use File → Open game folder…".into(),
        }
        s
    }

    pub fn ed(&mut self) -> &mut AssetEditor {
        self.editor.as_mut().expect("an open file")
    }
}

pub(crate) fn kit(cx: &Cx<State>) -> Kit {
    Kit::neutral(cx.system_dark())
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = kit(cx);
    let mut layer: Vec<El> = Vec::new();

    let left = browser::view(s, &k, &mut layer);
    let right = match &s.editor {
        Some(ed) => editor_area(s, ed, &k, cx, &mut layer),
        None => welcome(&k),
    };
    let split = SplitPane::horizontal(s.split, left, right)
        .key("main-split")
        .min_sizes(220.0, 420.0)
        .label("Resize the asset browser")
        .on_change(|s: &mut State, r| s.split = r)
        .build(&k)
        .grow(1.0)
        .min_h(0.0);

    let body = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(toolbar(s, &k))
        .child(split)
        .child(status_bar(s, &k));
    modal::view(s, &k, &mut layer);
    root(body, layer)
}

fn toolbar(s: &State, k: &Kit) -> El {
    let ed = s.editor.as_ref();
    let can_save = ed.is_some_and(|e| e.can_save() && e.dirty());
    let can_restore = ed.is_some_and(|e| actions::has_backup(s, &e.path));
    let button = |label: &str, _key: &str| Button::new(label).variant(ButtonVariant::Ghost);
    let mut bar = row()
        .key("toolbar")
        .w_full()
        .padding(6.0)
        .gap(4.0)
        .center_y()
        .fill(k.c.bg_base)
        .child(button("Open game folder…", "tb-game").on_press_tx(actions::choose_game).build(k).key("tb-game"))
        .child(button("Open file…", "tb-open").shortcut("Ctrl+O").on_press_tx(actions::choose_file).build(k).key("tb-open"));
    let mut save = Button::new("Save").shortcut("Ctrl+S");
    save = if can_save { save.variant(ButtonVariant::Submit).on_press_tx(|s: &mut State, tx: &mut Tx| { actions::save(s, tx); }) } else { save.variant(ButtonVariant::Ghost) };
    bar = bar.child(save.build(k).key("tb-save").opacity(if can_save { 1.0 } else { 0.5 }));
    let mut restore = button("Restore original…", "tb-restore");
    if can_restore {
        restore = restore.on_press_tx(actions::restore_current);
    }
    bar = bar
        .child(restore.build(k).key("tb-restore").opacity(if can_restore { 1.0 } else { 0.5 }))
        .child(button("Show in folder", "tb-reveal").on_press_tx(actions::reveal_current).build(k).key("tb-reveal"))
        .child(rune::el().grow(1.0))
        .child(button("Modified files", "tb-mod").on_press(actions::show_modified).build(k).key("tb-modified"))
        .child(button("About", "tb-about").on_press(actions::about).build(k).key("tb-about"));
    bar
}

fn status_bar(s: &State, k: &Kit) -> El {
    row()
        .key("statusbar")
        .w_full()
        .padding(6.0)
        .fill(k.c.bg_base)
        .child(text(s.status.clone()).key("status-text").font(k.ty.text_small).color(k.c.text_muted).truncate())
}

const WELCOME: &[(&str, &str)] = &[
    ("Database", "teams, players, appearance and more (bigfly.sqlite)."),
    ("GUI / Imagesets", "team logos and UI art, with per-region replacement."),
    ("Textures", "export to PNG/DDS, replace from PNG/TGA/DDS (DXT1/3/5, RGBA8)."),
    ("GUI / Layouts, Fonts, Schemes", "CEGUI XML, edited as text."),
    ("Models", "3D viewer with textures and lightmaps (orbit, pan, zoom)."),
    ("Audio", "play sounds in the FSB banks, export them to WAV and replace them from WAV/Ogg/FLAC/MP3."),
    ("Levels, Shaders", "inspect structure (editing not supported yet)."),
];

fn welcome(k: &Kit) -> El {
    let mut c = col()
        .key("welcome")
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(10.0)
        .fill(k.c.bg_base)
        .child(text(APP_NAME).font(k.ty.body_medium).color(k.c.text_base))
        .child(text("Pick a file on the left to view or edit it. Highlights:").font(k.ty.ui).color(k.c.text_base));
    for (title, what) in WELCOME {
        c = c.child(
            row()
                .gap(6.0)
                .child(text(format!("• {title}")).font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(format!("— {what}")).font(k.ty.ui).color(k.c.text_muted).wrap().shrink()),
        );
    }
    c.child(
        text("The first time a file is saved, the original is copied to <game>/.smbedit/backups. Use Restore original to undo, or Steam's Verify integrity of game files.")
            .font(k.ty.ui)
            .color(k.c.text_muted)
            .wrap(),
    )
    .child(text("Close the game before saving.").font(k.ty.ui_medium).color(k.c.warning.fg))
}

fn editor_area(s: &State, ed: &AssetEditor, k: &Kit, cx: &mut Cx<State>, layer: &mut Vec<El>) -> El {
    let mut area = col().key("editor").w_full().h_full().min_h(0.0).fill(k.c.bg_base).padding(8.0).gap(8.0);
    if !ed.notes.is_empty() {
        let notes = ed.notes.join("  ");
        area = area.child(Callout::info().description(notes).build(k).key("editor-notes"));
    }
    let labels: Vec<String> = ed.tabs.iter().map(|t| ed.tab_title(*t)).collect();
    if labels.len() > 1 {
        area = area.child(
            SegmentedControl::new(&labels, Some(ed.current_tab))
                .label("Editors")
                .as_tabs()
                .fit()
                .on_pick(|s: &mut State, i, _tx: &mut Tx| s.ed().current_tab = i)
                .build(k)
                .key("editor-tabs"),
        );
    }
    let content = match ed.tabs.get(ed.current_tab) {
        Some(tab) => editor::tab_view(s, ed, *tab, k, cx, layer),
        None => col(),
    };
    area.child(content.grow(1.0).min_h(0.0).w_full())
}

fn close_request(s: &mut State, _tx: &mut Tx) -> CloseResponse {
    if s.editor.as_ref().is_some_and(|e| e.dirty()) {
        s.modal = Some(Modal::unsaved(s, modal::Then::Quit));
        CloseResponse::Defer
    } else {
        CloseResponse::Close
    }
}

fn scene_open(s: &mut State, rel: &str) {
    if let Some(g) = &s.game {
        let path = g.root.join(rel);
        actions::open_path_now(s, path);
        s.browser.reveal(&s.entries, rel);
    }
}

const SCENES: &[(&str, fn(&mut State))] = &[
    ("logos", |s| scene_open(s, "D3D11/bigfly/media/gui/imagesets/TeamLogos.imageset.mt")),
    ("layout", |s| scene_open(s, "D3D11/bigfly/media/gui/layouts/Ads_Jumbotron_BostonCrab.layout.mt")),
    ("database", |s| scene_open(s, "D3D11/bigfly/media/database/bigfly.sqlite.mt")),
    ("about", |s| {
        scene_open(s, "D3D11/bigfly/media/gui/imagesets/TeamLogos.imageset.mt");
        actions::about(s);
    }),
    ("audio", |s| scene_open(s, "D3D11/bigfly/media/audio/UmpireCalls.fsb")),
    ("model", |s| scene_open(s, "D3D11/bigfly/media/characters/export/bodies/Bodies_Male1.DAE.mt")),
    ("stadium", |s| scene_open(s, "D3D11/bigfly/media/scenes/export/Stadium01/Stadium01.DAE.mt")),
    ("structure", |s| {
        scene_open(s, "D3D11/bigfly/media/gui/layouts/Ads_Jumbotron_BostonCrab.layout.mt");
        if let Some(ed) = &mut s.editor {
            ed.current_tab = ed.tabs.iter().position(|t| matches!(t, editor::Tab::Structure)).unwrap_or(0);
        }
    }),
];

/// Launch the editor. `rune_args` are passed to Rune (headless flags such as `--snap`).
pub fn run(game: Option<PathBuf>, rune_args: Vec<String>) {
    let headless = rune_args.iter().any(|a| a.starts_with("--snap") || a.starts_with("--tree") || a.starts_with("--script"));
    let spec = AppSpec {
        min_size: Some((900.0, 600.0)),
        scenes: SCENES,
        poll: Some(|s: &mut State, _now: f64, tx: &mut Tx| audio_view::poll(s, tx)),
        ..AppSpec::new(APP_NAME, (1400.0, 860.0), State::blank, view)
    };
    let mut app = App::new(spec).args(rune_args).on_close_request(close_request).compositor(viewport::ModelCompositor::default());
    for item in actions::menu_items() {
        app = app.menu_item(item);
    }
    app.init(move || State::start(game, headless)).run();
}

