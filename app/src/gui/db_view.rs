//! Spreadsheet-style editor for the game's SQLite database, with an SQL console.

use std::borrow::Cow;
use std::cmp::Ordering;

use rune::{Align, El, FileDialogOptions, TextEdit, Tx, col, row, text};
use rune_kit::{
    Button, ButtonVariant, Cell, CodeEditor, Kit, SegmentedControl, SortDir, SplitPane, Table, TableColumn, TableState, TextInput,
};
use rusqlite::types::Value;
use smbedit_core::Result;
use smbedit_core::assets::database::{Column, GameDatabase, SqlOutcome, display_value};
use smbedit_core::util::{natural_cmp, thousands};

use super::modal::Modal;
use super::{State, actions};

pub struct SqlResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub struct DbView {
    pub db: GameDatabase,
    pub dirty: bool,
    /// (name, row count)
    pub tables: Vec<(String, i64)>,
    pub current: usize,
    pub columns: Vec<Column>,
    /// rowid first, then one value per column.
    pub rows: Vec<Vec<Value>>,
    /// Visible rows (indices into `rows`) after filtering and sorting.
    pub order: Vec<usize>,
    pub filter: TextEdit,
    pub grid: TableState,
    pub table_list: TableState,
    /// 0 = browse/edit, 1 = SQL console.
    pub mode: usize,
    pub sql: TextEdit,
    pub sql_message: String,
    pub sql_error: bool,
    pub result: Option<SqlResult>,
    pub result_grid: TableState,
    pub split: f32,
}

impl DbView {
    pub fn new(db: GameDatabase) -> Result<DbView> {
        let names = db.tables()?;
        let tables = names.into_iter().map(|t| {
            let n = db.row_count(&t).unwrap_or(0);
            (t, n)
        });
        let tables: Vec<(String, i64)> = tables.collect();
        let current = tables.iter().position(|(t, _)| t == "teams").unwrap_or(0);
        let mut v = DbView {
            db,
            dirty: false,
            tables,
            current,
            columns: Vec::new(),
            rows: Vec::new(),
            order: Vec::new(),
            filter: TextEdit::new(""),
            grid: TableState::new().key("db-grid"),
            table_list: TableState::new().key("db-tables"),
            mode: 0,
            sql: TextEdit::new(""),
            sql_message: String::new(),
            sql_error: false,
            result: None,
            result_grid: TableState::new().key("db-result"),
            split: 0.2,
        };
        if let Some((name, _)) = v.tables.get(current) {
            v.table_list.select(name.clone());
        }
        v.load()?;
        Ok(v)
    }

    pub fn table_name(&self) -> &str {
        self.tables.get(self.current).map(|(t, _)| t.as_str()).unwrap_or("")
    }

    /// (Re)load the current table's columns and rows.
    pub fn load(&mut self) -> Result<()> {
        let name = self.table_name().to_string();
        if name.is_empty() {
            self.columns.clear();
            self.rows.clear();
        } else {
            self.columns = self.db.columns(&name)?;
            self.rows = self.db.rows(&name)?;
        }
        self.recompute();
        Ok(())
    }

    pub fn open_table(&mut self, name: &str) -> Result<()> {
        if let Some(i) = self.tables.iter().position(|(t, _)| t == name) {
            if i != self.current {
                self.current = i;
                self.grid = TableState::new().key("db-grid");
                self.load()?;
            }
        }
        Ok(())
    }

    fn refresh_counts(&mut self) {
        for (t, n) in &mut self.tables {
            *n = self.db.row_count(t).unwrap_or(*n);
        }
    }

