//! Window-level commands: opening the game and files, saving with backups, restoring originals,
//! and the native menus.

use std::path::{Path, PathBuf};

use rune::{FileDialogOptions, MenuItem, Tx};
use smbedit_core::game::{GameInstall, write_atomic};
use smbedit_core::util::human_size;

use super::modal::{Confirmed, Modal, Then};
use super::{APP_NAME, AssetEditor, State, browser, settings};

// ------------------------------------------------------------------ game folder

pub fn open_game(s: &mut State, root: PathBuf) {
    let game = match GameInstall::new(&root) {
        Ok(g) => g,
        Err(e) => {
            s.modal = Some(Modal::error("Not a game folder", e));
            return;
        }
    };
    if !s.ephemeral {
        settings::save_game_root(&game.root);
    }
    s.entries = game.scan();
    s.modified = game.backups.modified_files().iter().map(|p| game.rel(p)).collect();
    s.status = format!("Loaded {} assets from {}", s.entries.len(), game.root.display());
    s.game = Some(game);
    s.browser = browser::Browser::default();
    browser::refresh(s);
}

pub fn choose_game(s: &mut State, tx: &mut Tx) {
    let mut opts = FileDialogOptions { title: "Select the Super Mega Baseball folder".into(), ..Default::default() };
    opts.directory = s.game.as_ref().map(|g| g.root.clone());
    tx.open_folder(opts, |s: &mut State, res, tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            if s.editor.as_ref().is_some_and(AssetEditor::dirty) {
                s.modal = Some(Modal::unsaved(s, Then::OpenGame(path)));
            } else {
                s.editor = None;
                open_game(s, path);
                sync_title(s, tx);
            }
        }
    });
}

// ------------------------------------------------------------------ files

pub fn choose_file(s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions {
        title: "Open asset".into(),
        directory: s.game.as_ref().map(GameInstall::media_root),
        ..Default::default()
    }
    .filter("Game assets", &["mt", "sqlite", "fsb"])
    .filter("All files", &["*"]);
    tx.open_file(opts, |s: &mut State, res, tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            request_open(s, tx, path);
        }
    });
}

/// Open `path`, asking about unsaved changes first.
pub fn request_open(s: &mut State, tx: &mut Tx, path: PathBuf) {
    if s.editor.as_ref().is_some_and(|e| e.path == path) {
        return;
    }
    if s.editor.as_ref().is_some_and(AssetEditor::dirty) {
        s.modal = Some(Modal::unsaved(s, Then::Open(path)));
        return;
    }
    open_path_now(s, path);
    sync_title(s, tx);
}

/// Open `path` replacing the current editor (no unsaved-changes check).
pub fn open_path_now(s: &mut State, path: PathBuf) {
    s.editor = None;
    match AssetEditor::open(&path) {
        Ok(ed) => {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            s.status = format!("{}  —  {}", path.display(), human_size(size));
            s.editor = Some(ed);
        }
        Err(e) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            s.modal = Some(Modal::error("Could not open file", format!("{name}:\n{e}")));
        }
    }
}

/// Continue after the unsaved-changes prompt.
pub fn run_then(s: &mut State, tx: &mut Tx, then: Then) {
    match then {
        Then::Quit => {
            s.editor = None;
            tx.quit();
        }
        Then::Open(path) => {
            open_path_now(s, path);
            sync_title(s, tx);
        }
        Then::OpenGame(path) => {
            s.editor = None;
            open_game(s, path);
            sync_title(s, tx);
        }
    }
}

pub fn sync_title(s: &State, tx: &mut Tx) {
    let title = match &s.editor {
        Some(ed) => format!("{}{} — {APP_NAME}", if ed.dirty() { "*" } else { "" }, ed.file_name()),
        None => match &s.game {
            Some(g) => format!("{APP_NAME} — {}", g.root.display()),
            None => APP_NAME.to_string(),
        },
    };
    tx.set_title(title);
}

// ------------------------------------------------------------------ save

fn in_game(s: &State, path: &Path) -> bool {
    s.game.as_ref().is_some_and(|g| g.contains(path))
}

pub fn has_backup(s: &State, path: &Path) -> bool {
    in_game(s, path) && s.game.as_ref().is_some_and(|g| g.backups.has_backup(path))
}

pub fn save(s: &mut State, tx: &mut Tx) {
    request_save(s, tx, None);
}

