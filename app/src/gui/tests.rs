//! GUI state tests. They run against a sandbox: a temp folder with a dummy game exe and *copies*
//! of a few real game files, so the real install is never written. Skipped when the game isn't found.

use std::path::{Path, PathBuf};

use rusqlite::types::Value;
use smbedit_core::game::{GAME_EXE, find_game_root};

use super::editor::Tab;
use super::{State, actions, browser};

const LAYOUT: &str = "D3D11/bigfly/media/gui/layouts/Ads_Jumbotron_BostonCrab.layout.mt";
const DB: &str = "D3D11/bigfly/media/database/bigfly.sqlite.mt";
const LOGOS: &str = "D3D11/bigfly/media/gui/imagesets/TeamLogos.imageset.mt";
const BANK: &str = "D3D11/bigfly/media/audio/stadium_05.fsb";

fn sandbox() -> Option<(tempfile::TempDir, PathBuf)> {
    let game = find_game_root(None)?;
    let dir = tempfile::tempdir().ok()?;
    let root = dir.path().to_path_buf();
    std::fs::write(root.join(GAME_EXE), b"dummy").ok()?;
    for rel in [LAYOUT, DB, LOGOS, BANK] {
        let dest = root.join(rel);
        std::fs::create_dir_all(dest.parent()?).ok()?;
        std::fs::copy(game.join(rel), &dest).ok()?;
    }
    Some((dir, root))
}

fn state(root: &Path) -> State {
    let s = State::start(Some(root.to_path_buf()), true);
    assert!(s.game.is_some(), "sandbox should be accepted as a game folder");
    s
}

#[test]
fn browser_filters_and_reveals() {
    let Some((_dir, root)) = sandbox() else { return };
    let mut s = state(&root);
    assert_eq!(s.entries.len(), 4);
    s.browser.search = rune::TextEdit::new("bostoncrab");
    browser::refresh(&mut s);
    let files: Vec<_> = s.browser.rows.iter().filter(|r| matches!(r, browser::Row::Entry(_))).collect();
    assert_eq!(files.len(), 1);
    s.browser.search = rune::TextEdit::new("");
    s.browser.reveal(&s.entries.clone(), LOGOS);
    assert!(s.browser.rows.iter().any(|r| matches!(r, browser::Row::Entry(i) if s.entries[*i].rel == LOGOS)));
}