    /// Apply the filter text and the grid's sort to `order`.
    pub fn recompute(&mut self) {
        let needle = self.filter.text.trim().to_lowercase();
        self.order = (0..self.rows.len())
            .filter(|&i| needle.is_empty() || self.rows[i][1..].iter().any(|v| display_value(v).to_lowercase().contains(&needle)))
            .collect();
        if let Some((col, dir)) = self.grid.sort() {
            if let Some(j) = col.strip_prefix('c').and_then(|j| j.parse::<usize>().ok()) {
                let rows = &self.rows;
                self.order.sort_by(|&a, &b| dir.apply(compare(&rows[a][j + 1], &rows[b][j + 1])));
            }
        }
    }

    /// Write changed fields of one row (from the row editor).
    pub fn update_row(&mut self, row: usize, rowid: i64, changes: &[(usize, Value)]) -> Result<()> {
        let table = self.table_name().to_string();
        for (j, value) in changes {
            self.db.update_cell(&table, rowid, &self.columns[*j].name, value)?;
            self.rows[row][j + 1] = value.clone();
            self.dirty = true;
        }
        self.recompute();
        Ok(())
    }

    pub fn run_sql(&mut self) {
        let sql = self.sql.text.trim().to_string();
        if sql.is_empty() {
            return;
        }
        match self.db.run_sql(&sql) {
            Ok(SqlOutcome::Rows { columns, rows }) => {
                self.sql_message = format!("{} row(s)", thousands(rows.len() as u64));
                self.sql_error = false;
                self.result = Some(SqlResult { columns, rows: rows.iter().map(|r| r.iter().map(display_value).collect()).collect() });
                self.result_grid = TableState::new().key("db-result");
            }
            Ok(SqlOutcome::Changed(n)) => {
                self.sql_message = format!("OK — {n} row(s) changed");
                self.sql_error = false;
                if n > 0 {
                    self.dirty = true;
                    self.refresh_counts();
                    if let Err(e) = self.load() {
                        self.sql_message = format!("OK — {n} row(s) changed (reload failed: {e})");
                    }
                }
            }
            Err(e) => {
                self.sql_message = format!("Error: {e}");
                self.sql_error = true;
            }
        }
    }
}

/// Order cell values: numbers numerically, text naturally, NULLs first.
fn compare(a: &Value, b: &Value) -> Ordering {
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Integer(i) => Some(*i as f64),
            Value::Real(f) => Some(*f),
            _ => None,
        }
    }
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Less,
        (_, Value::Null) => Ordering::Greater,
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            _ => natural_cmp(&display_value(a), &display_value(b)),
        },
    }
}

fn dbv(s: &State) -> &DbView {
    s.editor.as_ref().and_then(|e| e.db.as_ref()).expect("database view")
}

fn dbv_mut(s: &mut State) -> &mut DbView {
    s.ed().db.as_mut().expect("database view")
}

fn column_width(v: &DbView, j: usize) -> f32 {
    let title = v.columns[j].name.chars().count() + if v.columns[j].pk { 6 } else { 0 };
    let sample = v.rows.iter().take(200).map(|r| display_value(&r[j + 1]).chars().count()).max().unwrap_or(0);
    (title.max(sample).min(40) as f32 * 7.5 + 24.0).max(64.0)
}

fn export_db(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions { title: "Export database".into(), file_name: Some("bigfly.sqlite".into()), ..Default::default() }
        .filter("SQLite", &["sqlite", "db"]);
    tx.save_file(opts, |s: &mut State, res, _tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            match dbv(s).db.export_copy(&path) {
                Ok(()) => s.status = format!("Exported {}", path.display()),
                Err(e) => s.modal = Some(Modal::error("Export failed", e)),
            }
        }
    });
}

fn import_db(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions { title: "Import database".into(), ..Default::default() }
        .filter("SQLite", &["sqlite", "db"])
        .filter("All files", &["*"]);
    tx.open_file(opts, |s: &mut State, res, tx: &mut Tx| {
        let Ok(Some(path)) = res else { return };
        let v = dbv_mut(s);
        let result = v.db.import_from(&path).and_then(|()| {
            v.dirty = true;
            v.tables = v.db.tables()?.into_iter().map(|t| (t, 0)).collect();
            v.refresh_counts();
            let keep = v.table_name().to_string();
            v.current = v.tables.iter().position(|(t, _)| *t == keep).unwrap_or(0);
            v.load()
        });
        match result {
            Ok(()) => {
                s.status = format!("Imported {}", path.display());
                actions::sync_title(s, tx);
            }
            Err(e) => s.modal = Some(Modal::error("Import failed", e)),
        }
    });
}

