//! Byte blobs embedded in clusters: CEGUI XML, the SQLite database, shader code...
//!
//! Many of the game's classes derive from `RawDataBlock { PArray<PUInt8> mData }`:
//!
//! * `Layout`       - CEGUI window layout XML       (gui/layouts/*.layout.mt)
//! * `Imageset`     - CEGUI imageset XML + texture  (gui/imagesets/*.imageset.mt)
//! * `Font`         - CEGUI font XML                (gui/fonts/*.font.mt)
//! * `Scheme`       - CEGUI scheme + LookNFeel XML  (gui/schemes/*.scheme.mt)
//! * `RawDataBlock` - the SQLite database, UI animation XML, ...
//!
//! This module exposes each of those blobs as an [`EmbeddedDocument`].

use crate::error::Result;
use crate::phyre::{ArrayModel, Cluster};

pub const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
pub const UTF8_BOM: &[u8; 3] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Sqlite,
    Xml,
    Text,
    Binary,
}

impl DocKind {
    pub fn name(self) -> &'static str {
        match self {
            DocKind::Sqlite => "sqlite",
            DocKind::Xml => "xml",
            DocKind::Text => "text",
            DocKind::Binary => "binary",
        }
    }

    pub fn is_textual(self) -> bool {
        matches!(self, DocKind::Xml | DocKind::Text)
    }
}

/// Classify a blob the way the editor presents it.
pub fn kind_of(data: &[u8]) -> DocKind {
    if data.starts_with(SQLITE_MAGIC) {
        return DocKind::Sqlite;
    }
    // Python's bytes.lstrip(chars) semantics: strip any of the BOM bytes, then whitespace.
    let head = &data[..data.len().min(64)];
    let head: &[u8] = {
        let i = head.iter().position(|b| !UTF8_BOM.contains(b)).unwrap_or(head.len());
        let rest = &head[i..];
        let j = rest.iter().position(|b| !b" \t\n\r\x0b\x0c".contains(b)).unwrap_or(rest.len());
        &rest[j..]
    };
    if head.starts_with(b"<") {
        return DocKind::Xml;
    }
    let sample = &data[..data.len().min(4096)];
    if std::str::from_utf8(sample).is_ok()
        && !data.is_empty()
        && sample.iter().all(|&b| !(b < 32 && !matches!(b, 9 | 10 | 13)) || b >= 9)
    {
        return DocKind::Text;
    }
    DocKind::Binary
}

/// One `PArray<PUInt8>` blob inside a cluster. Methods take the cluster/model it came from.
#[derive(Debug, Clone)]
pub struct EmbeddedDocument {
    /// Index into `ArrayModel::slots`.
    pub slot: usize,
    pub class_name: String,
    pub name: String,
}

impl EmbeddedDocument {
    pub fn data<'a>(&self, model: &'a ArrayModel) -> &'a [u8] {
        &model.slots[self.slot].data
    }

    pub fn kind(&self, model: &ArrayModel) -> DocKind {
        kind_of(self.data(model))
    }

    pub fn object_index(&self, model: &ArrayModel) -> usize {
        model.slots[self.slot].object_index
    }

    pub fn editable(&self, cluster: &Cluster, model: &ArrayModel) -> bool {
        model.is_editable(cluster, self.slot)
    }

    /// `name or ClassName #i`.
    pub fn title(&self, model: &ArrayModel) -> String {
        if self.name.is_empty() { format!("{} #{}", self.class_name, self.object_index(model)) } else { self.name.clone() }
    }

    pub fn label(&self, model: &ArrayModel) -> String {
        format!(
            "{}  [{}, {}, {} bytes]",
            self.title(model),
            self.class_name,
            self.kind(model).name(),
            crate::util::thousands(self.data(model).len() as u64)
        )
    }

    pub fn text(&self, model: &ArrayModel) -> String {
        let data = self.data(model);
        let data = data.strip_prefix(UTF8_BOM.as_slice()).unwrap_or(data);
        String::from_utf8_lossy(data).into_owned()
    }

    pub fn set_text(&self, cluster: &mut Cluster, model: &mut ArrayModel, text: &str) -> Result<()> {
        let mut payload = Vec::with_capacity(text.len() + 3);
        if self.data(model).starts_with(UTF8_BOM) {
            payload.extend_from_slice(UTF8_BOM);
        }
        payload.extend_from_slice(text.as_bytes());
        self.set_data(cluster, model, payload)
    }

    pub fn set_data(&self, cluster: &mut Cluster, model: &mut ArrayModel, data: Vec<u8>) -> Result<()> {
        model.set_data(cluster, self.slot, data)
    }
}

pub fn find_documents(cluster: &Cluster, model: &ArrayModel) -> Vec<EmbeddedDocument> {
    model
        .slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.explicit_size && s.container_type == "PArray<PUInt8>")
        .map(|(i, s)| EmbeddedDocument {
            slot: i,
            class_name: cluster.instance_lists[s.list_index].class_name.clone(),
            name: object_name(model, i),
        })
        .collect()
}

/// Find a sibling string member (mLayoutName, mFontName...) for a nicer label.
fn object_name(model: &ArrayModel, slot: usize) -> String {
    let s = &model.slots[slot];
    model
        .slots
        .iter()
        .find(|o| {
            o.list_index == s.list_index
                && o.object_index == s.object_index
                && o.is_string()
                && o.member_path.split('.').next().unwrap_or("").to_lowercase().ends_with("name")
        })
        .map(|o| o.text())
        .unwrap_or_default()
}

/// A cluster parsed together with its array model and documents: what the CLI and GUI open.
#[derive(Debug, Clone)]
pub struct Package {
    pub cluster: Cluster,
    pub model: Option<ArrayModel>,
    pub docs: Vec<EmbeddedDocument>,
}

impl Package {
    pub fn parse(data: &[u8]) -> Result<Package> {
        Ok(Package::from_cluster(Cluster::parse(data)?))
    }

    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Package> {
        Ok(Package::from_cluster(Cluster::load(path)?))
    }

    pub fn from_cluster(cluster: Cluster) -> Package {
        let model = ArrayModel::try_parse(&cluster);
        let docs = model.as_ref().map(|m| find_documents(&cluster, m)).unwrap_or_default();
        Package { cluster, model, docs }
    }

    pub fn model(&self) -> &ArrayModel {
        self.model.as_ref().expect("documents imply a decoded array model")
    }

    pub fn doc_data(&self, i: usize) -> &[u8] {
        self.docs[i].data(self.model())
    }

    pub fn doc_kind(&self, i: usize) -> DocKind {
        self.docs[i].kind(self.model())
    }

    pub fn doc_text(&self, i: usize) -> String {
        self.docs[i].text(self.model())
    }

    pub fn doc_label(&self, i: usize) -> String {
        self.docs[i].label(self.model())
    }

    pub fn doc_editable(&self, i: usize) -> bool {
        self.docs[i].editable(&self.cluster, self.model())
    }

    pub fn set_doc_text(&mut self, i: usize, text: &str) -> Result<()> {
        let doc = self.docs[i].clone();
        let model = self.model.as_mut().expect("model");
        doc.set_text(&mut self.cluster, model, text)
    }

    pub fn set_doc_data(&mut self, i: usize, data: Vec<u8>) -> Result<()> {
        let doc = self.docs[i].clone();
        let model = self.model.as_mut().expect("model");
        doc.set_data(&mut self.cluster, model, data)
    }

    pub fn to_bytes(&mut self) -> Result<Vec<u8>> {
        self.cluster.to_bytes()
    }
}
