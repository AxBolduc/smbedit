//! One open asset file: its in-memory state, its editor tabs and how it serialises.

use std::path::{Path, PathBuf};

use rune::{Cx, El};
use rune_kit::Kit;
use smbedit_core::assets::database::GameDatabase;
use smbedit_core::assets::documents::{DocKind, Package};
use smbedit_core::assets::fsb::read_fsb5;
use smbedit_core::assets::texture::Texture;
use smbedit_core::assets::xml;
use smbedit_core::{Error, Result};

use super::State;
use super::audio_view::AudioView;
use super::db_view::DbView;
use super::model_view::ModelView;
use super::structure_view::StructureView;
use super::text_view::{BinDoc, TextDoc};
use super::texture_view::TextureView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Database,
    Texture,
    Text(usize),
    Binary(usize),
    Structure,
    Sounds,
    Model,
}

pub struct AssetEditor {
    pub path: PathBuf,
    /// The parsed cluster (absent for `.fsb` and plain `.sqlite`).
    pub package: Option<Package>,
    pub db: Option<DbView>,
    pub texture: Option<TextureView>,
    pub texts: Vec<TextDoc>,
    pub binaries: Vec<BinDoc>,
    pub structure: Option<StructureView>,
    pub audio: Option<AudioView>,
    pub model: Option<ModelView>,
    pub tabs: Vec<Tab>,
    pub current_tab: usize,
    pub notes: Vec<String>,
}

impl AssetEditor {
    pub fn open(path: &Path) -> Result<AssetEditor> {
        let mut ed = AssetEditor {
            path: path.to_path_buf(),
            package: None,
            db: None,
            texture: None,
            texts: Vec::new(),
            binaries: Vec::new(),
            structure: None,
            audio: None,
            model: None,
            tabs: Vec::new(),
            current_tab: 0,
            notes: Vec::new(),
        };
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name.ends_with(".fsb") {
            ed.audio = Some(AudioView::new(read_fsb5(&std::fs::read(path)?)?));
            ed.tabs.push(Tab::Sounds);
            return Ok(ed);
        }
        if name.ends_with(".sqlite") {
            ed.db = Some(DbView::new(GameDatabase::open(path)?)?);
            ed.tabs.push(Tab::Database);
            ed.notes.push("This is the database the game writes while running. Close the game before saving.".into());
            return Ok(ed);
        }

        let pkg = Package::load(path)?;
        let has_db = (0..pkg.docs.len()).any(|i| pkg.doc_kind(i) == DocKind::Sqlite);
        if has_db {
            ed.db = Some(DbView::new(GameDatabase::open(path)?)?);
            ed.tabs.push(Tab::Database);
            ed.notes.push(
                "This is the game's default database. The game also keeps a working copy (bigfly.sqlite) next to it - you may need to edit that one as well."
                    .into(),
            );
        }
        if smbedit_core::assets::model::Model::is_model(&pkg.cluster) {
            match ModelView::new(path, &pkg.cluster) {
                Ok(m) => {
                    ed.model = Some(m);
                    ed.tabs.push(Tab::Model);
                }
                Err(e) => ed.notes.push(format!("Model could not be decoded: {e}")),
            }
        }
        let mut texture = None;
        if Texture::is_texture(&pkg.cluster) {
            match Texture::new(&pkg.cluster) {
                Ok(t) => texture = Some(t),
                Err(e) => ed.notes.push(format!("Texture not editable: {e}")),
            }
        }
        let imageset_xml = (0..pkg.docs.len())
            .find(|&i| pkg.docs[i].class_name == "Imageset" && pkg.doc_kind(i) == DocKind::Xml)
            .map(|i| pkg.doc_text(i));
        if let Some(t) = texture {
            ed.texture = Some(TextureView::new(&pkg.cluster, t, imageset_xml.as_deref()));
            ed.tabs.push(Tab::Texture);
        }
        if !has_db {
            for i in 0..pkg.docs.len() {
                let kind = pkg.doc_kind(i);
                let doc = &pkg.docs[i];
                let short = if doc.name.is_empty() {
                    doc.class_name.clone()
                } else {
                    doc.name.replace('\\', "/").rsplit('/').next().unwrap_or("").to_string()
                };
                let title = format!("{short} ({})", kind.name().to_uppercase());
                if kind.is_textual() {
                    ed.tabs.push(Tab::Text(ed.texts.len()));
                    ed.texts.push(TextDoc::new(&pkg, i, title));
                } else {
                    ed.tabs.push(Tab::Binary(ed.binaries.len()));
                    ed.binaries.push(BinDoc::new(&pkg, i, title));
                }
            }
        }
        ed.structure = Some(StructureView::new(&pkg.cluster, pkg.model.as_ref()));
        ed.tabs.push(Tab::Structure);
        if pkg.model.is_none() && ed.texture.is_none() && ed.model.is_none() {
            ed.notes.push(
                "This file type can be inspected but not edited yet (its internal layout is only partly decoded). See docs/FORMAT.md."
                    .into(),
            );
        }
        ed.package = Some(pkg);
        Ok(ed)
    }

