//! The one remembered setting: the last game folder.
//!
//! Stored as plain text in `%APPDATA%\smbedit\game_root.txt` (or `$XDG_CONFIG_HOME/smbedit`,
//! `~/.config/smbedit`). `SMBEDIT_CONFIG_DIR` overrides the folder.

use std::path::PathBuf;

fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SMBEDIT_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("smbedit"))
}

pub fn load_game_root() -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_dir()?.join("game_root.txt")).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

pub fn save_game_root(root: &std::path::Path) {
    if let Some(dir) = config_dir() {
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::write(dir.join("game_root.txt"), root.to_string_lossy().as_bytes());
        }
    }
}
