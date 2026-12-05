//! In-window dialogs: messages, confirmations, the unsaved-changes prompt, texture import
//! options and the database row editor.

use std::path::PathBuf;

use image::RgbaImage;
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit, Select, TextInput};
use rusqlite::types::Value;
use smbedit_core::assets::database::{Column, coerce, display_value};
use smbedit_core::assets::dds::Format;

use super::{State, actions};

/// What to do after the unsaved-changes prompt (or a save it triggered) is settled.
#[derive(Debug, Clone)]
pub enum Then {
    Quit,
    Open(PathBuf),
    OpenGame(PathBuf),
}

/// Actions that need a yes/no first.
#[derive(Debug, Clone)]
pub enum Confirmed {
    /// Save despite validation problems, then continue with `Then` if any.
    SaveAnyway(Option<Then>),
    RestoreCurrent,
    RestoreAll,
}

pub struct ImportOptions {
    pub image: RgbaImage,
    pub current: Format,
    pub fmt: Format,
    pub fmt_open: bool,
    pub mips: bool,
    pub keep: bool,
    pub size_differs: bool,
    pub is_imageset: bool,
}

pub struct RowField {
    pub column: Column,
    pub edit: TextEdit,
    pub original: String,
    /// Blobs are shown but cannot be typed in.
    pub editable: bool,
}

pub struct RowEditor {
    /// Index into the open table's rows.
    pub row: usize,
    pub rowid: i64,
    pub fields: Vec<RowField>,
    pub error: Option<String>,
}

pub enum Modal {
    Message { title: String, body: String, warning: bool },
    Confirm { title: String, body: String, confirm: String, action: Confirmed },
    Unsaved { file: String, then: Then },
    Import(Box<ImportOptions>),
    Row(RowEditor),
}

impl Modal {
    pub fn info(title: impl Into<String>, body: impl Into<String>) -> Modal {
        Modal::Message { title: title.into(), body: body.into(), warning: false }
    }

    pub fn error(title: impl Into<String>, body: impl std::fmt::Display) -> Modal {
        Modal::Message { title: title.into(), body: body.to_string(), warning: true }
    }

    pub fn confirm(title: impl Into<String>, body: impl Into<String>, confirm: impl Into<String>, action: Confirmed) -> Modal {
        Modal::Confirm { title: title.into(), body: body.into(), confirm: confirm.into(), action }
    }

    pub fn unsaved(s: &State, then: Then) -> Modal {
        let file = s.editor.as_ref().map(|e| e.file_name()).unwrap_or_default();
        Modal::Unsaved { file, then }
    }

    pub fn row_editor(row: usize, columns: &[Column], values: &[Value]) -> Modal {
        let rowid = match values.first() {
            Some(Value::Integer(i)) => *i,
            _ => 0,
        };
        let fields = columns
            .iter()
            .zip(values.iter().skip(1))
            .map(|(c, v)| {
                let shown = match v {
                    Value::Null => "NULL".to_string(),
                    other => display_value(other),
                };
                RowField {
                    column: c.clone(),
                    edit: TextEdit::new(shown.clone()),
                    original: shown,
                    editable: !matches!(v, Value::Blob(_)),
                }
            })
            .collect();
        Modal::Row(RowEditor { row, rowid, fields, error: None })
    }
}

fn close(s: &mut State) {
    s.modal = None;
}

fn import_mut(s: &mut State) -> &mut ImportOptions {
    match &mut s.modal {
        Some(Modal::Import(o)) => o,
        _ => unreachable!("import options are open"),
    }
}

fn row_mut(s: &mut State) -> &mut RowEditor {
    match &mut s.modal {
        Some(Modal::Row(r)) => r,
        _ => unreachable!("row editor is open"),
    }
}

fn footer(buttons: Vec<El>) -> El {
    row().gap(8.0).w_full().justify_end().children(buttons)
}

