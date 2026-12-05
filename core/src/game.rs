//! Locating the game install, indexing its assets and managing backups.

use std::io::Write;
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::error::{Error, Result};

pub const GAME_FOLDER_NAME: &str = "Super Mega Baseball";
pub const GAME_EXE: &str = "supermegabaseball.exe";
pub const MEDIA_ROOT: &str = "D3D11";
pub const BACKUP_DIR: &str = ".smbedit/backups";

/// Asset categories in display order; the first match wins.
pub const CATEGORIES: [&str; 13] = [
    "Database",
    "GUI / Imagesets",
    "GUI / Layouts",
    "GUI / Fonts",
    "GUI / Schemes",
    "GUI / Animations",
    "Textures",
    "Models",
    "Animation sets",
    "Levels",
    "Shaders",
    "Audio",
    "Other",
];

/// Category of a game-relative path (`key` is `"/" + lowercase relative path`).
pub fn category_of(key: &str) -> &'static str {
    let ends = |s: &str| key.ends_with(s);
    let texture = Regex::new(r"(?i)\.(dds|png|tga|jpg)\.mt$").expect("regex");
    if key.contains("/database/") && (ends(".sqlite") || ends(".sqlite.mt")) {
        "Database"
    } else if ends(".imageset.mt") {
        "GUI / Imagesets"
    } else if ends(".layout.mt") {
        "GUI / Layouts"
    } else if ends(".font.mt") {
        "GUI / Fonts"
    } else if ends(".scheme.mt") {
        "GUI / Schemes"
    } else if key.contains("/gui/animations/") || ends(".anims.mt") {
        "GUI / Animations"
    } else if texture.is_match(key) {
        "Textures"
    } else if ends(".dae.mt") {
        "Models"
    } else if ends(".ags.mt") {
        "Animation sets"
    } else if ends(".plv.mt") || ends(".plvp.mt") {
        "Levels"
    } else if key.contains(".fx") && ends(".mt") {
        "Shaders"
    } else if ends(".fsb") || ends(".fdp.mt") {
        "Audio"
    } else {
        "Other"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetEntry {
    pub path: PathBuf,
    /// Forward-slash path relative to the game root.
    pub rel: String,
    pub category: &'static str,
    pub size: u64,
}

impl AssetEntry {
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn display_name(&self) -> String {
        let name = self.name();
        if self.category == "Database" {
            if let Some(stem) = name.strip_suffix(".mt").filter(|_| name.ends_with(".sqlite.mt")) {
                return format!("{stem}  (default, packed)");
            }
            if name.ends_with(".sqlite") {
                return if name == "bigfly.sqlite" { format!("{name}  (live copy)") } else { name };
            }
        }
        name.strip_suffix(".mt").map(String::from).unwrap_or(name)
    }
}

pub fn is_game_root(path: &Path) -> bool {
    path.join(GAME_EXE).is_file() && path.join(MEDIA_ROOT).is_dir()
}

/// Canonical path without Windows' `\\?\` prefix.
pub fn resolve(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) }
    })
}

fn steam_library_roots() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        for (hive, key) in [(HKEY_CURRENT_USER, r"Software\Valve\Steam"), (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam")] {
            if let Ok(k) = RegKey::predef(hive).open_subkey(key) {
                for value in ["SteamPath", "InstallPath"] {
                    if let Ok(v) = k.get_value::<String, _>(value) {
                        candidates.push(PathBuf::from(v));
                    }
                }
            }
        }
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join(".steam/steam"));
        candidates.push(home.join(".local/share/Steam"));
    }
    let mut roots = Vec::new();
    let re = Regex::new(r#""path"\s+"([^"]+)""#).expect("regex");
    for steam in candidates {
        let vdf = steam.join("steamapps").join("libraryfolders.vdf");
        roots.push(steam);
        if let Ok(bytes) = std::fs::read(&vdf) {
            let text = String::from_utf8_lossy(&bytes);
            for m in re.captures_iter(&text) {
                roots.push(PathBuf::from(m[1].replace("\\\\", "\\")));
            }
        }
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for r in roots {
        if !unique.contains(&r) {
            unique.push(r);
        }
    }
    unique
}

/// Best-effort detection of the game folder.
pub fn find_game_root(hint: Option<&Path>) -> Option<PathBuf> {
    let mut checks: Vec<PathBuf> = Vec::new();
    if let Some(h) = hint {
        checks.push(h.to_path_buf());
    }
    if let Some(env) = std::env::var_os("SMB_GAME_DIR").filter(|v| !v.is_empty()) {
        checks.push(PathBuf::from(env));
    }
    // Editor placed inside or near the game folder (e.g. <game>/editor-rust/target/release).
    if let Ok(exe) = std::env::current_exe() {
        checks.extend(resolve(&exe).ancestors().skip(1).take(5).map(Path::to_path_buf));
    }
    if let Ok(cwd) = std::env::current_dir() {
        checks.extend(cwd.ancestors().take(4).map(Path::to_path_buf));
    }
    for lib in steam_library_roots() {
        checks.push(lib.join("steamapps").join("common").join(GAME_FOLDER_NAME));
    }
    checks.into_iter().find(|p| is_game_root(p)).map(|p| resolve(&p))
}

pub fn not_a_game_root(root: &Path) -> Error {
    Error::Value(format!(
        "{} does not look like a Super Mega Baseball install (expected {GAME_EXE} and a {MEDIA_ROOT} folder)",
        root.display()
    ))
}

#[derive(Debug, Clone)]
pub struct GameInstall {
    pub root: PathBuf,
    pub backups: BackupManager,
}

impl GameInstall {
    pub fn new(root: impl AsRef<Path>) -> Result<GameInstall> {
        let root = resolve(root.as_ref());
        if !is_game_root(&root) {
            return Err(not_a_game_root(&root));
        }
        Ok(GameInstall { backups: BackupManager::new(root.clone()), root })
    }

    pub fn media_root(&self) -> PathBuf {
        self.root.join(MEDIA_ROOT)
    }

    pub fn contains(&self, path: &Path) -> bool {
        resolve(path).starts_with(&self.root)
    }

    /// Forward-slash path relative to the game root.
    pub fn rel(&self, path: &Path) -> String {
        rel_path(&self.root, path)
    }

    pub fn scan(&self) -> Vec<AssetEntry> {
        let mut entries = Vec::new();
        walk(&self.media_root(), &mut |path| {
            let low = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !(low.ends_with(".mt") || low.ends_with(".fsb") || low.ends_with(".sqlite")) {
                return;
            }
            let rel = rel_path(&self.root, path);
            let key = format!("/{}", rel.to_lowercase());
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            entries.push(AssetEntry { path: path.to_path_buf(), rel, category: category_of(&key), size });
        });
        entries
    }
}

fn rel_path(root: &Path, path: &Path) -> String {
    let p = resolve(path);
    let rel = p.strip_prefix(root).unwrap_or(&p);
    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// Depth-first walk with sorted directory and file names (files of a folder before subfolders,
/// like `os.walk`).
fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            dirs.push(e.path());
        } else if ft.is_file() {
            files.push(e.path());
        }
    }
    files.sort();
    dirs.sort();
    for p in &files {
        f(p);
    }
    for d in &dirs {
        walk(d, f);
    }
}

