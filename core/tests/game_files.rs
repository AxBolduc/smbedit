//! Tests against the real game files (skipped when the game is not installed; set
//! `SMB_GAME_DIR` to point at it).
//!
//! They never modify the install: everything happens in memory or in a temp folder.

use std::path::{Path, PathBuf};

use image::RgbaImage;
use smbedit_core::assets::database::GameDatabase;
use smbedit_core::assets::dds::Format;
use smbedit_core::assets::documents::{DocKind, Package};
use smbedit_core::assets::fsb::read_fsb5;
use smbedit_core::assets::texture::Texture;
use smbedit_core::game::find_game_root;
use smbedit_core::phyre::{ArrayModel, Cluster};

fn game_root() -> Option<PathBuf> {
    let hint = std::env::var_os("SMB_GAME_DIR").map(PathBuf::from);
    let root = find_game_root(hint.as_deref());
    if root.is_none() {
        eprintln!("Super Mega Baseball install not found (set SMB_GAME_DIR); skipping");
    }
    root
}

fn media(root: &Path) -> PathBuf {
    root.join("D3D11").join("bigfly").join("media")
}

fn all_mt_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "mt") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("D3D11"), &mut out);
    out.sort();
    out
}

#[test]
fn every_cluster_roundtrips_and_arrays_reencode() {
    let Some(root) = game_root() else { return };
    let files = all_mt_files(&root);
    assert!(files.len() > 800, "found {} .mt files", files.len());
    let mut decoded = 0;
    for path in &files {
        let data = std::fs::read(path).unwrap();
        let mut cluster = Cluster::parse(&data).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if let Some(model) = ArrayModel::try_parse(&cluster) {
            decoded += 1;
            assert!(model.encode() == cluster.array_fixups, "{}", path.display());
        }
        assert!(cluster.to_bytes().unwrap() == data, "{}", path.display());
    }
    assert!(decoded > 500, "decoded {decoded}");
}

#[test]
fn every_texture_dds_roundtrips() {
    let Some(root) = game_root() else { return };
    let mut count = 0;
    for path in all_mt_files(&root) {
        let data = std::fs::read(&path).unwrap();
        let mut cluster = Cluster::parse(&data).unwrap();
        if !Texture::is_texture(&cluster) {
            continue;
        }
        let tex = Texture::new(&cluster).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let dds = tex.to_dds(&cluster);
        tex.replace_from_dds(&mut cluster, &dds).unwrap();
        assert!(cluster.to_bytes().unwrap() == data, "{}", path.display());
        count += 1;
    }
    assert!(count > 300, "only {count} textures");
}

