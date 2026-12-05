//! The asset browser: a searchable, collapsible category tree of the game's files.

use std::borrow::Cow;
use std::collections::HashSet;

use rune::{Align, El, TextEdit, Tx, col, text};
use rune_kit::{Cell, Kit, Table, TableColumn, TableRowNesting, TableState, TextInput};
use smbedit_core::game::AssetEntry;
use smbedit_core::util::human_size;

use super::{State, actions};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Category { name: &'static str, count: usize, open: bool },
    /// Index into `State::entries`.
    Entry(usize),
}

pub struct Browser {
    pub search: TextEdit,
    /// Categories the user has expanded (ignored while searching: everything matching is shown).
    pub expanded: HashSet<&'static str>,
    pub rows: Vec<Row>,
    pub table: TableState,
}

impl Default for Browser {
    fn default() -> Self {
        Browser {
            search: TextEdit::new(""),
            expanded: HashSet::from(["Database"]),
            rows: Vec::new(),
            table: TableState::new().key("assets"),
        }
    }
}

impl Browser {
    /// Expand `rel`'s category and select it.
    pub fn reveal(&mut self, entries: &[AssetEntry], rel: &str) {
        if let Some(e) = entries.iter().find(|e| e.rel == rel) {
            self.expanded.insert(e.category);
            self.rows = rows_for(entries, &self.search.text, &self.expanded);
            self.table.select(rel.to_string());
        }
    }
}

/// Visible rows: categories in scan order, each followed by its matching files when open.
pub fn rows_for(entries: &[AssetEntry], search: &str, expanded: &HashSet<&'static str>) -> Vec<Row> {
    let needle = search.trim().to_lowercase();
    let searching = !needle.is_empty();
    let mut order: Vec<&'static str> = Vec::new();
    for e in entries {
        if !order.contains(&e.category) {
            order.push(e.category);
        }
    }
    let mut rows = Vec::new();
    for cat in order {
        let matching: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.category == cat && (!searching || e.rel.to_lowercase().contains(&needle)))
            .map(|(i, _)| i)
            .collect();
        if matching.is_empty() {
            continue;
        }
        let open = searching || expanded.contains(cat);
        rows.push(Row::Category { name: cat, count: matching.len(), open });
        if open {
            rows.extend(matching.into_iter().map(Row::Entry));
        }
    }
    rows
}

pub fn refresh(s: &mut State) {
    s.browser.rows = rows_for(&s.entries, &s.browser.search.text, &s.browser.expanded);
}

fn row_id<'a>(s: &'a State, i: usize) -> Cow<'a, str> {
    match &s.browser.rows[i] {
        Row::Category { name, .. } => Cow::Owned(format!("cat:{name}")),
        Row::Entry(e) => Cow::Borrowed(s.entries[*e].rel.as_str()),
    }
}

fn cell(s: &State, i: usize, col: &str, k: &Kit) -> Cell {
    match (&s.browser.rows[i], col) {
        (Row::Category { name, .. }, "name") => Cell::el(text(*name).font(k.ty.ui_medium).color(k.c.text_base).truncate()),
        (Row::Category { count, .. }, _) => Cell::text(count.to_string()).muted(),
        (Row::Entry(e), "name") => {
            let entry = &s.entries[*e];
            let modified = s.modified.contains(&entry.rel);
            let label = if modified { format!("● {}", entry.display_name()) } else { entry.display_name() };
            let help = if modified { format!("{}\n(modified — original backed up)", entry.rel) } else { entry.rel.clone() };
            let t = text(label)
                .font(if modified { k.ty.ui_medium } else { k.ty.ui })
                .color(if modified { k.c.warning.fg } else { k.c.text_base })
                .truncate();
            Cell::el(t.help(help))
        }
        (Row::Entry(e), _) => Cell::text(human_size(s.entries[*e].size)).muted(),
    }
}

pub fn view(s: &State, k: &Kit, _layer: &mut Vec<El>) -> El {
    let search = TextInput::new(&s.browser.search)
        .placeholder("Search assets…")
        .clear_button()
        .on_edit(|s: &mut State| &mut s.browser.search)
        .on_change(|s: &mut State, _tx: &mut Tx| refresh(s))
        .build(k)
        .key("asset-search");

    let k2 = k.clone();
    let table = Table::new(
        |s: &State| &s.browser.table,
        |s: &mut State| &mut s.browser.table,
        |s: &State| s.browser.rows.len(),
        row_id,
    )
    .column(TableColumn::new("name", "Asset").flex(1.0).min(160.0))
    .column(TableColumn::new("size", "Size").width(84.0).align(Align::End))
    .cell(move |s, i, col| cell(s, i, col, &k2))
    .row_nesting(|s: &State, i| match &s.browser.rows[i] {
        Row::Category { open, .. } => TableRowNesting::branch(0, *open),
        Row::Entry(_) => TableRowNesting::leaf(1),
    })
    .on_toggle(|s: &mut State, id: &str, open: bool, _tx: &mut Tx| {
        if let Some(name) = id.strip_prefix("cat:") {
            if let Some(cat) = s.entries.iter().map(|e| e.category).find(|c| *c == name) {
                if open {
                    s.browser.expanded.insert(cat);
                } else {
                    s.browser.expanded.remove(cat);
                }
                refresh(s);
            }
        }
    })
    .on_select(|s: &mut State, id: &str, tx: &mut Tx| {
        if id.starts_with("cat:") {
            return;
        }
        if let Some(path) = s.entries.iter().find(|e| e.rel == id).map(|e| e.path.clone()) {
            actions::request_open(s, tx, path);
        }
    })
    .scroll_bar(true)
    .name("Assets")
    .build(s, k)
    .key("asset-table")
    .grow(1.0)
    .min_h(0.0);

    let mut c = col().key("browser").w_full().h_full().min_h(0.0).padding(6.0).gap(6.0).fill(k.c.bg_base).child(search);
    if s.game.is_none() {
        c = c.child(
            text("No game folder is open. Use File → Open game folder…")
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    c.child(table)
}