/// Keeps a pristine copy of every file before the editor first modifies it.
///
/// Backups live in `<game>/.smbedit/backups/<relative path>`. Steam's "Verify integrity of game
/// files" is another way to restore originals.
#[derive(Debug, Clone)]
pub struct BackupManager {
    pub root: PathBuf,
    pub dir: PathBuf,
}

impl BackupManager {
    pub fn new(root: PathBuf) -> BackupManager {
        BackupManager { dir: root.join(BACKUP_DIR), root }
    }

    pub fn backup_path(&self, path: &Path) -> Result<PathBuf> {
        let p = resolve(path);
        let rel = p
            .strip_prefix(&self.root)
            .map_err(|_| Error::Value(format!("{} is not inside the game folder", path.display())))?;
        Ok(self.dir.join(rel))
    }

    pub fn has_backup(&self, path: &Path) -> bool {
        self.backup_path(path).is_ok_and(|p| p.is_file())
    }

    pub fn ensure_backup(&self, path: &Path) -> Result<PathBuf> {
        let dest = self.backup_path(path)?;
        if !dest.exists() {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(path, &dest)?;
        }
        Ok(dest)
    }

    pub fn restore(&self, path: &Path) -> Result<()> {
        let src = self.backup_path(path)?;
        if !src.is_file() {
            return Err(Error::Value(format!("no backup for {}", path.display())));
        }
        std::fs::copy(&src, path)?;
        Ok(())
    }

    pub fn modified_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if self.dir.is_dir() {
            walk(&self.dir, &mut |p| {
                if let Ok(rel) = p.strip_prefix(&self.dir) {
                    out.push(self.root.join(rel));
                }
            });
        }
        out.sort();
        out
    }

    /// Back up (first time only) then atomically replace `path`.
    pub fn write(&self, path: &Path, payload: &[u8]) -> Result<()> {
        if path.exists() {
            self.ensure_backup(path)?;
        }
        write_atomic(path, payload)
    }
}

/// Write via a temp file in the same folder, then rename over the target.
pub fn write_atomic(path: &Path, payload: &[u8]) -> Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new().prefix(".smbedit_").suffix(".tmp").tempfile_in(dir)?;
    tmp.write_all(payload)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| Error::Io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_manager() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(GAME_EXE), b"MZ").unwrap();
        std::fs::create_dir(root.join(MEDIA_ROOT)).unwrap();
        let game = GameInstall::new(root).unwrap();
        let target = game.root.join(MEDIA_ROOT).join("file.mt");
        std::fs::write(&target, b"original").unwrap();
        game.backups.write(&target, b"modified").unwrap();
        game.backups.write(&target, b"modified again").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"modified again");
        assert!(game.backups.has_backup(&target));
        assert_eq!(game.backups.modified_files(), [target.clone()]);
        game.backups.restore(&target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let leftovers = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!leftovers);
        assert!(game.backups.dir.is_dir());
        assert_eq!(game.rel(&target), "D3D11/file.mt");
        let entries = game.scan();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].category, "Other");
    }

    #[test]
    fn categories() {
        assert_eq!(category_of("/d3d11/bigfly/media/database/bigfly.sqlite.mt"), "Database");
        assert_eq!(category_of("/d3d11/x/teamlogos.imageset.mt"), "GUI / Imagesets");
        assert_eq!(category_of("/d3d11/x/a.dds.mt"), "Textures");
        assert_eq!(category_of("/d3d11/x/a.fx.mt"), "Shaders");
        assert_eq!(category_of("/d3d11/x/music.fsb"), "Audio");
    }

    #[test]
    fn display_names() {
        let e = |name: &str, cat| AssetEntry { path: PathBuf::from(name), rel: name.into(), category: cat, size: 0 };
        assert_eq!(e("bigfly.sqlite.mt", "Database").display_name(), "bigfly.sqlite  (default, packed)");
        assert_eq!(e("bigfly.sqlite", "Database").display_name(), "bigfly.sqlite  (live copy)");
        assert_eq!(e("Logo.dds.mt", "Textures").display_name(), "Logo.dds");
    }
}