fn body_text(k: &Kit, t: &str) -> El {
    text(t.to_string()).font(k.ty.ui).color(k.c.text_base).wrap().selectable(true)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(modal) = &s.modal else { return };
    match modal {
        Modal::Message { title, body, warning } => {
            let mut b = col().gap(8.0).w_full();
            if *warning {
                b = b.child(text("⚠").font(k.ty.body_medium).color(k.c.warning.icon));
            }
            b = b.child(body_text(k, body));
            Dialog::new("dlg-message", title.clone())
                .open(true)
        .fit()
                .width(520.0)
                .child(b.padding(16.0).scroll(rune::ScrollSpec { stick_bottom: false }).max_h_opt(420.0))
                .footer(footer(vec![Button::new("OK").variant(ButtonVariant::Submit).on_press(close).build(k).key("dlg-ok")]))
                .on_close(close)
                .build(k, layer);
        }
        Modal::Confirm { title, body, confirm, action } => {
            let action = action.clone();
            let danger = matches!(action, Confirmed::SaveAnyway(_));
            let go = Button::new(confirm.clone())
                .variant(if danger { ButtonVariant::Warning } else { ButtonVariant::Submit })
                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    s.modal = None;
                    actions::confirmed(s, tx, action.clone());
                })
                .build(k)
                .key("dlg-confirm");
            Dialog::new("dlg-confirm", title.clone())
                .open(true)
        .fit()
                .width(520.0)
                .child(body_text(k, body).padding(16.0))
                .footer(footer(vec![Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close).build(k).key("dlg-cancel"), go]))
                .on_close(close)
                .build(k, layer);
        }
        Modal::Unsaved { file, then } => {
            let (t1, t2) = (then.clone(), then.clone());
            let save = Button::new("Save")
                .variant(ButtonVariant::Submit)
                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    s.modal = None;
                    actions::request_save(s, tx, Some(t1.clone()));
                })
                .build(k)
                .key("dlg-save");
            let discard = Button::new("Discard")
                .variant(ButtonVariant::Danger)
                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                    s.modal = None;
                    s.editor = None;
                    actions::run_then(s, tx, t2.clone());
                })
                .build(k)
                .key("dlg-discard");
            let cancel = Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close).build(k).key("dlg-cancel");
            Dialog::new("dlg-unsaved", "Unsaved changes")
                .open(true)
        .fit()
                .width(440.0)
                .child(body_text(k, &format!("Save changes to {file}?")).padding(16.0))
                .footer(footer(vec![cancel, discard, save]))
                .on_close(close)
                .build(k, layer);
        }
        Modal::Import(o) => import_dialog(o, k, layer),
        Modal::Row(r) => row_dialog(s, r, k, layer),
    }
}

fn import_dialog(o: &ImportOptions, k: &Kit, layer: &mut Vec<El>) {
    let label = |f: Format| format!("{}{}", f.description(), if f == o.current { "  (current)" } else { "" });
    let labels: Vec<String> = Format::ALL.iter().map(|f| label(*f)).collect();
    let current = label(o.fmt);
    let select = Select::new("import-format", &labels)
        .current(Some(current.as_str()))
        .open(o.fmt_open)
        .fill()
        .label("Pixel format")
        .on_toggle(|s: &mut State| {
            let o = import_mut(s);
            o.fmt_open = !o.fmt_open;
        })
        .on_close(|s: &mut State| import_mut(s).fmt_open = false)
        .on_choose(move |s: &mut State, choice: &str, _tx: &mut Tx| {
            let o = import_mut(s);
            if let Some(f) = Format::ALL.iter().copied().find(|f| label_of(*f, o.current) == choice) {
                o.fmt = f;
            }
            o.fmt_open = false;
        })
        .build(k, layer);
    let mut body = col()
        .gap(12.0)
        .w_full()
        .child(
            text(format!("Source image: {}×{}", o.image.width(), o.image.height()))
                .font(k.ty.ui)
                .color(k.c.text_muted),
        )
        .child(col().gap(4.0).w_full().child(text("Pixel format").font(k.ty.ui_medium).color(k.c.text_base)).child(select))
        .child(Checkbox::new(o.mips).label("Generate mipmaps").on_toggle(|s: &mut State| {
            let o = import_mut(s);
            o.mips = !o.mips;
        }).build(k).key("import-mips"));
    let mut keep = Checkbox::new(o.keep).label("Resize to the original dimensions");
    if o.size_differs {
        keep = keep.on_toggle(|s: &mut State| {
            let o = import_mut(s);
            o.keep = !o.keep;
        });
    }
    body = body.child(keep.build(k).key("import-keep").opacity(if o.size_differs { 1.0 } else { 0.5 }));
    if o.is_imageset && o.size_differs {
        body = body.child(
            text("This is an imageset: its XML addresses sub-images by pixel position, so keeping the original size is strongly recommended.")
                .font(k.ty.ui)
                .color(k.c.warning.fg)
                .wrap(),
        );
    }
    let ok = Button::new("OK")
        .variant(ButtonVariant::Submit)
        .on_press_tx(|s: &mut State, tx: &mut Tx| {
            if let Some(Modal::Import(o)) = s.modal.take() {
                super::texture_view::apply_import(s, tx, *o);
            }
        })
        .build(k)
        .key("import-ok");
    Dialog::new("dlg-import", "Import options")
        .open(true)
        .fit()
        .width(480.0)
        .child(body.padding(16.0))
        .footer(footer(vec![Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close).build(k).key("import-cancel"), ok]))
        .on_close(close)
        .build(k, layer);
}