/// Validate, then save; `then` runs only if the save succeeds.
pub fn request_save(s: &mut State, tx: &mut Tx, then: Option<Then>) {
    let Some(ed) = &s.editor else { return };
    if !ed.can_save() {
        return;
    }
    let problems = ed.validate();
    if !problems.is_empty() {
        s.modal = Some(Modal::confirm(
            "Validation problems",
            format!(
                "The edited content has problems:\n\n{}\n\nThe game may fail to load it. Save anyway?",
                problems.join("\n")
            ),
            "Save anyway",
            Confirmed::SaveAnyway(then),
        ));
        return;
    }
    save_now(s, tx, then);
}

fn save_now(s: &mut State, tx: &mut Tx, then: Option<Then>) {
    if write_current(s) {
        sync_title(s, tx);
        if let Some(t) = then {
            run_then(s, tx, t);
        }
    }
}

/// Serialise the open file and write it (backing up the original first). Returns success.
pub fn write_current(s: &mut State) -> bool {
    let in_game_dir = s.editor.as_ref().is_some_and(|e| in_game(s, &e.path));
    let Some(ed) = s.editor.as_mut() else { return false };
    let result = ed.build_payload().and_then(|payload| {
        if in_game_dir {
            s.game.as_ref().expect("game").backups.write(&ed.path, &payload)?;
        } else {
            let mut name = ed.path.file_name().unwrap_or_default().to_os_string();
            name.push(".smbedit.bak");
            let backup = ed.path.with_file_name(name);
            if !backup.exists() {
                std::fs::copy(&ed.path, &backup)?;
            }
            write_atomic(&ed.path, &payload)?;
        }
        Ok(payload.len())
    });
    match result {
        Ok(len) => {
            ed.mark_saved();
            let path = ed.path.clone();
            s.status = format!("Saved {} ({})", ed.file_name(), human_size(len as u64));
            refresh_entry(s, &path);
            true
        }
        Err(e) => {
            s.modal = Some(Modal::error("Save failed", e));
            false
        }
    }
}

/// Update the browser's modified marker and size for `path`.
fn refresh_entry(s: &mut State, path: &Path) {
    let Some(g) = &s.game else { return };
    if !g.contains(path) {
        return;
    }
    let rel = g.rel(path);
    if g.backups.has_backup(path) {
        s.modified.insert(rel.clone());
    } else {
        s.modified.remove(&rel);
    }
    if let Some(e) = s.entries.iter_mut().find(|e| e.rel == rel) {
        e.size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(e.size);
    }
}

// ------------------------------------------------------------------ restore

pub fn restore_current(s: &mut State, _tx: &mut Tx) {
    let Some(ed) = &s.editor else { return };
    if !has_backup(s, &ed.path) {
        return;
    }
    s.modal = Some(Modal::confirm(
        "Restore original",
        format!("Replace {} with the original backed-up copy?", ed.file_name()),
        "Restore",
        Confirmed::RestoreCurrent,
    ));
}

pub fn restore_all(s: &mut State, _tx: &mut Tx) {
    let Some(g) = &s.game else { return };
    let files = g.backups.modified_files();
    if files.is_empty() {
        s.modal = Some(Modal::info("Restore", "No files have been modified."));
        return;
    }
    s.modal = Some(Modal::confirm(
        "Restore all",
        format!("Restore {} file(s) to their originals?", files.len()),
        "Restore all",
        Confirmed::RestoreAll,
    ));
}

pub fn confirmed(s: &mut State, tx: &mut Tx, action: Confirmed) {
    match action {
        Confirmed::SaveAnyway(then) => save_now(s, tx, then),
        Confirmed::RestoreCurrent => {
            let Some(path) = s.editor.as_ref().map(|e| e.path.clone()) else { return };
            s.editor = None;
            let result = s.game.as_ref().expect("game").backups.restore(&path);
            refresh_entry(s, &path);
            match result {
                Ok(()) => {
                    open_path_now(s, path);
                    s.status = "Restored the original file".into();
                }
                Err(e) => s.modal = Some(Modal::error("Restore failed", e)),
            }
            sync_title(s, tx);
        }
        Confirmed::RestoreAll => {
            s.editor = None;
            let Some(g) = &s.game else { return };
            let files = g.backups.modified_files();
            let mut failed = Vec::new();
            for f in &files {
                if let Err(e) = g.backups.restore(f) {
                    failed.push(format!("{}: {e}", g.rel(f)));
                }
            }
            for f in &files {
                refresh_entry(s, f);
            }
            s.status = format!("Restored {} file(s)", files.len() - failed.len());
            if !failed.is_empty() {
                s.modal = Some(Modal::error("Restore failed", failed.join("\n")));
            }
            sync_title(s, tx);
        }
    }
}