fn tables_panel(s: &State, k: &Kit) -> El {
    let list = Table::new(
        |s: &State| &dbv(s).table_list,
        |s: &mut State| &mut dbv_mut(s).table_list,
        |s: &State| dbv(s).tables.len(),
        |s: &State, i| Cow::Borrowed(dbv(s).tables[i].0.as_str()),
    )
    .column(TableColumn::new("name", "Table").flex(1.0).min(100.0))
    .column(TableColumn::new("rows", "Rows").width(64.0).align(Align::End))
    .cell(|s: &State, i, col| {
        let (name, n) = &dbv(s).tables[i];
        if col == "name" { Cell::text(name.clone()) } else { Cell::text(thousands(*n as u64)).muted() }
    })
    .on_select(|s: &mut State, id: &str, _tx: &mut Tx| {
        if let Err(e) = dbv_mut(s).open_table(id) {
            s.modal = Some(Modal::error("Could not read table", e));
        }
    })
    .scroll_bar(true)
    .name("Tables")
    .build(s, k)
    .key("db-table-list")
    .grow(1.0)
    .min_h(0.0);
    col()
        .key("db-side")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(6.0)
        .child(list)
        .child(Button::new("Export .sqlite…").variant(ButtonVariant::Outline).on_press_tx(export_db).build(k).key("db-export").w_full())
        .child(Button::new("Import .sqlite…").variant(ButtonVariant::Outline).on_press_tx(import_db).build(k).key("db-import").w_full())
}

fn browse(s: &State, v: &DbView, k: &Kit) -> El {
    let filter = TextInput::new(&v.filter)
        .placeholder("Filter rows…")
        .clear_button()
        .on_edit(|s: &mut State| &mut dbv_mut(s).filter)
        .on_change(|s: &mut State, _tx: &mut Tx| dbv_mut(s).recompute())
        .build(k)
        .key("db-filter");
    let mut grid = Table::new(
        |s: &State| &dbv(s).grid,
        |s: &mut State| &mut dbv_mut(s).grid,
        |s: &State| dbv(s).order.len(),
        |s: &State, i| {
            let v = dbv(s);
            Cow::Owned(display_value(&v.rows[v.order[i]][0]))
        },
    );
    for (j, c) in v.columns.iter().enumerate() {
        let title = if c.pk { format!("{} (key)", c.name) } else { c.name.clone() };
        let mut tc = TableColumn::new(format!("c{j}"), title).width(column_width(v, j)).resizable(true).sortable();
        tc = tc.label(format!("{}: {}{}", c.name, if c.decl.is_empty() { "any" } else { &c.decl }, if c.pk { " (primary key)" } else { "" }));
        grid = grid.column(tc);
    }
    let grid = grid
        .cell(|s: &State, i, col| {
            let v = dbv(s);
            let j: usize = col[1..].parse().unwrap_or(0);
            match &v.rows[v.order[i]][j + 1] {
                Value::Null => Cell::text("NULL").muted(),
                val => Cell::text(display_value(val)),
            }
        })
        .on_sort(|s: &mut State, col: &str, dir: SortDir, _tx: &mut Tx| {
            let v = dbv_mut(s);
            v.grid.set_sort(col.to_string(), dir);
            v.recompute();
        })
        .on_open(|s: &mut State, id: &str, _tx: &mut Tx| {
            let v = dbv(s);
            if let Some(row) = v.rows.iter().position(|r| display_value(&r[0]) == id) {
                s.modal = Some(Modal::row_editor(row, &v.columns, &v.rows[row]));
            }
        })
        .zebra(true)
        .scroll_wide(true)
        .virtual_columns(true)
        .scroll_bar(true)
        .name(v.table_name().to_string())
        .build(s, k)
        .key("db-grid")
        .grow(1.0)
        .min_h(0.0);
    let hint = text(format!(
        "{} of {} row(s). Double-click a row (or press Enter) to edit it.",
        thousands(v.order.len() as u64),
        thousands(v.rows.len() as u64)
    ))
    .font(k.ty.text_small)
    .color(k.c.text_muted);
    col().key("db-browse").w_full().h_full().min_h(0.0).gap(6.0).child(filter).child(hint).child(grid)
}

