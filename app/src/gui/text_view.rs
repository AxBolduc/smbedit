//! Editors for embedded documents: XML/text in a code editor, binary blobs as a hex dump.

use rune::{El, FileDialogOptions, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, CodeEditor, CodeView, Kit, TextInput};
use smbedit_core::assets::documents::{DocKind, Package};
use smbedit_core::assets::xml;
use smbedit_core::util::{hexdump, thousands};

use super::editor::AssetEditor;
use super::modal::Modal;
use super::{State, actions};

const HEX_PREVIEW: usize = 16 * 2048;

/// Cap for the editors' internal scroll viewport. rune-kit only scrolls vertically when a height
/// or max height is set; with a cap this large the viewport shrinks to whatever the tab gives it.
const FILL_MAX_H: f32 = 1.0e6;

pub const TEXT_FILTER: &[&str] = &["xml", "txt", "layout", "imageset", "font", "scheme", "looknfeel"];

pub struct TextDoc {
    pub doc: usize,
    pub title: String,
    pub name: String,
    pub kind: DocKind,
    pub edit: TextEdit,
    /// The text as last loaded/saved (LF line endings), to detect changes.
    pub original: String,
    /// The document used CRLF line endings; they are restored on save.
    pub crlf: bool,
    pub editable: bool,
    pub find: TextEdit,
}

impl TextDoc {
    pub fn new(pkg: &Package, doc: usize, title: String) -> TextDoc {
        let raw = pkg.doc_text(doc);
        let crlf = raw.contains("\r\n");
        let text = if crlf { raw.replace("\r\n", "\n") } else { raw };
        let d = &pkg.docs[doc];
        TextDoc {
            doc,
            title,
            name: if d.name.is_empty() { d.class_name.clone() } else { d.name.clone() },
            kind: pkg.doc_kind(doc),
            edit: TextEdit::new(text.clone()),
            original: text,
            crlf,
            editable: pkg.doc_editable(doc),
            find: TextEdit::new(""),
        }
    }

    pub fn dirty(&self) -> bool {
        self.edit.text != self.original
    }

    /// Editor content with the document's original line endings.
    pub fn plain_text(&self) -> String {
        if self.crlf { self.edit.text.replace('\n', "\r\n") } else { self.edit.text.clone() }
    }

    /// Select the next match of the find box after the caret, wrapping around.
    pub fn find_next(&mut self) -> bool {
        let needle = self.find.text.to_lowercase();
        if needle.is_empty() {
            return false;
        }
        // Lower-casing can change byte lengths for some scripts; match on the original when it doesn't.
        let hay = self.edit.text.to_lowercase();
        if hay.len() != self.edit.text.len() {
            return false;
        }
        let from = self.edit.anchor.max(self.edit.focus).min(hay.len());
        let hit = hay[from..].find(&needle).map(|i| i + from).or_else(|| hay.find(&needle));
        match hit {
            Some(start) => {
                self.edit.set_selection(start, start + needle.len());
                true
            }
            None => false,
        }
    }

    /// Byte offset of the start of 1-based `line`.
    pub fn line_start(&self, line: usize) -> usize {
        if line <= 1 {
            return 0;
        }
        self.edit.text.match_indices('\n').nth(line - 2).map(|(i, _)| i + 1).unwrap_or(self.edit.text.len())
    }
}

pub struct BinDoc {
    pub doc: usize,
    pub title: String,
    pub name: String,
    pub len: usize,
    pub preview: String,
    pub editable: bool,
    pub dirty: bool,
}

impl BinDoc {
    pub fn new(pkg: &Package, doc: usize, title: String) -> BinDoc {
        let d = &pkg.docs[doc];
        let mut b = BinDoc {
            doc,
            title,
            name: if d.name.is_empty() { d.class_name.clone() } else { d.name.clone() },
            len: 0,
            preview: String::new(),
            editable: pkg.doc_editable(doc),
            dirty: false,
        };
        b.refresh(pkg);
        b
    }

    pub fn refresh(&mut self, pkg: &Package) {
        let data = pkg.doc_data(self.doc);
        self.len = data.len();
        self.preview = hexdump(&data[..data.len().min(HEX_PREVIEW)], 0);
        if data.len() > HEX_PREVIEW {
            self.preview.push_str("\n…");
        }
    }
}

fn text_doc(s: &mut State, i: usize) -> &mut TextDoc {
    &mut s.ed().texts[i]
}

fn file_stem(name: &str, fallback: &str) -> String {
    let short = name.replace('\\', "/").rsplit('/').next().unwrap_or("").to_string();
    if short.is_empty() { fallback.to_string() } else { short }
}