// ------------------------------------------------------------------ misc

pub fn show_modified(s: &mut State) {
    let Some(g) = &s.game else {
        s.modal = Some(Modal::info("Modified files", "No game folder is open."));
        return;
    };
    let files: Vec<String> = g.backups.modified_files().iter().map(|f| g.rel(f)).collect();
    let body = if files.is_empty() { "No files have been modified by the editor.".to_string() } else { files.join("\n") };
    s.modal = Some(Modal::info("Modified files", body));
}

pub fn open_backups(s: &mut State, tx: &mut Tx) {
    let Some(g) = &s.game else { return };
    let dir = g.backups.dir.clone();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        s.modal = Some(Modal::error("Backups folder", e));
        return;
    }
    if let Err(e) = tx.open_path(&dir) {
        s.modal = Some(Modal::error("Backups folder", format!("{e:?}")));
    }
}

pub fn reveal_current(s: &mut State, tx: &mut Tx) {
    if let Some(ed) = &s.editor {
        let path = ed.path.clone();
        if tx.reveal_path(&path).is_err() {
            if let Some(parent) = path.parent() {
                let _ = tx.open_path(parent);
            }
        }
    }
}

/// `docs/FORMAT.md` next to the executable (release layout) or in the source tree.
fn find_docs() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().skip(1).take(4).map(|d| d.join("docs").join("FORMAT.md")));
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs").join("FORMAT.md"));
    candidates.into_iter().find(|p| p.is_file())
}

pub fn open_docs(s: &mut State, tx: &mut Tx) {
    match find_docs() {
        Some(p) => {
            if let Err(e) = tx.open_path(&p) {
                s.modal = Some(Modal::error("File format notes", format!("{e:?}")));
            }
        }
        None => s.modal = Some(Modal::info("File format notes", "docs/FORMAT.md was not found next to the editor.")),
    }
}

pub fn about(s: &mut State) {
    s.modal = Some(Modal::info(
        format!("About {APP_NAME}"),
        format!(
            "{APP_NAME} {}\n\nAn unofficial, community asset editor for Super Mega Baseball: Extra Innings (PhyreEngine-based).\n\nNot affiliated with Metalhead Software. Always keep backups of your game files.",
            smbedit_core::VERSION
        ),
    ));
}

pub fn exit(s: &mut State, tx: &mut Tx) {
    if s.editor.as_ref().is_some_and(AssetEditor::dirty) {
        s.modal = Some(Modal::unsaved(s, Then::Quit));
    } else {
        tx.quit();
    }
}

fn shortcut(text: &str) -> rune::Shortcut {
    text.parse().expect("valid shortcut")
}

pub fn menu_items() -> Vec<MenuItem<State>> {
    vec![
        MenuItem::new("Open game folder…", choose_game).menu("File").id("file-game"),
        MenuItem::new("Open file…", choose_file).menu("File").id("file-open").key_equivalent(shortcut("mod+o")),
        MenuItem::separator().menu("File"),
        MenuItem::new("Save", save).menu("File").id("file-save").key_equivalent(shortcut("mod+s")),
        MenuItem::new("Restore original…", restore_current).menu("File").id("file-restore"),
        MenuItem::new("Show in folder", reveal_current).menu("File").id("file-reveal"),
        MenuItem::separator().menu("File"),
        MenuItem::new("Exit", exit).menu("File").id("file-exit").key_equivalent(shortcut("mod+q")),
        MenuItem::new("Show modified files", |s: &mut State, _tx: &mut Tx| show_modified(s)).menu("Tools").id("tools-modified"),
        MenuItem::new("Restore all originals…", restore_all).menu("Tools").id("tools-restore-all"),
        MenuItem::new("Open backups folder", open_backups).menu("Tools").id("tools-backups"),
        MenuItem::new("File format notes", open_docs).menu("Help").id("help-docs"),
        MenuItem::new("About", |s: &mut State, _tx: &mut Tx| about(s)).menu("Help").id("help-about"),
    ]
}
