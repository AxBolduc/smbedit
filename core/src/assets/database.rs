//! The game database (teams, players, appearance, options...).
//!
//! Two copies exist under `D3D11/bigfly/media/database`:
//!
//! * `bigfly.sqlite.mt` - a Phyre cluster wrapping the default SQLite database in a
//!   `RawDataBlock`.
//! * `bigfly.sqlite`    - a plain SQLite file the game writes while running (league progress,
//!   options...).
//!
//! [`GameDatabase`] gives a uniform way to open either one for editing via a temporary working
//! copy, then write it back.

use std::path::{Path, PathBuf};

use rusqlite::types::Value;
use rusqlite::{Connection, DatabaseName, OpenFlags};

use super::documents::{DocKind, Package, SQLITE_MAGIC};
use crate::error::{Error, Result};

fn db_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Database(msg.into()))
}

/// A column: name, declared type, is part of the primary key.
#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub decl: String,
    pub pk: bool,
}

/// Result of [`GameDatabase::run_sql`].
#[derive(Debug, Clone)]
pub enum SqlOutcome {
    Rows { columns: Vec<String>, rows: Vec<Vec<Value>> },
    Changed(i64),
}

pub struct GameDatabase {
    pub path: PathBuf,
    pub wrapped: bool,
    package: Option<Package>,
    doc: Option<usize>,
    work: tempfile::TempPath,
    conn: Option<Connection>,
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl GameDatabase {
    pub fn open(path: impl AsRef<Path>) -> Result<GameDatabase> {
        let path = path.as_ref().to_path_buf();
        let wrapped = path.to_string_lossy().to_lowercase().ends_with(".mt");
        let work = tempfile::Builder::new().prefix("smbedit_").suffix(".sqlite").tempfile()?.into_temp_path();
        let (mut package, mut doc) = (None, None);
        if wrapped {
            let pkg = Package::load(&path)?;
            let docs: Vec<usize> = (0..pkg.docs.len()).filter(|&i| pkg.doc_kind(i) == DocKind::Sqlite).collect();
            if docs.len() != 1 {
                return db_err("no embedded SQLite database found in this file");
            }
            std::fs::write(&work, pkg.doc_data(docs[0]))?;
            package = Some(pkg);
            doc = Some(docs[0]);
        } else {
            let head = std::fs::read(&path)?;
            if !head.starts_with(SQLITE_MAGIC) {
                return db_err("not an SQLite database");
            }
            std::fs::write(&work, head)?;
        }
        let conn = Connection::open(&work)?;
        Ok(GameDatabase { path, wrapped, package, doc, work, conn: Some(conn) })
    }

    pub fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("open connection")
    }