pub fn check_xml(s: &mut State, i: usize) {
    let t = text_doc(s, i);
    match xml::check(&t.edit.text) {
        Some(p) => {
            let at = t.line_start(p.line);
            t.edit.set_caret(at);
            s.modal = Some(Modal::error("XML problem", format!("{} (line {})", p.message, p.line)));
        }
        None => s.modal = Some(Modal::info("XML", "The XML is well-formed.")),
    }
}

fn export_text(s: &mut State, tx: &mut Tx, i: usize) {
    let t = &s.ed().texts[i];
    let ext = if t.kind == DocKind::Xml { "xml" } else { "txt" };
    let name = format!("{}.{ext}", file_stem(&t.name, "document"));
    let opts = FileDialogOptions { title: "Export".into(), file_name: Some(name), ..Default::default() };
    tx.save_file(opts, move |s: &mut State, res, _tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            let body = s.ed().texts[i].plain_text();
            match std::fs::write(&path, body.as_bytes()) {
                Ok(()) => s.status = format!("Exported {}", path.display()),
                Err(e) => s.modal = Some(Modal::error("Export failed", e)),
            }
        }
    });
}

fn import_text(_s: &mut State, tx: &mut Tx, i: usize) {
    let opts = FileDialogOptions { title: "Import".into(), ..Default::default() }
        .filter("XML / text", TEXT_FILTER)
        .filter("All files", &["*"]);
    tx.open_file(opts, move |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                s.modal = Some(Modal::error("Import failed", e));
                return;
            }
        };
        let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        match std::str::from_utf8(body) {
            Ok(t) => {
                let normalized = t.replace("\r\n", "\n");
                // Undoable, like typing it.
                text_doc(s, i).edit.replace_text_recorded(normalized);
                actions::sync_title(s, tx);
            }
            Err(e) => s.modal = Some(Modal::error("Import failed", format!("The file is not UTF-8 text: {e}"))),
        }
    });
}

pub fn text_view(t: &TextDoc, i: usize, k: &Kit) -> El {
    let xml = t.kind == DocKind::Xml;
    let mut head = row()
        .key("text-head")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(format!("{} — {}", t.name, t.kind.name().to_uppercase())).font(k.ty.ui_medium).color(k.c.text_base).truncate().shrink());
    if !t.editable {
        head = head.child(
            text("(read-only: this file's layout can't be rewritten safely yet)").font(k.ty.ui).color(k.c.warning.fg).truncate().shrink(),
        );
    }
    head = head.child(rune::el().grow(1.0)).child(
        TextInput::new(&t.find)
            .placeholder("Find…  (Enter = next)")
            .width(Some(220.0))
            .on_edit(move |s: &mut State| &mut text_doc(s, i).find)
            .on_submit(move |s: &mut State, _tx: &mut Tx| {
                if !text_doc(s, i).find_next() {
                    s.status = "Not found".into();
                }
            })
            .build(k)
            .key(format!("find-{i}")),
    );
    if xml {
        head = head.child(Button::new("Check XML").variant(ButtonVariant::Outline).on_press(move |s: &mut State| check_xml(s, i)).build(k).key("btn-check-xml"));
    }
    head = head.child(
        Button::new("Export…").variant(ButtonVariant::Outline).on_press_tx(move |s: &mut State, tx: &mut Tx| export_text(s, tx, i)).build(k).key("btn-export-text"),
    );
    if t.editable {
        head = head.child(
            Button::new("Import…").variant(ButtonVariant::Outline).on_press_tx(move |s: &mut State, tx: &mut Tx| import_text(s, tx, i)).build(k).key("btn-import-text"),
        );
    }
    let mut ed = CodeEditor::new(&t.edit).line_numbers(true).wrap(false).read_only(!t.editable).scroll_bar(true).max_height(FILL_MAX_H).label(t.title.clone());
    if xml {
        ed = ed.language("xml");
    }
    if t.editable {
        ed = ed
            .on_edit(move |s: &mut State| &mut text_doc(s, i).edit)
            .on_change(|s: &mut State, tx: &mut Tx| actions::sync_title(s, tx));
    }
    col()
        .key(format!("text-view-{i}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(8.0)
        .child(head)
        .child(ed.build(k).key(format!("text-editor-{i}")).grow(1.0).shrink().min_h(0.0).w_full())
}

fn export_binary(s: &mut State, tx: &mut Tx, i: usize) {
    let name = format!("{}.bin", file_stem(&s.ed().binaries[i].name, "data"));
    let opts = FileDialogOptions { title: "Export".into(), file_name: Some(name), ..Default::default() };
    tx.save_file(opts, move |s: &mut State, res, _tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            let ed = s.ed();
            let doc = ed.binaries[i].doc;
            let data = ed.package.as_ref().expect("package").doc_data(doc).to_vec();
            match std::fs::write(&path, data) {
                Ok(()) => s.status = format!("Exported {}", path.display()),
                Err(e) => s.modal = Some(Modal::error("Export failed", e)),
            }
        }
    });
}