    pub fn tab_title(&self, tab: Tab) -> String {
        match tab {
            Tab::Database => "Database".into(),
            Tab::Texture => "Texture".into(),
            Tab::Text(i) => format!("{}{}", self.texts[i].title, if self.texts[i].dirty() { " •" } else { "" }),
            Tab::Binary(i) => format!("{}{}", self.binaries[i].title, if self.binaries[i].dirty { " •" } else { "" }),
            Tab::Structure => "Structure".into(),
            Tab::Sounds => format!("Sounds{}", if self.audio.as_ref().is_some_and(|a| a.bank.dirty()) { " •" } else { "" }),
            Tab::Model => "Model".into(),
        }
    }

    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    // ------------------------------------------------------------------ save
    pub fn can_save(&self) -> bool {
        self.package.is_some() || self.db.is_some() || self.audio.is_some()
    }

    pub fn dirty(&self) -> bool {
        self.texture.as_ref().is_some_and(|t| t.dirty)
            || self.texts.iter().any(TextDoc::dirty)
            || self.binaries.iter().any(|b| b.dirty)
            || self.db.as_ref().is_some_and(|d| d.dirty)
            || self.audio.as_ref().is_some_and(|a| a.bank.dirty())
    }

    /// Problems the user should confirm before saving (malformed XML).
    pub fn validate(&self) -> Vec<String> {
        self.texts
            .iter()
            .filter(|t| t.kind == DocKind::Xml)
            .filter_map(|t| xml::check(&t.edit.text).map(|p| format!("{}: {}", t.title, p.message)))
            .collect()
    }

    /// Push pending edits into the model and serialise the file.
    pub fn build_payload(&mut self) -> Result<Vec<u8>> {
        if let Some(pkg) = &mut self.package {
            for t in &self.texts {
                if t.dirty() {
                    pkg.set_doc_text(t.doc, &t.plain_text())?;
                }
            }
        }
        if let Some(db) = &mut self.db {
            return db.db.build();
        }
        if let Some(a) = &self.audio {
            return a.bank.to_bytes();
        }
        match &mut self.package {
            Some(pkg) => pkg.cluster.to_checked_bytes(),
            None => Err(Error::Value("this file type cannot be saved".into())),
        }
    }

    /// Re-read the structure inspector after the cluster changed (texture or blob import).
    pub fn rebuild_structure(&mut self) {
        if let Some(pkg) = &self.package {
            self.structure = Some(StructureView::new(&pkg.cluster, pkg.model.as_ref()));
        }
    }

    pub fn mark_saved(&mut self) {
        if let Some(t) = &mut self.texture {
            t.dirty = false;
        }
        for t in &mut self.texts {
            t.original = t.edit.text.clone();
        }
        for b in &mut self.binaries {
            b.dirty = false;
        }
        if let Some(d) = &mut self.db {
            d.dirty = false;
        }
        if let Some(a) = &mut self.audio {
            for x in &mut a.bank.samples {
                x.replaced = false;
            }
        }
    }
}

pub fn tab_view(s: &State, ed: &AssetEditor, tab: Tab, k: &Kit, cx: &mut Cx<State>, layer: &mut Vec<El>) -> El {
    match tab {
        Tab::Database => super::db_view::view(s, k),
        Tab::Texture => super::texture_view::view(s, k, cx, layer),
        Tab::Text(i) => super::text_view::text_view(&ed.texts[i], i, k),
        Tab::Binary(i) => super::text_view::binary_view(&ed.binaries[i], i, ed, k),
        Tab::Structure => super::structure_view::view(s, k),
        Tab::Sounds => super::audio_view::view(s, k),
        Tab::Model => super::model_view::view(s, k, cx),
    }
}