    // ---------------------------------------------------------------- queries
    pub fn tables(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn()
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn row_count(&self, table: &str) -> Result<i64> {
        Ok(self.conn().query_row(&format!("SELECT COUNT(*) FROM {}", quote_ident(table)), [], |r| r.get(0))?)
    }

    pub fn columns(&self, table: &str) -> Result<Vec<Column>> {
        let mut st = self.conn().prepare(&format!("PRAGMA table_info({})", quote_ident(table)))?;
        let cols = st
            .query_map([], |r| {
                Ok(Column { name: r.get(1)?, decl: r.get::<_, Option<String>>(2)?.unwrap_or_default(), pk: r.get::<_, i64>(5)? != 0 })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(cols)
    }

    /// Every row as `[rowid, col1, col2, ...]`.
    pub fn rows(&self, table: &str) -> Result<Vec<Vec<Value>>> {
        let mut st = self.conn().prepare(&format!("SELECT rowid, * FROM {}", quote_ident(table)))?;
        let n = st.column_count();
        let rows = st
            .query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn update_cell(&self, table: &str, rowid: i64, column: &str, value: &Value) -> Result<()> {
        self.conn().execute(
            &format!("UPDATE {} SET {} = ?1 WHERE rowid = ?2", quote_ident(table), quote_ident(column)),
            rusqlite::params![value, rowid],
        )?;
        Ok(())
    }

    fn total_changes(&self) -> Result<i64> {
        Ok(self.conn().query_row("SELECT total_changes()", [], |r| r.get(0))?)
    }

    /// Run a statement from the SQL console. Queries return rows; anything else is executed as a
    /// script and reports how many rows changed.
    pub fn run_sql(&self, sql: &str) -> Result<SqlOutcome> {
        let upper = sql.trim_start().to_uppercase();
        if upper.starts_with("SELECT") || upper.starts_with("PRAGMA") || upper.starts_with("WITH") {
            let mut st = self.conn().prepare(sql)?;
            let columns: Vec<String> = st.column_names().into_iter().map(String::from).collect();
            let n = columns.len();
            let rows = st
                .query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>())?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(SqlOutcome::Rows { columns, rows })
        } else {
            let before = self.total_changes()?;
            self.conn().execute_batch(sql)?;
            Ok(SqlOutcome::Changed(self.total_changes()? - before))
        }
    }

    /// Write a standalone copy of the working database.
    pub fn export_copy(&self, dest: impl AsRef<Path>) -> Result<()> {
        self.conn().backup(DatabaseName::Main, dest.as_ref(), None)?;
        Ok(())
    }

    /// Replace the working database with the contents of another SQLite file.
    pub fn import_from(&mut self, src: impl AsRef<Path>) -> Result<()> {
        let head = std::fs::read(src.as_ref())?;
        if !head.starts_with(SQLITE_MAGIC) {
            return db_err("not an SQLite database");
        }
        let source = Connection::open_with_flags(src.as_ref(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let conn = self.conn.as_mut().expect("open connection");
        let backup = rusqlite::backup::Backup::new(&source, conn)?;
        backup.run_to_completion(256, std::time::Duration::from_millis(0), None)?;
        Ok(())
    }

    // ------------------------------------------------------------------ save
    /// The bytes that should be written back to `path`.
    pub fn build(&mut self) -> Result<Vec<u8>> {
        let integrity: String = self.conn().query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if integrity != "ok" {
            return db_err(format!("database failed integrity check: {integrity}"));
        }
        // Copy via the backup API so we capture a consistent file.
        let tmp = tempfile::Builder::new().prefix("smbedit_").suffix(".sqlite").tempfile()?.into_temp_path();
        self.export_copy(&tmp)?;
        let payload = std::fs::read(&tmp)?;
        drop(tmp);
        match (&mut self.package, self.doc) {
            (Some(pkg), Some(doc)) => {
                pkg.set_doc_data(doc, payload)?;
                pkg.to_bytes()
            }
            _ => Ok(payload),
        }
    }
}

impl Drop for GameDatabase {
    fn drop(&mut self) {
        // Close the connection before the temp file is removed.
        drop(self.conn.take());
        let _ = &self.work;
    }
}

/// Display text for a cell (`<n bytes>` for blobs, empty for NULL).
pub fn display_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => {
            let s = format!("{f}");
            if f.is_finite() && !s.contains(['.', 'e', 'E']) { format!("{s}.0") } else { s }
        }
        Value::Text(t) => t.clone(),
        Value::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

/// Convert typed-in text to a value matching the column's declared type (`NULL` = null).
pub fn coerce(text: &str, decl: &str) -> Value {
    let t = text.trim();
    let upper = decl.to_uppercase();
    if t.eq_ignore_ascii_case("NULL") {
        return Value::Null;
    }
    if upper.contains("INT") {
        if let Ok(i) = t.parse::<i64>() {
            return Value::Integer(i);
        }
    } else if ["REAL", "FLOA", "DOUB"].iter().any(|k| upper.contains(k)) {
        if let Ok(f) = t.parse::<f64>() {
            return Value::Real(f);
        }
    }
    Value::Text(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coercion() {
        assert_eq!(coerce(" 5 ", "INTEGER"), Value::Integer(5));
        assert_eq!(coerce("1.5", "INTEGER"), Value::Text("1.5".into()));
        assert_eq!(coerce("1.5", "REAL"), Value::Real(1.5));
        assert_eq!(coerce("null", "TEXT"), Value::Null);
        assert_eq!(coerce("abc", ""), Value::Text("abc".into()));
        assert_eq!(display_value(&Value::Real(1.0)), "1.0");
    }

    #[test]
    fn plain_database_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE teams(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO teams(name) VALUES ('A'),('B');")
                .unwrap();
        }
        let mut db = GameDatabase::open(&path).unwrap();
        assert_eq!(db.tables().unwrap(), ["teams"]);
        let rows = db.rows("teams").unwrap();
        let rowid = match rows[0][0] {
            Value::Integer(i) => i,
            _ => panic!(),
        };
        db.update_cell("teams", rowid, "name", &Value::Text("Long team name".into())).unwrap();
        match db.run_sql("UPDATE teams SET name = 'x' WHERE id = 2").unwrap() {
            SqlOutcome::Changed(n) => assert_eq!(n, 1),
            _ => panic!(),
        }
        let payload = db.build().unwrap();
        let out = dir.path().join("out.sqlite");
        std::fs::write(&out, payload).unwrap();
        let c = Connection::open(&out).unwrap();
        let name: String = c.query_row("SELECT name FROM teams WHERE rowid = ?1", [rowid], |r| r.get(0)).unwrap();
        assert_eq!(name, "Long team name");
    }
}