fn import_binary(_s: &mut State, tx: &mut Tx, i: usize) {
    let opts = FileDialogOptions { title: "Import binary data".into(), ..Default::default() };
    tx.open_file(opts, move |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let result = std::fs::read(&path).map_err(smbedit_core::Error::from).and_then(|data| {
            let ed = s.ed();
            let doc = ed.binaries[i].doc;
            let pkg = ed.package.as_mut().expect("package");
            pkg.set_doc_data(doc, data)?;
            ed.binaries[i].refresh(pkg);
            ed.binaries[i].dirty = true;
            Ok(())
        });
        match result {
            Ok(()) => {
                s.ed().rebuild_structure();
                actions::sync_title(s, tx);
            }
            Err(e) => s.modal = Some(Modal::error("Import failed", e)),
        }
    });
}

pub fn binary_view(b: &BinDoc, i: usize, _ed: &AssetEditor, k: &Kit) -> El {
    binary_view_el(b, i, k)
}

fn binary_view_el(b: &BinDoc, i: usize, k: &Kit) -> El {
    let mut head = row()
        .key("bin-head")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(format!("{} — binary, {} bytes", b.name, thousands(b.len as u64))).font(k.ty.ui_medium).color(k.c.text_base).truncate().shrink())
        .child(rune::el().grow(1.0))
        .child(Button::new("Export…").variant(ButtonVariant::Outline).on_press_tx(move |s: &mut State, tx: &mut Tx| export_binary(s, tx, i)).build(k).key("btn-export-bin"));
    if b.editable {
        head = head.child(
            Button::new("Import…").variant(ButtonVariant::Outline).on_press_tx(move |s: &mut State, tx: &mut Tx| import_binary(s, tx, i)).build(k).key("btn-import-bin"),
        );
    }
    col()
        .key(format!("bin-view-{i}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(8.0)
        .child(head)
        .child(
            CodeView::new(&b.preview)
                .scroll_bar(true)
                .max_height(FILL_MAX_H)
                .build(k)
                .key(format!("bin-hex-{i}"))
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .w_full(),
        )
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime, TextEdit, col};
    use rune_kit::Kit;
    use smbedit_core::assets::documents::DocKind;

    use super::super::State;
    use super::{BinDoc, TextDoc, binary_view_el, text_view};

    const WIN_H: f32 = 400.0;

    fn long_text() -> String {
        (0..500).map(|n| format!("<Image Name=\"line{n}\" />\n")).collect()
    }

    fn long_doc() -> TextDoc {
        let text = long_text();
        TextDoc {
            doc: 0,
            title: "t".into(),
            name: "t".into(),
            kind: DocKind::Xml,
            edit: TextEdit::new(text.clone()),
            original: text,
            crlf: false,
            // Read-only skips the edit lens, which needs a real open file; the layout is the same.
            editable: false,
            find: TextEdit::new(""),
        }
    }

    thread_local! {
        static DOC: TextDoc = long_doc();
    }

    /// The editor must fit the tab and scroll internally, not grow to its content and get clipped.
    #[test]
    fn long_text_scrolls_inside_the_tab() {
        let mut rt = Runtime::new(
            State::blank(),
            |_: &State, _| DOC.with(|t| col().w(600.0).h(WIN_H).child(text_view(t, 0, &Kit::neutral(false)))),
            (600.0, WIN_H),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (r, _) = rt.presented("scroll").expect("editor has a vertical scroll viewport");
        assert!(r[1] + r[3] <= WIN_H + 0.5, "editor overflows the tab: {r:?}");
        assert!(r[3] > 100.0, "editor collapsed: {r:?}");
    }

    #[test]
    fn long_hex_scrolls_inside_the_tab() {
        let b = BinDoc { doc: 0, title: "b".into(), name: "b".into(), len: 0, preview: long_text(), editable: false, dirty: false };
        let mut rt = Runtime::new(
            b,
            |b: &BinDoc, _| col().w(600.0).h(WIN_H).child(binary_view_el(b, 0, &Kit::neutral(false))),
            (600.0, WIN_H),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let (r, _) = rt.presented("scroll").expect("hex view has a vertical scroll viewport");
        assert!(r[1] + r[3] <= WIN_H + 0.5, "hex view overflows the tab: {r:?}");
        assert!(r[3] > 100.0, "hex view collapsed: {r:?}");
    }
}