fn console(s: &State, v: &DbView, k: &Kit) -> El {
    let editor = CodeEditor::new(&v.sql)
        .placeholder("e.g.  UPDATE baseball_players SET power = 99 WHERE teamID = 1;")
        .line_numbers(true)
        .on_edit(|s: &mut State| &mut dbv_mut(s).sql)
        .on_submit(|s: &mut State, tx: &mut Tx| {
            dbv_mut(s).run_sql();
            actions::sync_title(s, tx);
        })
        .label("SQL")
        .build(k)
        .key("db-sql")
        .h(160.0)
        .w_full();
    let run = Button::new("Run SQL (Ctrl+Enter)")
        .variant(ButtonVariant::Submit)
        .shortcut("mod+enter")
        .on_press_tx(|s: &mut State, tx: &mut Tx| {
            dbv_mut(s).run_sql();
            actions::sync_title(s, tx);
        })
        .build(k)
        .key("db-run");
    let msg = text(v.sql_message.clone())
        .font(k.ty.ui)
        .color(if v.sql_error { k.c.danger.fg } else { k.c.text_muted })
        .wrap()
        .grow(1.0);
    let mut c = col()
        .key("db-console")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(6.0)
        .child(editor)
        .child(row().w_full().gap(8.0).center_y().child(msg).child(run));
    if let Some(r) = &v.result {
        let mut t = Table::new(
            |s: &State| &dbv(s).result_grid,
            |s: &mut State| &mut dbv_mut(s).result_grid,
            |s: &State| dbv(s).result.as_ref().map_or(0, |r| r.rows.len()),
            |_s: &State, i| Cow::Owned(i.to_string()),
        );
        for (j, name) in r.columns.iter().enumerate() {
            t = t.column(TableColumn::new(format!("r{j}"), name.clone()).width(140.0).resizable(true));
        }
        let t = t
            .cell(|s: &State, i, col| {
                let j: usize = col[1..].parse().unwrap_or(0);
                Cell::text(dbv(s).result.as_ref().map(|r| r.rows[i][j].clone()).unwrap_or_default())
            })
            .zebra(true)
            .scroll_wide(true)
            .scroll_bar(true)
            .name("Query result")
            .build(s, k)
            .key("db-result")
            .grow(1.0)
            .min_h(0.0);
        c = c.child(t);
    }
    c
}

pub fn view(s: &State, k: &Kit) -> El {
    let v = dbv(s);
    let modes = SegmentedControl::new(&["Browse / edit", "SQL console"], Some(v.mode))
        .label("Database mode")
        .on_pick(|s: &mut State, i, _tx: &mut Tx| dbv_mut(s).mode = i)
        .build(k)
        .key("db-mode");
    let main = if v.mode == 0 { browse(s, v, k) } else { console(s, v, k) };
    let right = col().key("db-main").w_full().h_full().min_h(0.0).gap(6.0).child(modes).child(main.grow(1.0));
    SplitPane::horizontal(v.split, tables_panel(s, k), right)
        .key("db-split")
        .min_sizes(160.0, 400.0)
        .label("Resize the table list")
        .on_change(|s: &mut State, r| dbv_mut(s).split = r)
        .build(k)
        .w_full()
        .h_full()
        .min_h(0.0)
}