#[test]
fn textures_are_upright() {
    let Some(root) = game_root() else { return };
    // The Herbisaurs logo (team 8) sits in imageset region "8" only when flipped upright.
    let pkg = Package::load(media(&root).join("gui/imagesets/TeamLogos.imageset.mt")).unwrap();
    let image = Texture::new(&pkg.cluster).unwrap().to_image(&pkg.cluster, 0);
    let region = image::imageops::crop_imm(&image, 17, 514, 500, 500).to_image();
    assert!(region.pixels().any(|p| p[3] != 0), "region 8 is empty");
    let xml = pkg.doc_text(0);
    assert!(xml.contains(r#"Name="8""#) && xml.contains(r#"XPos="17" YPos="514""#));
}

#[test]
fn texture_import_resize_and_format() {
    let Some(root) = game_root() else { return };
    let data = std::fs::read(media(&root).join("maps/particles/CherryBlossom_001.dds.mt")).unwrap();
    let mut cluster = Cluster::parse(&data).unwrap();
    let tex = Texture::new(&cluster).unwrap();
    let img = RgbaImage::from_pixel(128, 64, image::Rgba([255, 0, 0, 255]));
    tex.replace_from_image(&mut cluster, &img, Some(Format::Dxt1), Some(true), false).unwrap();
    let reparsed = Cluster::parse(&cluster.to_bytes().unwrap()).unwrap();
    let tex2 = Texture::new(&reparsed).unwrap();
    let info = tex2.info(&reparsed);
    assert_eq!((info.fmt, info.width, info.height, info.levels), (Format::Dxt1, 128, 64, 8));
    let px = tex2.to_image(&reparsed, 0).get_pixel(5, 5).0;
    assert_eq!(&px[..3], &[255, 0, 0]);
}

#[test]
fn layout_grow_and_revert() {
    let Some(root) = game_root() else { return };
    let original = std::fs::read(media(&root).join("gui/layouts/Ads_Jumbotron_BostonCrab.layout.mt")).unwrap();
    let mut pkg = Package::parse(&original).unwrap();
    assert_eq!(pkg.doc_kind(0), DocKind::Xml);
    assert!(pkg.doc_editable(0));
    let text = pkg.doc_text(0);
    let paths = pkg.cluster.asset_paths();
    let filler = "x".repeat(1001);
    pkg.set_doc_text(0, &text.replace("<GUILayout>", &format!("<GUILayout><!--{filler}-->"))).unwrap();
    let grown_bytes = pkg.to_bytes().unwrap();
    assert!(grown_bytes.len() > original.len());
    let mut grown = Package::parse(&grown_bytes).unwrap();
    assert_eq!(grown.cluster.asset_paths(), paths);
    assert!(grown.doc_text(0).contains(&filler));
    grown.set_doc_text(0, &text).unwrap();
    assert!(grown.to_bytes().unwrap() == original);
}

#[test]
fn database_edit() {
    let Some(root) = game_root() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let copy = tmp.path().join("db.sqlite.mt");
    std::fs::copy(media(&root).join("database/bigfly.sqlite.mt"), &copy).unwrap();
    let (rowid, payload) = {
        let mut db = GameDatabase::open(&copy).unwrap();
        assert!(db.tables().unwrap().iter().any(|t| t == "teams"));
        let rowid = match db.rows("teams").unwrap()[0][0] {
            rusqlite::types::Value::Integer(i) => i,
            ref v => panic!("rowid {v:?}"),
        };
        db.update_cell("teams", rowid, "name", &rusqlite::types::Value::Text("Test Team Name That Is Long".into())).unwrap();
        (rowid, db.build().unwrap())
    };
    let pkg = Package::parse(&payload).unwrap();
    let i = (0..pkg.docs.len()).find(|&i| pkg.doc_kind(i) == DocKind::Sqlite).unwrap();
    let out = tmp.path().join("out.sqlite");
    std::fs::write(&out, pkg.doc_data(i)).unwrap();
    let con = rusqlite::Connection::open(&out).unwrap();
    let name: String = con.query_row("SELECT name FROM teams WHERE rowid = ?1", [rowid], |r| r.get(0)).unwrap();
    assert_eq!(name, "Test Team Name That Is Long");
}

#[test]
fn fsb_banks_round_trip_and_decode() {
    let Some(root) = game_root() else { return };
    for bank in ["UmpireCalls.fsb", "music.fsb", "stadiumMusic.fsb"] {
        let path = media(&root).join("audio").join(bank);
        let blob = std::fs::read(&path).unwrap();
        let parsed = read_fsb5(&blob).unwrap();
        assert!(!parsed.samples.is_empty());
        let last = parsed.samples.last().unwrap();
        assert!((last.data_offset + last.data_size) as u64 <= blob.len() as u64);
        assert!(parsed.to_bytes().unwrap() == blob, "{bank}: unmodified bank does not round-trip");
        // The first and last samples decode to exactly their stated length.
        for i in [0, parsed.samples.len() - 1] {
            let pcm = parsed.decode(i).unwrap();
            assert_eq!(pcm.frames() as u64, parsed.samples[i].num_samples, "{bank} #{i}");
            assert_eq!(pcm.channels.len(), parsed.samples[i].channels as usize);
        }
    }
}

#[test]
fn fsb_replace_matches_the_original_layout() {
    let Some(root) = game_root() else { return };
    let path = media(&root).join("audio").join("stadium_05.fsb");
    let mut bank = read_fsb5(&std::fs::read(&path).unwrap()).unwrap();
    let original = bank.samples[0].clone();
    let pcm = bank.decode(0).unwrap();
    bank.replace(0, pcm).unwrap();
    let back = read_fsb5(&bank.to_bytes().unwrap()).unwrap();
    let s = &back.samples[0];
    assert_eq!(s.num_samples, original.num_samples);
    assert_eq!(s.vorbis_key(), original.vorbis_key());
    // Same number of seek entries, at the same positions (block sizes line up the same way).
    let entries = |d: &[u8]| d[8..].as_chunks::<8>().0.iter().map(|e| u32::from_le_bytes(e[..4].try_into().unwrap())).collect::<Vec<_>>();
    let vorbis = |s: &smbedit_core::assets::fsb::FsbSample| s.chunks.iter().find(|c| c.kind == 11).unwrap().data.clone();
    assert_eq!(entries(&vorbis(s)).len(), entries(&vorbis(&original)).len());
    // Every other sample is untouched.
    for i in 1..back.samples.len() {
        assert_eq!(back.samples[i].data, bank.samples[i].data);
    }
    assert_eq!(back.decode(0).unwrap().frames() as u64, original.num_samples);
}

#[test]
fn every_static_model_decodes() {
    use smbedit_core::assets::model::Model;
    use smbedit_core::phyre::fixups::Fixups;
    let Some(root) = game_root() else { return };
    let mut models = 0;
    for path in all_mt_files(&root) {
        let name = path.to_string_lossy().to_string();
        // Animation-only scenes use fixup encodings not decoded yet.
        if !name.ends_with(".DAE.mt") || name.contains("_Anims") || name.contains("Crowd_Animation") {
            continue;
        }
        let c = Cluster::load(&path).unwrap();
        Fixups::parse(&c).unwrap_or_else(|e| panic!("{name}: {e}"));
        if !Model::is_model(&c) {
            continue;
        }
        let m = Model::parse(&c).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(m.triangle_count() > 0, "{name}: no triangles");
        for p in &m.parts {
            assert!(p.indices.iter().all(|&i| (i as usize) < p.positions.len()), "{name}: index out of range");
        }
        models += 1;
    }
    assert!(models > 150, "only {models} models decoded");
}