#[test]
fn text_edit_save_and_restore() {
    let Some((_dir, root)) = sandbox() else { return };
    let path = root.join(LAYOUT);
    let original = std::fs::read(&path).unwrap();
    let mut s = state(&root);
    actions::open_path_now(&mut s, path.clone());
    let ed = s.ed();
    assert!(!ed.dirty());
    let t = ed.tabs.iter().position(|t| matches!(t, Tab::Text(_))).expect("text tab");
    let Tab::Text(i) = ed.tabs[t] else { unreachable!() };
    let edited = ed.texts[i].edit.text.replace("COMPLIMENTARY SUPLEX", "FREE SUPLEX");
    ed.texts[i].edit.replace_text(edited);
    assert!(ed.dirty());
    assert!(ed.validate().is_empty());
    assert!(actions::write_current(&mut s), "save failed: {:?}", s.modal.as_ref().map(|_| "modal"));
    assert!(!s.ed().dirty());
    assert_ne!(std::fs::read(&path).unwrap(), original);
    let rel = s.game.as_ref().unwrap().rel(&path);
    assert!(s.modified.contains(&rel));

    // Reopen: the edit persisted.
    actions::open_path_now(&mut s, path.clone());
    assert!(s.ed().texts[i].edit.text.contains("FREE SUPLEX"));

    // Restore original.
    let backups = &s.game.as_ref().unwrap().backups;
    backups.restore(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn broken_xml_is_reported() {
    let Some((_dir, root)) = sandbox() else { return };
    let mut s = state(&root);
    actions::open_path_now(&mut s, root.join(LAYOUT));
    let ed = s.ed();
    let Some(Tab::Text(i)) = ed.tabs.iter().copied().find(|t| matches!(t, Tab::Text(_))) else { panic!() };
    let broken = ed.texts[i].edit.text.replacen("</Window>", "", 1);
    ed.texts[i].edit.replace_text(broken);
    assert_eq!(ed.validate().len(), 1);
}

#[test]
fn database_row_edit_saves() {
    let Some((_dir, root)) = sandbox() else { return };
    let path = root.join(DB);
    let mut s = state(&root);
    actions::open_path_now(&mut s, path.clone());
    let db = s.ed().db.as_mut().expect("database");
    assert_eq!(db.table_name(), "teams");
    let name_col = db.columns.iter().position(|c| c.name == "name").unwrap();
    let rowid = match db.rows[0][0] {
        Value::Integer(i) => i,
        _ => panic!(),
    };
    db.update_row(0, rowid, &[(name_col, Value::Text("Testers".into()))]).unwrap();
    assert!(s.ed().dirty());
    assert!(actions::write_current(&mut s));

    actions::open_path_now(&mut s, path);
    let db = s.ed().db.as_ref().unwrap();
    assert_eq!(db.rows[0][name_col + 1], Value::Text("Testers".into()));
}

#[test]
fn imageset_regions_and_texture_round_trip() {
    let Some((_dir, root)) = sandbox() else { return };
    let path = root.join(LOGOS);
    let mut s = state(&root);
    actions::open_path_now(&mut s, path.clone());
    let ed = s.ed();
    let tex = ed.texture.as_ref().expect("texture");
    assert_eq!(tex.regions.len(), 17);
    assert_eq!(tex.regions[0].name, "1");
    // Re-encode the texture from itself: still loads with the same size.
    let full = tex.full.clone();
    let pkg = ed.package.as_mut().unwrap();
    tex.tex.replace_from_image(&mut pkg.cluster, &full, None, None, false).unwrap();
    ed.texture.as_mut().unwrap().dirty = true;
    assert!(actions::write_current(&mut s));
    actions::open_path_now(&mut s, path);
    let info = &s.ed().texture.as_ref().unwrap().info;
    assert_eq!((info.width, info.height), (2048, 2048));
}

#[test]
fn sound_replace_saves_and_reopens() {
    let Some((dir, root)) = sandbox() else { return };
    let path = root.join(BANK);
    let original = std::fs::read(&path).unwrap();
    let mut s = state(&root);
    actions::open_path_now(&mut s, path.clone());
    assert!(s.ed().tabs.contains(&Tab::Sounds));
    assert!(!s.ed().dirty());

    // A 2-second mono 22.05 kHz tone replaces sample 3 (converted to the bank's stereo 48 kHz).
    let tone: Vec<f32> = (0..44100).map(|i| (i as f32 * 0.06).sin() * 0.4).collect();
    let wav = dir.path().join("tone.wav");
    let pcm = smbedit_core::assets::audio::Pcm { rate: 22050, channels: vec![tone] };
    std::fs::write(&wav, pcm.to_wav()).unwrap();
    let mut tx = rune::Tx::default();
    super::audio_view::replace_from(&mut s, &mut tx, 3, &wav);
    assert!(s.modal.is_none(), "replace reported an error");
    assert!(s.ed().dirty());
    assert!(actions::write_current(&mut s));
    assert!(!s.ed().dirty());
    assert_ne!(std::fs::read(&path).unwrap(), original);

    actions::open_path_now(&mut s, path.clone());
    let bank = &s.ed().audio.as_ref().unwrap().bank;
    assert_eq!(bank.samples.len(), 8);
    let x = &bank.samples[3];
    assert_eq!((x.frequency, x.channels, x.num_samples), (48000, 2, 96000));
    assert_eq!(bank.decode(3).unwrap().frames(), 96000);
    s.game.as_ref().unwrap().backups.restore(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
}