fn label_of(f: Format, current: Format) -> String {
    format!("{}{}", f.description(), if f == current { "  (current)" } else { "" })
}

fn row_dialog(s: &State, r: &RowEditor, k: &Kit, layer: &mut Vec<El>) {
    let table = s
        .editor
        .as_ref()
        .and_then(|e| e.db.as_ref())
        .map(|d| d.table_name().to_string())
        .unwrap_or_default();
    let mut list = col().gap(6.0).w_full();
    for (j, f) in r.fields.iter().enumerate() {
        let name = format!("{}{}", f.column.name, if f.column.pk { "  (primary key)" } else { "" });
        let decl = if f.column.decl.is_empty() { "any".to_string() } else { f.column.decl.clone() };
        let changed = f.edit.text != f.original;
        let input = TextInput::new(&f.edit)
            .read_only(!f.editable)
            .on_edit(move |s: &mut State| &mut row_mut(s).fields[j].edit)
            .on_submit(|s: &mut State, tx: &mut Tx| apply_row(s, tx))
            .build(k)
            .key(format!("row-field-{j}"))
            .grow(1.0);
        list = list.child(
            row()
                .gap(8.0)
                .w_full()
                .center_y()
                .child(
                    col()
                        .w(200.0)
                        .child(text(name).font(if changed { k.ty.ui_medium } else { k.ty.ui }).color(k.c.text_base).truncate())
                        .child(text(decl).font(k.ty.text_xsmall).color(k.c.text_faint).truncate()),
                )
                .child(input),
        );
    }
    let mut body = col().gap(10.0).w_full().child(
        text("Type NULL for an empty value. Changes are written to the working copy; use Save to write the game file.")
            .font(k.ty.text_small)
            .color(k.c.text_muted)
            .wrap(),
    );
    if let Some(err) = &r.error {
        body = body.child(text(format!("SQLite refused the change: {err}")).font(k.ty.ui).color(k.c.danger.fg).wrap());
    }
    body = body.child(list.scroll(rune::ScrollSpec { stick_bottom: false }).max_h_opt(460.0));
    let apply = Button::new("Apply").variant(ButtonVariant::Submit).on_press_tx(apply_row).build(k).key("row-apply");
    Dialog::new("dlg-row", format!("Edit row {} of {table}", r.rowid))
        .open(true)
        .fit()
        .width(620.0)
        .child(body.padding(16.0))
        .footer(footer(vec![Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close).build(k).key("row-cancel"), apply]))
        .on_close(close)
        .build(k, layer);
}

/// Write the row editor's changed fields to the database.
pub fn apply_row(s: &mut State, _tx: &mut Tx) {
    let Some(Modal::Row(r)) = &s.modal else { return };
    let changes: Vec<(usize, Value)> = r
        .fields
        .iter()
        .enumerate()
        .filter(|(_, f)| f.editable && f.edit.text != f.original)
        .map(|(j, f)| (j, coerce(&f.edit.text, &f.column.decl)))
        .collect();
    let (row, rowid) = (r.row, r.rowid);
    if changes.is_empty() {
        s.modal = None;
        return;
    }
    let Some(db) = s.editor.as_mut().and_then(|e| e.db.as_mut()) else { return };
    match db.update_row(row, rowid, &changes) {
        Ok(()) => s.modal = None,
        Err(e) => row_mut(s).error = Some(e.to_string()),
    }
}

/// `El::max_h` is not universal on scroll containers; keep the call sites readable.
trait MaxH {
    fn max_h_opt(self, h: f32) -> Self;
}

impl MaxH for El {
    fn max_h_opt(self, h: f32) -> El {
        self.max_h(h)
    }
}
