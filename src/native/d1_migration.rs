//! D1 / Worker エクスポートから Native SQLite 管理 DB への移行。
//!
//! 対象は現在のライブラリの .narou/db.sqlite (またはそのスキーマ) で、
//! 入力は Worker D1 の SQLite ファイルまたは wrangler d1 export の SQL
//! ダンプ。入力は一時 DB にロードして検証し、元ファイルは変更しない。
//! 移行本体は 1 つの IMMEDIATE トランザクションで実行し、失敗時はすべて
//! ロールバックする。S3 の blob key / transfer ref は文字列として保持し、
//! ネットワークアクセスは行わない。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use rusqlite::types::Value;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params_from_iter,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use crate::error::{NarouError, Result};
use crate::native::sqlite::state;
use crate::platform::ObjectEncoding;

const REPORT_TOOL: &str = "narou db migrate-d1";
const REPORT_VERSION: u32 = 1;
const OBJECT_CHUNK_BYTES: usize = 512 * 1024;
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub tool: String,
    pub version: u32,
    pub dry_run: bool,
    pub status: String,
    pub input: InputReport,
    pub target: TargetReport,
    pub backup_recommended: bool,
    pub tables: Vec<TableReport>,
    pub missing_tables: Vec<String>,
    pub ignored_tables: Vec<IgnoredTableReport>,
    pub ignored_columns: Vec<IgnoredColumnReport>,
    pub semantically_different_settings: Vec<SettingNoteReport>,
    pub derived_state: DerivedStateReport,
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputReport {
    pub path: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetReport {
    pub path: String,
    /// "sqlite" or "yaml" before the command.
    pub storage_mode_before: String,
    pub sqlite_initialized_before: bool,
    pub sqlite_initialized_by_migration: bool,
    pub schema_version_before: Option<i64>,
    pub schema_version_after: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableReport {
    pub table: String,
    pub source_present: bool,
    pub source_rows: u64,
    pub target_rows_before: u64,
    pub target_rows_after: u64,
    pub planned_inserts: u64,
    pub planned_updates: u64,
    pub planned_unchanged: u64,
    pub planned_skipped: u64,
    pub planned_conflicts: u64,
    pub inserted: u64,
    pub updated: u64,
    pub unchanged: u64,
    /// Source rows not written: unchanged rows plus conflicts left in place.
    pub skipped: u64,
    /// Rows whose target primary key already existed with different content,
    /// plus secondary-unique conflicts skipped.
    pub conflicts: u64,
    /// Target rows whose primary key was not present in the source; untouched.
    pub target_only_preserved: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub derived_inserted: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub derived_updated: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IgnoredTableReport {
    pub table: String,
    pub rows: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IgnoredColumnReport {
    pub table: String,
    pub column: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingNoteReport {
    pub scope: String,
    pub key: String,
    pub handling: String,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DerivedStateReport {
    /// Worker app_state(scope='local') rows merged into Native inv/local_setting.
    pub local_setting_rows_merged: u64,
    pub local_setting_synthesized: bool,
    /// Worker app_state(scope='global') rows (Native keeps global settings in a file).
    pub global_scope_rows_preserved: u64,
    pub objects_converted_from_legacy_text: u64,
    pub objects_generation_derived: u64,
    pub app_state_value_yaml_fallbacks: u64,
    pub section_bodies_derived_from_body_yaml: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Sqlite,
    SqlDump,
}

impl InputKind {
    fn as_str(self) -> &'static str {
        match self {
            InputKind::Sqlite => "sqlite",
            InputKind::SqlDump => "sql_dump",
        }
    }
}

struct SourceDb {
    conn: Connection,
    kind: InputKind,
    _temp: Option<TempDir>,
}

#[derive(Debug, Clone)]
struct ColumnInfo {
    name: String,
    decl_type: String,
}

#[derive(Debug, Clone, Default)]
struct SourceSchema {
    columns: BTreeMap<String, Vec<ColumnInfo>>,
}

impl SourceSchema {
    fn loaded(conn: &Connection) -> Result<Self> {
        let mut tables = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM sqlite_master
                     WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                     ORDER BY name",
                )
                .map_err(source_err)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(source_err)?;
            for row in rows {
                tables.push(row.map_err(source_err)?);
            }
        }
        let mut columns = BTreeMap::new();
        for table in tables {
            let info = table_columns(conn, &table)?;
            columns.insert(table, info);
        }
        Ok(Self { columns })
    }

    fn has_table(&self, table: &str) -> bool {
        self.columns.contains_key(table)
    }

    fn column_names(&self, table: &str) -> Vec<String> {
        self.columns
            .get(table)
            .map(|cols| cols.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default()
    }

    fn has_column(&self, table: &str, column: &str) -> bool {
        self.columns
            .get(table)
            .is_some_and(|cols| cols.iter().any(|c| c.name == column))
    }

    fn declared_type(&self, table: &str, column: &str) -> Option<&str> {
        self.columns
            .get(table)?
            .iter()
            .find(|c| c.name == column)
            .map(|c| c.decl_type.as_str())
    }
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<ColumnInfo>> {
    let mut stmt = conn
        .prepare("SELECT name, type FROM pragma_table_info(?1) ORDER BY cid")
        .map_err(source_err)?;
    let rows = stmt
        .query_map([table], |row| {
            Ok(ColumnInfo {
                name: row.get(0)?,
                decl_type: row.get(1)?,
            })
        })
        .map_err(source_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(source_err)?);
    }
    Ok(out)
}

fn qident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn source_err(error: impl std::fmt::Display) -> NarouError {
    NarouError::Database(format!("migrate-d1 source: {error}"))
}

fn target_err(error: impl std::fmt::Display) -> NarouError {
    NarouError::Database(format!("migrate-d1 target: {error}"))
}

fn migration_err(message: impl Into<String>) -> NarouError {
    NarouError::Database(format!("migrate-d1: {}", message.into()))
}

fn value_as_text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text) => Some(text),
        _ => None,
    }
}

fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Integer(value) => Some(*value),
        _ => None,
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Integer(_) => "integer",
        Value::Real(_) => "real",
        Value::Text(_) => "text",
        Value::Blob(_) => "blob",
    }
}

fn derive_object_generation(object_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"narou-rs d1 migration object generation\0");
    hasher.update(object_key.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

fn is_text_decl(decl: Option<&str>) -> bool {
    decl.map(|value| {
        let upper = value.to_ascii_uppercase();
        upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT")
    })
    .unwrap_or(false)
}

/// Split a SQL dump into statements while preserving the 1-based line where
/// each statement starts. SQLite trigger bodies contain inner semicolons and
/// are kept together as one statement.
fn split_sql_statements(sql: &str) -> std::result::Result<Vec<(usize, String)>, (usize, String)> {
    struct TriggerTracker {
        header: Vec<String>,
        mode: bool,
        decided_not: bool,
        in_body: bool,
        case_depth: i32,
        end_seen: bool,
    }
    impl TriggerTracker {
        fn new() -> Self {
            Self {
                header: Vec::new(),
                mode: false,
                decided_not: false,
                in_body: false,
                case_depth: 0,
                end_seen: false,
            }
        }
        fn word(&mut self, word: &str) {
            if !self.mode {
                if self.decided_not {
                    return;
                }
                if self.header.len() < 4 {
                    self.header.push(word.to_string());
                }
                if self.header.first().map(String::as_str) != Some("create") {
                    self.decided_not = true;
                    return;
                }
                match self.header.len() {
                    2 => {
                        if self.header[1] == "trigger" {
                            self.mode = true;
                        } else if self.header[1] != "temp" && self.header[1] != "temporary" {
                            self.decided_not = true;
                        }
                    }
                    3 if self.header[1] != "trigger" => {
                        if self.header[2] == "trigger" {
                            self.mode = true;
                        } else {
                            self.decided_not = true;
                        }
                    }
                    _ => {}
                }
                return;
            }
            match word {
                "begin" if !self.in_body => {
                    self.in_body = true;
                    self.case_depth = 0;
                }
                "case" if self.in_body => self.case_depth += 1,
                "end" if self.in_body => {
                    if self.case_depth > 0 {
                        self.case_depth -= 1;
                    } else {
                        self.end_seen = true;
                    }
                }
                _ => {}
            }
        }
        fn reset(&mut self) {
            *self = Self::new();
        }
    }
    fn flush(word: &mut String, active: &mut bool, tracker: &mut TriggerTracker) {
        if *active {
            let value = std::mem::take(word);
            tracker.word(&value);
            *active = false;
        }
    }
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut start_line = 1usize;
    let mut quote: Option<u8> = None;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut block_comment_line = 1usize;
    let mut word = String::new();
    let mut word_active = false;
    let mut tracker = TriggerTracker::new();
    while i < n {
        let b = bytes[i];
        if let Some(q) = quote {
            let closing = if q == b'[' { b']' } else { q };
            if b == closing {
                if q != b'[' && i + 1 < n && bytes[i + 1] == q {
                    i += 2;
                    continue;
                }
                quote = None;
                i += 1;
                continue;
            }
            if b == b'\n' {
                line += 1;
            }
            i += 1;
            continue;
        }
        if in_line_comment {
            if b == b'\n' {
                line += 1;
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
                continue;
            }
            if b == b'\n' {
                line += 1;
            }
            i += 1;
            continue;
        }
        if start.is_none() {
            if b.is_ascii_whitespace() {
                if b == b'\n' {
                    line += 1;
                }
                i += 1;
                continue;
            }
            if b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
                in_line_comment = true;
                i += 2;
                continue;
            }
            if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                in_block_comment = true;
                block_comment_line = line;
                i += 2;
                continue;
            }
            start = Some(i);
            start_line = line;
        }
        if b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            flush(&mut word, &mut word_active, &mut tracker);
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            flush(&mut word, &mut word_active, &mut tracker);
            in_block_comment = true;
            block_comment_line = line;
            i += 2;
            continue;
        }
        match b {
            b'\'' | b'"' | b'\x60' | b'[' => {
                flush(&mut word, &mut word_active, &mut tracker);
                quote = Some(b);
                i += 1;
            }
            b';' => {
                flush(&mut word, &mut word_active, &mut tracker);
                let should_end = if tracker.mode {
                    tracker.in_body && tracker.end_seen
                } else {
                    true
                };
                if should_end {
                    if let Some(s) = start.take() {
                        out.push((start_line, sql[s..=i].to_string()));
                    }
                    tracker.reset();
                }
                i += 1;
            }
            b'\n' => {
                flush(&mut word, &mut word_active, &mut tracker);
                line += 1;
                i += 1;
            }
            _ if b.is_ascii_alphabetic() || b == b'_' => {
                if !word_active {
                    word_active = true;
                    word.clear();
                }
                word.push((b as char).to_ascii_lowercase());
                i += 1;
            }
            _ => {
                flush(&mut word, &mut word_active, &mut tracker);
                i += 1;
            }
        }
    }
    flush(&mut word, &mut word_active, &mut tracker);
    if quote.is_some() {
        return Err((
            start_line,
            "unterminated quoted string or identifier".to_string(),
        ));
    }
    if in_block_comment {
        return Err((block_comment_line, "unterminated block comment".to_string()));
    }
    if let Some(s) = start {
        let tail = sql[s..].trim_end();
        if !tail.trim().is_empty() {
            out.push((start_line, tail.to_string()));
        }
    }
    Ok(out)
}
fn first_sql_keyword(statement: &str) -> String {
    let mut keyword = String::new();
    for b in statement.bytes() {
        if b.is_ascii_alphabetic() || b == b'_' {
            keyword.push((b as char).to_ascii_uppercase());
        } else if keyword.is_empty() {
            if b.is_ascii_whitespace() {
                continue;
            }
            break;
        } else {
            break;
        }
    }
    keyword
}
fn is_sqlite_sequence_statement(statement: &str) -> bool {
    let lower = statement.to_ascii_lowercase();
    let trimmed = lower.trim_start();
    (trimmed.starts_with("insert") || trimmed.starts_with("delete"))
        && lower.contains("sqlite_sequence")
}

fn load_sql_dump(bytes: &[u8], tempdir: &TempDir) -> Result<SourceDb> {
    let text = std::str::from_utf8(bytes).map_err(|error| {
        migration_err(format!(
            "input is not a SQLite database (missing 'SQLite format 3' header) and is not valid UTF-8 SQL text (invalid byte at offset {})",
            error.valid_up_to()
        ))
    })?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let path = tempdir.path().join("d1-dump.sqlite");
    let mut conn = Connection::open(&path).map_err(|error| {
        migration_err(format!(
            "could not create temporary SQLite database for SQL dump: {error}"
        ))
    })?;
    conn.busy_timeout(Duration::from_secs(30))
        .map_err(source_err)?;
    conn.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=OFF;",
    )
    .map_err(source_err)?;
    let statements = split_sql_statements(text).map_err(|(line, message)| {
        migration_err(format!("SQL dump parse error at line {line}: {message}"))
    })?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(source_err)?;
    for (line, statement) in statements {
        let keyword = first_sql_keyword(&statement);
        match keyword.as_str() {
            "" => continue,
            "PRAGMA" | "BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" => {
                continue;
            }
            "ATTACH" | "DETACH" | "VACUUM" | "LOAD_EXTENSION" | "SELECT" => {
                return Err(migration_err(format!(
                    "SQL dump line {line}: unsupported statement type {keyword}"
                )));
            }
            "CREATE" | "DROP" | "ALTER" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "WITH"
            | "ANALYZE" => {}
            other => {
                return Err(migration_err(format!(
                    "SQL dump line {line}: unexpected statement type {other}"
                )));
            }
        }
        if is_sqlite_sequence_statement(&statement) {
            continue;
        }
        tx.execute_batch(&statement)
            .map_err(|error| migration_err(format!("SQL dump error at line {line}: {error}")))?;
    }
    tx.commit()
        .map_err(|error| migration_err(format!("SQL dump commit failed: {error}")))?;
    Ok(SourceDb {
        conn,
        kind: InputKind::SqlDump,
        _temp: None,
    })
}

fn quick_check_connection(conn: &Connection, label: &str) -> Result<()> {
    let result: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|error| {
            migration_err(format!("{label} is not a valid SQLite database: {error}"))
        })?;
    if result != "ok" {
        return Err(migration_err(format!(
            "{label} failed SQLite integrity check: {result}"
        )));
    }
    Ok(())
}

fn copy_sqlite_with_sidecars(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::copy(source, target)?;
    let source_str = source.as_os_str().to_string_lossy();
    let target_str = target.as_os_str().to_string_lossy();
    for suffix in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{source_str}{suffix}"));
        if from.exists() {
            let to = PathBuf::from(format!("{target_str}{suffix}"));
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn open_sqlite_source(path: &Path) -> Result<SourceDb> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if let Ok(conn) = Connection::open_with_flags(path, flags) {
        let _ = conn.busy_timeout(Duration::from_secs(30));
        let _ = conn.execute_batch("PRAGMA query_only=ON;");
        if quick_check_connection(&conn, "input SQLite database").is_ok() {
            return Ok(SourceDb {
                conn,
                kind: InputKind::Sqlite,
                _temp: None,
            });
        }
    }
    let temp = tempfile::tempdir().map_err(|error| {
        migration_err(format!(
            "could not create temporary directory for source copy: {error}"
        ))
    })?;
    let copy = temp.path().join("source.sqlite");
    copy_sqlite_with_sidecars(path, &copy).map_err(|error| {
        migration_err(format!(
            "could not read SQLite input {}: {error}",
            path.display()
        ))
    })?;
    let conn = Connection::open(&copy).map_err(source_err)?;
    conn.busy_timeout(Duration::from_secs(30))
        .map_err(source_err)?;
    quick_check_connection(&conn, "input SQLite database")?;
    Ok(SourceDb {
        conn,
        kind: InputKind::Sqlite,
        _temp: Some(temp),
    })
}

fn load_source(path: &Path) -> Result<SourceDb> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| migration_err(format!("cannot read input {}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(migration_err(format!(
            "input {} is not a regular file",
            path.display()
        )));
    }
    if metadata.len() == 0 {
        return Err(migration_err(format!("input {} is empty", path.display())));
    }
    let bytes = std::fs::read(path)
        .map_err(|error| migration_err(format!("cannot read input {}: {error}", path.display())))?;
    if bytes.starts_with(SQLITE_MAGIC) {
        open_sqlite_source(path)
    } else {
        let temp = tempfile::tempdir().map_err(|error| {
            migration_err(format!("could not create temporary directory: {error}"))
        })?;
        let mut source = load_sql_dump(&bytes, &temp)?;
        source._temp = Some(temp);
        Ok(source)
    }
}

struct TableSpec {
    name: &'static str,
    columns: &'static [&'static str],
    pk: &'static [&'static str],
}

const TARGET_SPECS: &[TableSpec] = &[
    TableSpec {
        name: "novels",
        columns: &[
            "id",
            "author",
            "author_fold",
            "title",
            "title_fold",
            "file_title",
            "toc_url",
            "toc_url_fold",
            "sitename",
            "sitename_fold",
            "novel_type",
            "end",
            "last_update",
            "new_arrivals_date",
            "use_subdirectory",
            "general_firstup",
            "novelupdated_at",
            "general_lastup",
            "last_mail_date",
            "tags_json",
            "tags_fold",
            "tags_sort",
            "ncode",
            "ncode_fold",
            "domain",
            "domain_fold",
            "general_all_no",
            "length",
            "suspend",
            "is_narou",
            "last_check_date",
            "status_sort",
            "convert_failure",
            "extra_fields_json",
            "extra_fields_yaml",
            "extra_fields_bytes",
            "requires_login",
            "login_session",
            "attribute_tag",
        ],
        pk: &["id"],
    },
    TableSpec {
        name: "novel_tags",
        columns: &["novel_id", "position", "tag", "tag_fold"],
        pk: &["novel_id", "position"],
    },
    TableSpec {
        name: "frozen_novels",
        columns: &["novel_id"],
        pk: &["novel_id"],
    },
    TableSpec {
        name: "app_state",
        columns: &["scope", "key", "value_json", "value_yaml"],
        pk: &["scope", "key"],
    },
    TableSpec {
        name: "novel_outputs",
        columns: &["novel_id", "kind", "payload", "updated_at", "encoding"],
        pk: &["novel_id", "kind"],
    },
    TableSpec {
        name: "novel_sections",
        columns: &["novel_id", "idx", "subtitle", "body_hash"],
        pk: &["novel_id", "idx"],
    },
    TableSpec {
        name: "section_bodies",
        columns: &["body_hash", "size", "encoding", "crc32", "data"],
        pk: &["body_hash"],
    },
    TableSpec {
        name: "novel_versions",
        columns: &[
            "id",
            "novel_id",
            "parent_id",
            "origin",
            "note",
            "created_at",
        ],
        pk: &["id"],
    },
    TableSpec {
        name: "novel_version_sections",
        columns: &["version_id", "idx", "subtitle", "body_hash"],
        pk: &["version_id", "idx"],
    },
    TableSpec {
        name: "novel_version_diffs",
        columns: &["version_id", "prev_version_id", "unified_diff", "encoding"],
        pk: &["version_id"],
    },
    TableSpec {
        name: "objects",
        columns: &[
            "object_key",
            "size",
            "updated_at",
            "content_type",
            "encoding",
            "crc32",
            "data",
            "generation",
        ],
        pk: &["object_key"],
    },
    TableSpec {
        name: "object_chunks",
        columns: &["object_key", "seq", "data"],
        pk: &["object_key", "seq"],
    },
    TableSpec {
        name: "transfer_object_refs",
        columns: &[
            "object_key",
            "blob_key",
            "size",
            "sha256",
            "backend",
            "updated_at",
            "blob_generation",
        ],
        pk: &["object_key"],
    },
    TableSpec {
        name: "transfer_verified_objects",
        columns: &["blob_key", "size", "sha256", "generation"],
        pk: &["blob_key"],
    },
    TableSpec {
        name: "transfer_stage_ledger",
        columns: &["stage_id", "record_json", "revision", "mutation_id"],
        pk: &["stage_id"],
    },
    TableSpec {
        name: "legacy_object_retirements",
        columns: &[
            "object_key",
            "legacy_key",
            "pool_key",
            "size",
            "sha256",
            "etag",
            "backend",
            "prefix",
            "epoch",
            "updated_at",
        ],
        pk: &["object_key"],
    },
    TableSpec {
        name: "content_objects",
        columns: &[
            "object_key",
            "blob_key",
            "size",
            "stored_size",
            "encoding",
            "crc32",
            "sha256",
            "updated_at",
            "content_type",
            "verified",
        ],
        pk: &["object_key"],
    },
    TableSpec {
        name: "content_garbage",
        columns: &["blob_key", "not_before"],
        pk: &["blob_key"],
    },
    TableSpec {
        name: "content_deletions",
        columns: &["object_key"],
        pk: &["object_key"],
    },
    TableSpec {
        name: "novel_access_gates",
        columns: &[
            "prefix",
            "epoch",
            "closed",
            "owner",
            "updated_at",
            "content_revision",
            "origin_url_fold",
        ],
        pk: &["prefix"],
    },
    TableSpec {
        name: "novel_gate_bindings",
        columns: &["novel_id", "prefix"],
        pk: &["novel_id"],
    },
    TableSpec {
        name: "novel_reader_leases",
        columns: &["prefix", "reader_id", "epoch", "expires_at"],
        pk: &["prefix", "reader_id"],
    },
    TableSpec {
        name: "native_gate_handoffs",
        columns: &[
            "prefix",
            "fs_epoch",
            "sql_epoch",
            "fs_origin_fold",
            "recorded_at",
        ],
        pk: &["prefix"],
    },
    TableSpec {
        name: "fs_gate_handoffs",
        columns: &[
            "prefix",
            "sql_epoch",
            "fs_epoch",
            "fs_origin_fold",
            "recorded_at",
        ],
        pk: &["prefix"],
    },
    TableSpec {
        name: "novel_revisions",
        columns: &["novel_id", "record_revision", "content_revision"],
        pk: &["novel_id"],
    },
    TableSpec {
        name: "novel_id_reservations",
        columns: &["id", "generation", "available"],
        pk: &["id"],
    },
    TableSpec {
        name: "novel_id_sequence",
        columns: &["id", "next_id"],
        pk: &["id"],
    },
];

fn target_spec(name: &str) -> Option<&'static TableSpec> {
    TARGET_SPECS.iter().find(|spec| spec.name == name)
}

fn required_source_columns(table: &str) -> Option<&'static [&'static str]> {
    Some(match table {
        "novels" => &[
            "id",
            "author",
            "title",
            "file_title",
            "toc_url",
            "sitename",
            "last_update",
        ],
        "novel_tags" => &["novel_id", "position", "tag"],
        "frozen_novels" => &["novel_id"],
        "app_state" => &["scope", "key", "value_json"],
        "novel_outputs" => &["novel_id", "kind", "payload", "updated_at"],
        "novel_sections" => &["novel_id", "idx"],
        "section_bodies" => &["body_hash", "size", "data"],
        "novel_versions" => &["id", "novel_id", "origin", "created_at"],
        "novel_version_sections" => &["version_id", "idx"],
        "novel_version_diffs" => &["version_id", "unified_diff"],
        "objects" => &["object_key", "size", "updated_at", "data"],
        "object_chunks" => &["object_key", "seq", "data"],
        "transfer_object_refs" => &["object_key", "blob_key", "size", "sha256", "updated_at"],
        "transfer_verified_objects" => &["blob_key", "size", "sha256"],
        "transfer_stage_ledger" => &["stage_id", "record_json"],
        "legacy_object_retirements" => &[
            "object_key",
            "legacy_key",
            "pool_key",
            "size",
            "sha256",
            "backend",
            "prefix",
            "epoch",
            "updated_at",
        ],
        "content_objects" => &[
            "object_key",
            "blob_key",
            "size",
            "stored_size",
            "encoding",
            "crc32",
            "sha256",
            "updated_at",
        ],
        "content_garbage" => &["blob_key", "not_before"],
        "content_deletions" => &["object_key"],
        "novel_access_gates" => &["prefix", "updated_at"],
        "novel_gate_bindings" => &["novel_id", "prefix"],
        "novel_reader_leases" => &["prefix", "reader_id", "epoch", "expires_at"],
        "native_gate_handoffs" | "fs_gate_handoffs" => &["prefix", "fs_epoch", "sql_epoch"],
        "novel_revisions" => &["novel_id"],
        "novel_id_reservations" => &["id", "generation"],
        "novel_id_sequence" => &["id", "next_id"],
        _ => return None,
    })
}

fn validate_source_schema(schema: &SourceSchema) -> Result<()> {
    if !schema.has_table("novels") {
        return Err(migration_err(
            "input does not look like a narou D1 export: the novels table is missing",
        ));
    }
    for spec in TARGET_SPECS {
        if !schema.has_table(spec.name) {
            continue;
        }
        if let Some(required) = required_source_columns(spec.name) {
            let missing: Vec<&str> = required
                .iter()
                .copied()
                .filter(|column| !schema.has_column(spec.name, column))
                .collect();
            if !missing.is_empty() {
                return Err(migration_err(format!(
                    "source table {} is missing required column(s): {}",
                    spec.name,
                    missing.join(", ")
                )));
            }
        }
    }
    if schema.has_table("novel_sections")
        && !schema.has_column("novel_sections", "body_hash")
        && !schema.has_column("novel_sections", "body_yaml")
    {
        return Err(migration_err(
            "source table novel_sections needs body_hash or legacy body_yaml",
        ));
    }
    if schema.has_table("novel_version_sections")
        && !schema.has_column("novel_version_sections", "body_hash")
        && !schema.has_column("novel_version_sections", "body_yaml")
    {
        return Err(migration_err(
            "source table novel_version_sections needs body_hash or legacy body_yaml",
        ));
    }
    if schema.has_table("object_chunks") && !schema.has_table("objects") {
        return Err(migration_err(
            "source table object_chunks is present without objects",
        ));
    }
    Ok(())
}

fn is_internal_source_table(table: &str) -> bool {
    table.starts_with("sqlite_") || table.starts_with("_cf_") || table == "d1_migrations"
}

fn ignored_table_reason(table: &str) -> &'static str {
    if is_internal_source_table(table) {
        return "D1/SQLite internal metadata (not migrated)";
    }
    match table {
        "content_migration_lock" => "transient Worker content migration lock (not migrated)",
        "transfer_storage_guards" => {
            "transient Worker transfer authority guard tokens (not migrated; Native initializes its own)"
        }
        "novel_target_aliases" | "novel_section_hashes" | "novel_total_count" => {
            "Worker-derived cache/index (not migrated; Native maintains its own)"
        }
        "novel_namespace_claims" | "novel_creation_receipts" => {
            "Worker creation/namespace protocol ledger (not migrated)"
        }
        "worker_acquisition_lanes"
        | "worker_job_counts"
        | "worker_job_outcomes"
        | "worker_job_section_outcomes"
        | "worker_job_toc_pages"
        | "worker_job_leases" => {
            "Worker-only job/queue ledger (not migrated; Native uses .narou/queue.yaml)"
        }
        _ if table.starts_with("worker_") => {
            "Worker-only job/queue ledger (not migrated; Native uses .narou/queue.yaml)"
        }
        "transfer_sessions"
        | "transfer_requests"
        | "transfer_execution_leases"
        | "transfer_backend_steps"
        | "transfer_operations"
        | "transfer_files"
        | "transfer_chunks"
        | "transfer_publications"
        | "transfer_journal_entries"
        | "transfer_plan_entries"
        | "transfer_catalog_entries"
        | "transfer_gc"
        | "transfer_stage_owners"
        | "transfer_stage_parts"
        | "transfer_pins"
        | "transfer_targets"
        | "transfer_publication_files"
        | "transfer_snapshot_state"
        | "transfer_catalog_indexes"
        | "transfer_snapshot_gates"
        | "transfer_export_selection_state"
        | "transfer_export_sources"
        | "transfer_export_members"
        | "transfer_inventory_metadata"
        | "transfer_inventory_fragments"
        | "transfer_source_materializations"
        | "transfer_batch_guard" => {
            "Worker client-transfer protocol state (not migrated; in-flight Worker transfer sessions are not resumable as Native SQLite state)"
        }
        _ if table.starts_with("transfer_") => "Worker-only transfer table (not migrated)",
        _ => "unsupported source table (no target mapping; not migrated)",
    }
}

fn collect_source_ignored(
    conn: &Connection,
    schema: &SourceSchema,
) -> Result<(Vec<IgnoredTableReport>, Vec<IgnoredColumnReport>)> {
    let mut ignored_tables = Vec::new();
    let mut ignored_columns = Vec::new();
    for (table, cols) in &schema.columns {
        if let Some(spec) = target_spec(table) {
            for col in cols {
                let mapped = spec.columns.contains(&col.name.as_str())
                    || (table == "novel_sections" && col.name == "body_yaml")
                    || (table == "novel_version_sections" && col.name == "body_yaml");
                if !mapped {
                    ignored_columns.push(IgnoredColumnReport {
                        table: table.clone(),
                        column: col.name.clone(),
                        reason: "source column has no equivalent target column; value not copied"
                            .to_string(),
                    });
                }
            }
            continue;
        }
        let rows: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", qident(table)),
                [],
                |row| row.get(0),
            )
            .map_err(source_err)?;
        ignored_tables.push(IgnoredTableReport {
            table: table.clone(),
            rows: u64::try_from(rows).unwrap_or(0),
            reason: ignored_table_reason(table).to_string(),
        });
    }
    Ok((ignored_tables, ignored_columns))
}

#[derive(Debug, Clone, Default)]
struct TableStats {
    source_rows: u64,
    target_rows_before: u64,
    target_rows_after: u64,
    inserted: u64,
    updated: u64,
    unchanged: u64,
    skipped: u64,
    conflicts: u64,
    matched_existing: u64,
    derived_inserted: u64,
    derived_updated: u64,
    target_only_override: Option<u64>,
    note: Option<String>,
}

impl TableStats {
    fn record_insert(&mut self, derived: bool) {
        self.inserted += 1;
        if derived {
            self.derived_inserted += 1;
        }
    }
    fn record_update(&mut self, conflict: bool, derived: bool) {
        self.updated += 1;
        if conflict {
            self.conflicts += 1;
        }
        if derived {
            self.derived_updated += 1;
        }
    }
    fn record_unchanged(&mut self) {
        self.unchanged += 1;
        self.skipped += 1;
    }
    fn record_skip_conflict(&mut self) {
        self.skipped += 1;
        self.conflicts += 1;
    }
}

struct SourceRow<'a> {
    cols: &'a [String],
    vals: Vec<Value>,
}

impl<'a> SourceRow<'a> {
    fn get(&self, name: &str) -> Option<&Value> {
        let index = self.cols.iter().position(|col| col == name)?;
        self.vals.get(index)
    }
    fn text(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(value_as_text)
    }
    fn integer(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(value_as_i64)
    }
}

struct UpsertOutcome {
    #[allow(dead_code)]
    existed: bool,
    _inserted: bool,
}

struct Engine<'a> {
    tx: &'a Transaction<'a>,
    source: &'a Connection,
    schema: &'a SourceSchema,
    stats: BTreeMap<String, TableStats>,
    warnings: BTreeMap<String, u64>,
    semantic_settings: BTreeMap<(String, String), &'static str>,
    derived: DerivedStateReport,
    object_generations: HashMap<String, String>,
    derived_chunks_inserted: u64,
    derived_chunks_unchanged: u64,
    normalized_chunks_total: u64,
}

fn is_unique_conflict(error: &rusqlite::Error) -> bool {
    let text = error.to_string();
    text.contains("UNIQUE constraint failed")
        || text.contains("PRIMARY KEY constraint failed")
        || text.contains("must be unique")
}

impl<'a> Engine<'a> {
    fn warn(&mut self, message: String) {
        *self.warnings.entry(message).or_insert(0) += 1;
    }

    fn source_has(&self, table: &str) -> bool {
        self.schema.has_table(table)
    }

    fn read_source_rows(
        &mut self,
        table: &str,
        mut handle: impl FnMut(&mut Self, &SourceRow<'_>) -> Result<()>,
    ) -> Result<()> {
        let cols = self.schema.column_names(table);
        if cols.is_empty() {
            return Ok(());
        }
        let select_cols = cols
            .iter()
            .map(|c| qident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT {select_cols} FROM {}", qident(table));
        let source = self.source;
        let mut stmt = source.prepare(&sql).map_err(source_err)?;
        let mut rows = stmt.query([]).map_err(source_err)?;
        while let Some(row) = rows.next().map_err(source_err)? {
            let mut vals = Vec::with_capacity(cols.len());
            for index in 0..cols.len() {
                vals.push(row.get::<_, Value>(index).map_err(source_err)?);
            }
            if let Some(stats) = self.stats.get_mut(table) {
                stats.source_rows += 1;
            }
            let srow = SourceRow { cols: &cols, vals };
            handle(self, &srow)?;
        }
        Ok(())
    }

    fn fetch_target(
        &self,
        table: &str,
        columns: &[&str],
        pk: &[&str],
        pk_values: &[Value],
    ) -> Result<Option<Vec<Value>>> {
        let select_cols = columns
            .iter()
            .map(|c| qident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let where_sql = pk
            .iter()
            .enumerate()
            .map(|(index, col)| format!("{} = ?{}", qident(col), index + 1))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT {select_cols} FROM {} WHERE {where_sql} LIMIT 1",
            qident(table)
        );
        let mut stmt = self.tx.prepare_cached(&sql).map_err(target_err)?;
        let mut rows = stmt
            .query(params_from_iter(pk_values.iter()))
            .map_err(target_err)?;
        match rows.next().map_err(target_err)? {
            Some(row) => {
                let mut vals = Vec::with_capacity(columns.len());
                for index in 0..columns.len() {
                    vals.push(row.get::<_, Value>(index).map_err(target_err)?);
                }
                Ok(Some(vals))
            }
            None => Ok(None),
        }
    }

    fn insert_target(
        &self,
        table: &str,
        columns: &[&str],
        values: &[Value],
    ) -> rusqlite::Result<usize> {
        let cols = columns
            .iter()
            .map(|c| qident(c))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = (1..=columns.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO {} ({cols}) VALUES ({placeholders})",
            qident(table)
        );
        self.tx.execute(&sql, params_from_iter(values.iter()))
    }

    fn update_target(
        &self,
        table: &str,
        columns: &[&str],
        pk: &[&str],
        values: &[Value],
    ) -> rusqlite::Result<usize> {
        let mut set_clauses = Vec::new();
        let mut where_clauses = Vec::new();
        let mut binds: Vec<&Value> = Vec::new();
        for (index, col) in columns.iter().enumerate() {
            if pk.contains(col) {
                continue;
            }
            binds.push(&values[index]);
            set_clauses.push(format!("{} = ?{}", qident(col), binds.len()));
        }
        if set_clauses.is_empty() {
            return Ok(0);
        }
        for col in pk {
            let index = columns
                .iter()
                .position(|candidate| candidate == col)
                .ok_or_else(|| {
                    rusqlite::Error::InvalidParameterName(format!("missing pk column {col}"))
                })?;
            binds.push(&values[index]);
            where_clauses.push(format!("{} = ?{}", qident(col), binds.len()));
        }
        let sql = format!(
            "UPDATE {} SET {} WHERE {}",
            qident(table),
            set_clauses.join(", "),
            where_clauses.join(" AND ")
        );
        self.tx.execute(&sql, params_from_iter(binds))
    }

    fn pk_values_for(
        &self,
        table: &str,
        columns: &[&str],
        pk: &[&str],
        values: &[Value],
    ) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(pk.len());
        for col in pk {
            let index = columns
                .iter()
                .position(|candidate| candidate == col)
                .ok_or_else(|| {
                    migration_err(format!(
                        "internal table {table} has pk {col} outside its columns"
                    ))
                })?;
            out.push(values.get(index).cloned().unwrap_or(Value::Null));
        }
        Ok(out)
    }

    fn upsert_target_row(
        &mut self,
        table: &str,
        columns: &[&str],
        pk: &[&str],
        values: &[Value],
        derived: bool,
        existing_conflict: bool,
    ) -> Result<UpsertOutcome> {
        let pk_values = self.pk_values_for(table, columns, pk, values)?;
        let existing = self.fetch_target(table, columns, pk, &pk_values)?;
        if let Some(existing) = existing {
            if let Some(stats) = self.stats.get_mut(table) {
                stats.matched_existing += 1;
            }
            if existing == values {
                if let Some(stats) = self.stats.get_mut(table) {
                    stats.record_unchanged();
                }
                return Ok(UpsertOutcome {
                    existed: true,
                    _inserted: false,
                });
            }
            match self.update_target(table, columns, pk, values) {
                Ok(_) => {
                    if let Some(stats) = self.stats.get_mut(table) {
                        let conflict = existing_conflict && !derived;
                        stats.record_update(conflict, derived);
                    }
                    return Ok(UpsertOutcome {
                        existed: true,
                        _inserted: false,
                    });
                }
                Err(error) if is_unique_conflict(&error) => {
                    if let Some(stats) = self.stats.get_mut(table) {
                        stats.record_skip_conflict();
                    }
                    self.warn(format!("{table}: secondary unique conflict; row existing in target was left unchanged ({error})"));
                    return Ok(UpsertOutcome {
                        existed: true,
                        _inserted: false,
                    });
                }
                Err(error) => {
                    let ordinal = self.stats.get(table).map(|s| s.source_rows).unwrap_or(0);
                    return Err(migration_err(format!(
                        "failed to update {table} row #{ordinal}: {error}"
                    )));
                }
            }
        }
        match self.insert_target(table, columns, values) {
            Ok(_) => {
                if let Some(stats) = self.stats.get_mut(table) {
                    stats.record_insert(derived);
                }
                Ok(UpsertOutcome {
                    existed: false,
                    _inserted: true,
                })
            }
            Err(error) if is_unique_conflict(&error) => {
                if let Some(stats) = self.stats.get_mut(table) {
                    stats.record_skip_conflict();
                }
                self.warn(format!(
                    "{table}: secondary unique conflict; row skipped ({error})"
                ));
                Ok(UpsertOutcome {
                    existed: false,
                    _inserted: false,
                })
            }
            Err(error) => {
                let ordinal = self.stats.get(table).map(|s| s.source_rows).unwrap_or(0);
                Err(migration_err(format!(
                    "failed to insert {table} row #{ordinal}: {error}"
                )))
            }
        }
    }

    fn direct_fallback(
        &self,
        table: &str,
        column: &str,
        row: &SourceRow<'_>,
    ) -> Result<Option<Value>> {
        let fallback = match column {
            "encoding" => Some(Value::Text("none".to_string())),
            "subtitle" | "note" | "parent_id" | "prev_version_id" | "content_type" | "etag"
            | "owner" => Some(Value::Null),
            "revision" | "available" | "verified" | "epoch" | "closed" | "content_revision"
            | "record_revision" | "recorded_at" => Some(Value::Integer(0)),
            "mutation_id" | "origin_url_fold" | "fs_origin_fold" => {
                Some(Value::Text(String::new()))
            }
            "backend" => Some(Value::Text("d1".to_string())),
            "tag_fold" => row.text("tag").map(|tag| Value::Text(tag.to_lowercase())),
            _ => None,
        };
        if let Some(value) = fallback {
            return Ok(Some(value));
        }
        Err(migration_err(format!(
            "source table {table} row is missing required column {column}"
        )))
    }

    fn map_direct_row(
        &self,
        table: &str,
        spec: &TableSpec,
        row: &SourceRow<'_>,
    ) -> Result<Vec<Value>> {
        let mut values = Vec::with_capacity(spec.columns.len());
        for column in spec.columns {
            let value = match row.get(column) {
                Some(value) => value.clone(),
                None => self
                    .direct_fallback(table, column, row)?
                    .expect("fallback returned value"),
            };
            values.push(value);
        }
        Ok(values)
    }

    fn migrate_direct(&mut self, table: &str) -> Result<()> {
        if !self.source_has(table) {
            return Ok(());
        }
        let spec = target_spec(table)
            .ok_or_else(|| migration_err(format!("no target spec for {table}")))?;
        self.read_source_rows(table, |engine, row| {
            let values = engine.map_direct_row(table, spec, row)?;
            engine.upsert_target_row(table, spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }

    fn novel_fallback(
        &self,
        column: &str,
        row: &SourceRow<'_>,
        tags: &[String],
    ) -> Result<Option<Value>> {
        let lower = |name: &str| row.text(name).map(|text| Value::Text(text.to_lowercase()));
        let result = match column {
            "author_fold" => lower("author"),
            "title_fold" => lower("title"),
            "toc_url_fold" => lower("toc_url"),
            "sitename_fold" => lower("sitename"),
            "tags_fold" => Some(Value::Text(String::new())),
            "tags_sort" => Some(Value::Text(String::new())),
            "tags_json" => Some(Value::Text("[]".to_string())),
            "status_sort" => {
                let has_end =
                    row.integer("end").unwrap_or(0) != 0 || tags.iter().any(|tag| tag == "end");
                let has_404 = tags.iter().any(|tag| tag == "404");
                let has_suspend = row.integer("suspend").unwrap_or(0) != 0;
                let mut status = String::new();
                if has_end {
                    status.push_str("完結");
                }
                if has_end && has_404 {
                    status.push_str(", ");
                }
                if has_404 {
                    status.push_str("削除");
                }
                if (has_end || has_404) && has_suspend {
                    status.push_str(", ");
                }
                if has_suspend {
                    status.push_str("中断");
                }
                Some(Value::Text(status))
            }
            "extra_fields_yaml" => Some(
                row.get("extra_fields_json")
                    .cloned()
                    .unwrap_or_else(|| Value::Text("{}".to_string())),
            ),
            "extra_fields_json" => Some(Value::Text("{}".to_string())),
            "extra_fields_bytes" => Some(Value::Integer(2)),
            "novel_type" | "end" | "use_subdirectory" | "suspend" | "is_narou"
            | "convert_failure" | "requires_login" => Some(Value::Integer(0)),
            "new_arrivals_date" | "general_firstup" | "novelupdated_at" | "general_lastup"
            | "last_mail_date" | "last_check_date" | "ncode" | "ncode_fold" | "domain"
            | "domain_fold" | "general_all_no" | "length" | "login_session" | "attribute_tag" => {
                Some(Value::Null)
            }
            _ => None,
        };
        Ok(result)
    }

    fn migrate_novels(&mut self) -> Result<()> {
        let spec = target_spec("novels").expect("novels spec");
        let need_status = !self.schema.has_column("novels", "status_sort");
        let mut tag_map: HashMap<i64, Vec<String>> = HashMap::new();
        if need_status && self.source_has("novel_tags") {
            let source = self.source;
            let mut stmt = source
                .prepare("SELECT novel_id, tag FROM novel_tags ORDER BY novel_id, position")
                .map_err(source_err)?;
            let mut rows = stmt.query([]).map_err(source_err)?;
            while let Some(row) = rows.next().map_err(source_err)? {
                let id: i64 = row.get(0).map_err(source_err)?;
                let tag: String = row.get(1).map_err(source_err)?;
                tag_map.entry(id).or_default().push(tag);
            }
        }
        self.read_source_rows("novels", |engine, row| {
            let id = row
                .integer("id")
                .ok_or_else(|| migration_err("source novels row has non-integer id"))?;
            let tags = tag_map.get(&id).map(Vec::as_slice).unwrap_or(&[]);
            let mut values = Vec::with_capacity(spec.columns.len());
            for column in spec.columns {
                let value = match row.get(column) {
                    Some(value) => value.clone(),
                    None => engine.novel_fallback(column, row, tags)?.ok_or_else(|| {
                        migration_err(format!(
                            "source table novels row is missing required column {column}"
                        ))
                    })?,
                };
                values.push(value);
            }
            engine.upsert_target_row("novels", spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }
}

fn is_app_state_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed == "{}"
}

fn resolve_app_state_yaml(yaml: Option<&str>, json: &str) -> (String, bool) {
    if let Some(yaml) = yaml.filter(|value| !value.trim().is_empty())
        && !is_app_state_placeholder(yaml)
    {
        return (yaml.to_string(), false);
    }
    if !is_app_state_placeholder(json) {
        return (json.to_string(), true);
    }
    (
        yaml.filter(|value| !value.trim().is_empty())
            .unwrap_or("{}")
            .to_string(),
        false,
    )
}

fn parse_yaml_mapping(text: &str) -> Result<serde_yaml::Mapping> {
    if text.trim().is_empty() {
        return Ok(serde_yaml::Mapping::new());
    }
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(serde_yaml::Value::Mapping(map)) => Ok(map),
        Ok(serde_yaml::Value::Null) => Ok(serde_yaml::Mapping::new()),
        Ok(_) => Err(migration_err(
            "app_state inv/local_setting is not a YAML mapping",
        )),
        Err(error) => Err(migration_err(format!(
            "app_state inv/local_setting is not valid YAML: {error}"
        ))),
    }
}

fn parse_setting_yaml(text: &str) -> serde_yaml::Value {
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(value) => value,
        Err(_) => serde_yaml::Value::String(text.to_string()),
    }
}

fn merge_local_setting_map(
    base_yaml: Option<&str>,
    local: &BTreeMap<String, serde_yaml::Value>,
) -> Result<String> {
    let mut map = match base_yaml {
        Some(base) if !base.trim().is_empty() && !is_app_state_placeholder(base) => {
            parse_yaml_mapping(base)?
        }
        _ => serde_yaml::Mapping::new(),
    };
    for (key, value) in local {
        map.insert(serde_yaml::Value::String(key.clone()), value.clone());
    }
    serde_yaml::to_string(&serde_yaml::Value::Mapping(map)).map_err(|error| {
        migration_err(format!(
            "could not serialize merged local_setting YAML: {error}"
        ))
    })
}

fn is_worker_ineffective_setting(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "server-",
        "mail.",
        "send.",
        "hotentry",
        "logging.",
        "concurrency.",
        "difftool",
        "download.narou-api.",
        "default_args.",
        "s3.",
    ];
    const NAMES: &[&str] = &[
        "aozoraepub3dir",
        "color-parser",
        "convert.add-dc-subject-to-epub",
        "convert.copy-to",
        "convert.copy-to-grouping",
        "convert.copy-zip-to",
        "convert.dc-subject-exclude-tags",
        "convert.inspect",
        "convert.epub-engine",
        "convert.section-cache",
        "convert.make-zip",
        "convert.multi-device",
        "convert.no-mobi",
        "convert.no-open",
        "convert.no-zip",
        "device",
        "download.choices-of-digest-options",
        "filename-length-limit",
        "folder",
        "folder-length-limit",
        "logging",
        "multiple-delimiter",
        "narou-compat",
        "no-color",
        "normalize-filename",
        "self-update.variant",
        "sqlite.mirror-files",
        "time-zone",
        "update.max-parallel-domains",
    ];
    if name
        .strip_prefix("default.")
        .or_else(|| name.strip_prefix("force."))
        == Some("enable_inspect")
    {
        return true;
    }
    PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix) && name != "server-max-targets-per-request")
        || NAMES.contains(&name)
}

fn worker_setting_semantic_note(key: &str) -> Option<&'static str> {
    match key {
        "queue.max-retries" => Some(
            "Worker は Cloudflare Queues の配信上限にクランプして保存していました。値はそのまま保持しますが、Native の再試行回数として解釈されます。",
        ),
        "convert.keep-txt" => Some(
            "Worker では既定で変換テキストを保存しませんでした (cloudflare-side default)。値は保持しますが Native の既定とは意味が異なる場合があります。",
        ),
        "economy" => Some(
            "Worker では主に nosave_diff のみが効きました。Native では cleanup_temp / send_delete 等も解釈されます。",
        ),
        "narou-compat" => Some(
            "Worker/D1 には切替対象が無い設定です。値は保持されますが Native の互換モードへは自動適用しません。",
        ),
        _ if key.starts_with("s3.") => Some(
            "Worker では非表示・未使用だった S3 設定です。Native の S3 バックエンドはこの設定を読みます。値は保持されますが内容を確認してください。",
        ),
        _ if is_worker_ineffective_setting(key) => Some(
            "Worker では実行経路が無い (native 専用) 設定です。値は保持されますが Worker 時代の既定値・未使用値の可能性があります。",
        ),
        _ => None,
    }
}

fn semantic_app_state_note(scope: &str, key: &str) -> Option<&'static str> {
    match scope {
        "inv" => match key {
            "content_backend" => Some(
                "Worker の本文バックエンド状態 (d1/migrating/s3)。Native は移行済み content_objects を参照し、新規設定は s3.content-backend です。値は保持します。",
            ),
            "asset_backend" => Some(
                "Worker の挿絵バックエンド状態 (d1/s3)。Native は設定 s3.asset-backend を参照します。値は保持します。",
            ),
            "transfer_library_id" | "transfer_gate_binding_bootstrap_v1" => Some(
                "Worker の transfer 初期化/ライブラリ識別状態。Native では未使用です。値は保持します。",
            ),
            "work_type_attributes_v2" => Some(
                "Worker の属性タグ初期化マーカー。Native は独自の初期化経路を使うため未使用です。値は保持します。",
            ),
            "section_hash_cache" => Some(
                "Worker の派生セクションハッシュキャッシュ。Native では未使用です。値は保持します。",
            ),
            "object_migration"
            | "object_migration_lock"
            | "illustration_migration"
            | "migrate_content"
            | "content_migration" => {
                Some("Worker の移行マーカー/カーソル。Native では未使用です。値は保持します。")
            }
            "ordinary_removal_cursor" | "creation_release_cursor" => {
                Some("Worker スケジューラの内部カーソル。Native では未使用です。値は保持します。")
            }
            _ => None,
        },
        "local" => worker_setting_semantic_note(key),
        "global" => Some(
            "Worker の Global 設定行です。Native は Global 設定を ~/.narousetting/global_setting.yaml ファイルのみから読むため、この行は保持されますが自動適用されません。",
        ),
        "global_replace" => Some(
            "Worker の置換設定行です。Native はライブラリ直下の replace.txt を読むため、この行は保持されますが自動適用されません。",
        ),
        _ => None,
    }
}

impl<'a> Engine<'a> {
    fn collect_local_settings(&self) -> Result<(u64, BTreeMap<String, serde_yaml::Value>)> {
        let mut map = BTreeMap::new();
        let mut count = 0u64;
        if !self.source_has("app_state") {
            return Ok((count, map));
        }
        let has_yaml = self.schema.has_column("app_state", "value_yaml");
        let sql = if has_yaml {
            "SELECT key, value_json, value_yaml FROM app_state WHERE scope = 'local' ORDER BY key"
        } else {
            "SELECT key, value_json FROM app_state WHERE scope = 'local' ORDER BY key"
        };
        let source = self.source;
        let mut stmt = source.prepare(sql).map_err(source_err)?;
        let mut rows = stmt.query([]).map_err(source_err)?;
        while let Some(row) = rows.next().map_err(source_err)? {
            let key: String = row.get(0).map_err(source_err)?;
            let json: String = row.get(1).map_err(source_err)?;
            let yaml: Option<String> = if has_yaml {
                row.get(2).map_err(source_err)?
            } else {
                None
            };
            let (text, _) = resolve_app_state_yaml(yaml.as_deref(), &json);
            map.insert(key, parse_setting_yaml(&text));
            count += 1;
        }
        Ok((count, map))
    }

    fn migrate_app_state(&mut self) -> Result<()> {
        if !self.source_has("app_state") {
            return Ok(());
        }
        let (local_count, local_map) = self.collect_local_settings()?;
        self.derived.local_setting_rows_merged = local_count;
        let mut source_local_setting_seen = false;
        self.read_source_rows("app_state", |engine, row| {
            let scope = row
                .text("scope")
                .ok_or_else(|| migration_err("source app_state row has non-text scope"))?
                .to_string();
            let key = row
                .text("key")
                .ok_or_else(|| migration_err("source app_state row has non-text key"))?
                .to_string();
            let json_text = match row.get("value_json") {
                Some(Value::Text(text)) => text.clone(),
                Some(Value::Null) | None => "{}".to_string(),
                Some(other) => {
                    return Err(migration_err(format!(
                        "source app_state row has unexpected value_json type {}",
                        value_kind(other)
                    )));
                }
            };
            let yaml_source = row.text("value_yaml");
            let (mut yaml, fallback_used) = resolve_app_state_yaml(yaml_source, &json_text);
            if fallback_used {
                engine.derived.app_state_value_yaml_fallbacks += 1;
            }
            if scope == "inv" && key == "local_setting" {
                source_local_setting_seen = true;
                if !local_map.is_empty() {
                    yaml = merge_local_setting_map(Some(&yaml), &local_map)?;
                }
            }
            if scope == "global" {
                engine.derived.global_scope_rows_preserved += 1;
            }
            if let Some(note) = semantic_app_state_note(&scope, &key) {
                engine
                    .semantic_settings
                    .insert((scope.clone(), key.clone()), note);
            }
            let values = [
                Value::Text(scope),
                Value::Text(key),
                Value::Text(json_text),
                Value::Text(yaml),
            ];
            engine.upsert_target_row(
                "app_state",
                &["scope", "key", "value_json", "value_yaml"],
                &["scope", "key"],
                &values,
                false,
                true,
            )?;
            Ok(())
        })?;
        if !local_map.is_empty() && !source_local_setting_seen {
            let existing_yaml: Option<String> = self
                .tx
                .query_row(
                    "SELECT value_yaml FROM app_state WHERE scope = 'inv' AND key = 'local_setting'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(target_err)?;
            let merged = merge_local_setting_map(existing_yaml.as_deref(), &local_map)?;
            let values = [
                Value::Text("inv".to_string()),
                Value::Text("local_setting".to_string()),
                Value::Text("{}".to_string()),
                Value::Text(merged),
            ];
            self.upsert_target_row(
                "app_state",
                &["scope", "key", "value_json", "value_yaml"],
                &["scope", "key"],
                &values,
                true,
                false,
            )?;
            self.derived.local_setting_synthesized = true;
        }
        Ok(())
    }

    fn migrate_section_bodies(&mut self) -> Result<()> {
        if !self.source_has("section_bodies") {
            return Ok(());
        }
        let spec = target_spec("section_bodies").expect("section_bodies spec");
        self.read_source_rows("section_bodies", |engine, row| {
            let mut values = Vec::with_capacity(spec.columns.len());
            let encoding = row.text("encoding").unwrap_or("none");
            for column in spec.columns {
                let value = match row.get(column) {
                    Some(value) => value.clone(),
                    None if *column == "encoding" => Value::Text("none".to_string()),
                    None if *column == "crc32" => {
                        let data = row.get("data").ok_or_else(|| migration_err("section_bodies row missing data"))?;
                        let bytes = match data {
                            Value::Blob(bytes) => bytes.clone(),
                            Value::Text(text) => text.as_bytes().to_vec(),
                            other => return Err(migration_err(format!(
                                "section_bodies row has non-binary data ({})", value_kind(other)
                            ))),
                        };
                        let parsed = ObjectEncoding::parse(encoding)?;
                        let payload = crate::platform::decompress_object_payload(&bytes, parsed)?;
                        Value::Integer(crate::platform::object_crc32(&payload) as i64)
                    }
                    None => engine.direct_fallback("section_bodies", column, row)?.ok_or_else(|| {
                        migration_err(format!("source table section_bodies row is missing required column {column}"))
                    })?,
                };
                values.push(value);
            }
            engine.upsert_target_row("section_bodies", spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }

    fn migrate_sections(&mut self, table: &str) -> Result<()> {
        if !self.source_has(table) {
            return Ok(());
        }
        let spec = target_spec(table).expect("section spec");
        self.read_source_rows(table, |engine, row| {
            let body_hash = match row.get("body_hash") {
                Some(Value::Blob(bytes)) => Value::Blob(bytes.clone()),
                Some(Value::Text(text)) => Value::Blob(text.as_bytes().to_vec()),
                Some(Value::Null) | None => {
                    if let Some(body) = row.text("body_yaml") {
                        let expected_hash = Sha256::digest(body.as_bytes()).to_vec();
                        let existed: bool = engine
                            .tx
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM section_bodies WHERE body_hash = ?1)",
                                [&expected_hash],
                                |row| row.get(0),
                            )
                            .map_err(target_err)?;
                        let hashes =
                            crate::native::sqlite::content::store_bodies(engine.tx, &[body])?;
                        if !existed {
                            engine.derived.section_bodies_derived_from_body_yaml += 1;
                            if let Some(stats) = engine.stats.get_mut("section_bodies") {
                                stats.inserted += 1;
                                stats.derived_inserted += 1;
                            }
                        }
                        Value::Blob(hashes.into_iter().next().unwrap_or(expected_hash))
                    } else {
                        Value::Null
                    }
                }
                Some(other) => {
                    return Err(migration_err(format!(
                        "source table {table} body_hash has unexpected type {}",
                        value_kind(other)
                    )));
                }
            };
            let mut values = Vec::with_capacity(spec.columns.len());
            for column in spec.columns {
                let value = if *column == "body_hash" {
                    body_hash.clone()
                } else if let Some(value) = row.get(column) {
                    value.clone()
                } else {
                    engine.direct_fallback(table, column, row)?.ok_or_else(|| {
                        migration_err(format!(
                            "source table {table} row is missing required column {column}"
                        ))
                    })?
                };
                values.push(value);
            }
            engine.upsert_target_row(table, spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }

    fn migrate_novel_versions(&mut self) -> Result<()> {
        self.migrate_direct("novel_versions")
    }
}

impl<'a> Engine<'a> {
    fn fetch_target_chunks(&self, object_key: &str) -> Result<Vec<Vec<u8>>> {
        let mut stmt = self
            .tx
            .prepare_cached("SELECT data FROM object_chunks WHERE object_key = ?1 ORDER BY seq")
            .map_err(target_err)?;
        let mut rows = stmt.query([object_key]).map_err(target_err)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(target_err)? {
            let value: Value = row.get(0).map_err(target_err)?;
            match value {
                Value::Blob(bytes) => out.push(bytes),
                other => {
                    return Err(migration_err(format!(
                        "target object_chunks row for {object_key} has non-binary data ({})",
                        value_kind(&other)
                    )));
                }
            }
        }
        Ok(out)
    }

    fn replace_target_chunks(&mut self, object_key: &str, chunks: &[Vec<u8>]) -> Result<()> {
        self.tx
            .execute(
                "DELETE FROM object_chunks WHERE object_key = ?1",
                [object_key],
            )
            .map_err(target_err)?;
        for (index, chunk) in chunks.iter().enumerate() {
            self.tx
                .execute(
                    "INSERT INTO object_chunks (object_key, seq, data) VALUES (?1, ?2, ?3)",
                    rusqlite::params![object_key, index as i64, chunk.as_slice()],
                )
                .map_err(target_err)?;
        }
        self.derived_chunks_inserted += chunks.len() as u64;
        Ok(())
    }

    fn collect_source_chunk_bytes(&self, object_key: &str) -> Result<Vec<u8>> {
        let mut stmt = self
            .source
            .prepare_cached("SELECT data FROM object_chunks WHERE object_key = ?1 ORDER BY seq")
            .map_err(source_err)?;
        let mut rows = stmt.query([object_key]).map_err(source_err)?;
        let mut bytes = Vec::new();
        while let Some(row) = rows.next().map_err(source_err)? {
            let value: Value = row.get(0).map_err(source_err)?;
            match value {
                Value::Blob(data) => bytes.extend_from_slice(&data),
                Value::Text(text) => bytes.extend_from_slice(text.as_bytes()),
                other => {
                    return Err(migration_err(format!(
                        "source object_chunks row for {object_key} has unsupported data type {}",
                        value_kind(&other)
                    )));
                }
            }
        }
        Ok(bytes)
    }

    fn migrate_objects(&mut self) -> Result<()> {
        let has_chunks = self.source_has("object_chunks");
        if has_chunks {
            let count: i64 = self
                .source
                .query_row("SELECT COUNT(*) FROM object_chunks", [], |row| row.get(0))
                .map_err(source_err)?;
            if let Some(stats) = self.stats.get_mut("object_chunks") {
                stats.source_rows = u64::try_from(count).unwrap_or(0);
            }
        }
        if !self.source_has("objects") {
            return Ok(());
        }
        let has_crc32 = self.schema.has_column("objects", "crc32");
        let data_decl = self.schema.declared_type("objects", "data");
        let legacy_text = !has_crc32
            || is_text_decl(data_decl)
            || (has_chunks && is_text_decl(self.schema.declared_type("object_chunks", "data")));
        let source_has_generation = self.schema.has_column("objects", "generation");
        let spec = target_spec("objects").expect("objects spec");
        let result = self.read_source_rows("objects", |engine, row| {
            let object_key = row
                .text("object_key")
                .ok_or_else(|| migration_err("source objects row has non-text object_key"))?
                .to_string();
            let size = row
                .integer("size")
                .ok_or_else(|| migration_err(format!("source objects row {object_key} has non-integer size")))?;
            if size < 0 {
                return Err(migration_err(format!("source objects row {object_key} has negative size")));
            }
            let updated_at = row
                .get("updated_at")
                .cloned()
                .ok_or_else(|| migration_err(format!("source objects row {object_key} is missing updated_at")))?;
            let content_type = row.get("content_type").cloned().unwrap_or(Value::Null);
            let encoding_text = row.text("encoding").unwrap_or("none");
            let encoding = ObjectEncoding::parse(encoding_text).map_err(|error| {
                migration_err(format!("source objects row {object_key}: {error}"))
            })?;
            let mut converted_legacy_text = false;
            let stored: Vec<u8> = match row.get("data") {
                Some(Value::Blob(bytes)) => bytes.clone(),
                Some(Value::Text(text)) => {
                    if legacy_text {
                        converted_legacy_text = true;
                        base64::engine::general_purpose::STANDARD
                            .decode(text.as_bytes())
                            .map_err(|error| migration_err(format!(
                                "source objects row {object_key}: invalid legacy base64 payload: {error}"
                            )))?
                    } else {
                        return Err(migration_err(format!(
                            "source objects row {object_key}: data is TEXT in a binary objects schema"
                        )));
                    }
                }
                Some(Value::Null) | None => {
                    if !has_chunks {
                        return Err(migration_err(format!(
                            "source objects row {object_key}: data is NULL and object_chunks is missing"
                        )));
                    }
                    let bytes = engine.collect_source_chunk_bytes(&object_key)?;
                    let chunks_are_text = {
                        let mut stmt = engine
                            .source
                            .prepare_cached("SELECT data FROM object_chunks WHERE object_key = ?1 ORDER BY seq")
                            .map_err(source_err)?;
                        let mut rows = stmt.query([object_key.as_str()]).map_err(source_err)?;
                        let mut any_text = false;
                        while let Some(row) = rows.next().map_err(source_err)? {
                            let value: Value = row.get(0).map_err(source_err)?;
                            if matches!(value, Value::Text(_)) { any_text = true; }
                        }
                        any_text
                    };
                    if legacy_text && chunks_are_text {
                        converted_legacy_text = true;
                        base64::engine::general_purpose::STANDARD
                            .decode(&bytes)
                            .map_err(|error| migration_err(format!(
                                "source objects row {object_key}: invalid legacy chunked base64 payload: {error}"
                            )))?
                    } else {
                        bytes
                    }
                }
                Some(other) => return Err(migration_err(format!(
                    "source objects row {object_key}: unsupported data type {}",
                    value_kind(other)
                ))),
            };
            let payload = crate::platform::decompress_object_payload(&stored, encoding).map_err(|error| {
                migration_err(format!("source objects row {object_key}: {error}"))
            })?;
            if payload.len() as i64 != size {
                return Err(migration_err(format!(
                    "source objects row {object_key}: size mismatch (declared {size}, decoded {})",
                    payload.len()
                )));
            }
            let computed_crc = crate::platform::object_crc32(&payload);
            if let Some(crc_value) = row.get("crc32")
                && !matches!(crc_value, Value::Null)
            {
                    let declared = value_as_i64(crc_value).ok_or_else(|| {
                        migration_err(format!("source objects row {object_key}: crc32 is not an integer"))
                    })?;
                    if declared as u32 != computed_crc {
                        return Err(migration_err(format!(
                            "source objects row {object_key}: crc32 mismatch (declared {declared:08x}, decoded {computed_crc:08x})"
                        )));
                    }
            }
            let generation = match row.get("generation") {
                Some(Value::Text(text)) if source_has_generation => text.clone(),
                Some(Value::Null) | None => {
                    engine.derived.objects_generation_derived += 1;
                    derive_object_generation(&object_key)
                }
                Some(other) => return Err(migration_err(format!(
                    "source objects row {object_key}: generation has unexpected type {}",
                    value_kind(other)
                ))),
            };
            if converted_legacy_text {
                engine.derived.objects_converted_from_legacy_text += 1;
            }
            engine.object_generations.insert(object_key.clone(), generation.clone());
            let chunk_bytes = OBJECT_CHUNK_BYTES;
            let (data_value, chunks): (Value, Vec<Vec<u8>>) = if stored.len() > chunk_bytes {
                (
                    Value::Null,
                    stored.chunks(chunk_bytes).map(|chunk| chunk.to_vec()).collect(),
                )
            } else {
                (Value::Blob(stored), Vec::new())
            };
            let values = vec![
                Value::Text(object_key.clone()),
                Value::Integer(size),
                updated_at,
                content_type,
                Value::Text(encoding.as_str().to_string()),
                Value::Integer(computed_crc as i64),
                data_value,
                Value::Text(generation),
            ];
            debug_assert_eq!(values.len(), spec.columns.len());
            let pk_values = vec![Value::Text(object_key.clone())];
            let existing = engine.fetch_target("objects", spec.columns, spec.pk, &pk_values)?;
            let Some(existing) = existing else {
                match engine.insert_target("objects", spec.columns, &values) {
                    Ok(_) => {}
                    Err(error) if is_unique_conflict(&error) => {
                        if let Some(stats) = engine.stats.get_mut("objects") { stats.record_skip_conflict(); }
                        engine.warn(format!("objects: unique conflict skipped ({error})"));
                        return Ok(());
                    }
                    Err(error) => return Err(migration_err(format!(
                        "failed to insert objects row for {object_key}: {error}"
                    ))),
                }
                if let Some(stats) = engine.stats.get_mut("objects") { stats.record_insert(false); }
                if !chunks.is_empty() {
                    for (index, chunk) in chunks.iter().enumerate() {
                        engine.tx.execute(
                            "INSERT INTO object_chunks (object_key, seq, data) VALUES (?1, ?2, ?3)",
                            rusqlite::params![object_key.as_str(), index as i64, chunk.as_slice()],
                        ).map_err(target_err)?;
                    }
                    engine.derived_chunks_inserted += chunks.len() as u64;
                }
                engine.normalized_chunks_total += chunks.len() as u64;
                return Ok(());
            };
            if let Some(stats) = engine.stats.get_mut("objects") { stats.matched_existing += 1; }
            let existing_chunks = engine.fetch_target_chunks(&object_key)?;
            let row_equal = existing == values;
            let chunks_equal = existing_chunks == chunks;
            if row_equal && chunks_equal {
                if let Some(stats) = engine.stats.get_mut("objects") { stats.record_unchanged(); }
                engine.derived_chunks_unchanged += chunks.len() as u64;
                engine.normalized_chunks_total += chunks.len() as u64;
                return Ok(());
            }
            if !row_equal {
                match engine.update_target("objects", spec.columns, spec.pk, &values) {
                    Ok(_) => {}
                    Err(error) if is_unique_conflict(&error) => {
                        if let Some(stats) = engine.stats.get_mut("objects") { stats.record_skip_conflict(); }
                        engine.warn(format!("objects: unique conflict skipped ({error})"));
                        return Ok(());
                    }
                    Err(error) => return Err(migration_err(format!(
                        "failed to update objects row for {object_key}: {error}"
                    ))),
                }
            }
            if !chunks_equal {
                engine.replace_target_chunks(&object_key, &chunks)?;
            } else {
                // Chunk rows already match the normalized layout.
                engine.derived_chunks_unchanged += chunks.len() as u64;
            }
            if let Some(stats) = engine.stats.get_mut("objects") { stats.record_update(true, false); }
            engine.normalized_chunks_total += chunks.len() as u64;
            Ok(())
        });
        result?;
        if let Some(stats) = self.stats.get_mut("object_chunks") {
            stats.inserted = self.derived_chunks_inserted;
            stats.unchanged = self.derived_chunks_unchanged;
            stats.skipped = self.derived_chunks_unchanged;
            stats.note = Some("object_chunks は objects の正規化 (512 KiB 以下は inline、超える場合は 512 KiB 分割) から導出。元の chunk 行数とは分割境界が異なる場合があります。".to_string());
        }
        Ok(())
    }

    fn migrate_transfer_object_refs(&mut self) -> Result<()> {
        if !self.source_has("transfer_object_refs") {
            return Ok(());
        }
        let spec = target_spec("transfer_object_refs").expect("refs spec");
        self.read_source_rows("transfer_object_refs", |engine, row| {
            let mut values = Vec::with_capacity(spec.columns.len());
            for column in spec.columns {
                let value = match row.get(column) {
                    Some(Value::Null) | None if *column == "blob_generation" => {
                        let blob_key = row.text("blob_key").unwrap_or("");
                        let generation = engine
                            .object_generations
                            .get(blob_key)
                            .cloned()
                            .unwrap_or_default();
                        Value::Text(generation)
                    }
                    Some(value) => value.clone(),
                    None => engine.direct_fallback("transfer_object_refs", column, row)?.ok_or_else(|| {
                        migration_err(format!("source table transfer_object_refs row is missing required column {column}"))
                    })?,
                };
                values.push(value);
            }
            engine.upsert_target_row("transfer_object_refs", spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }

    fn migrate_transfer_verified_objects(&mut self) -> Result<()> {
        if !self.source_has("transfer_verified_objects") {
            return Ok(());
        }
        let spec = target_spec("transfer_verified_objects").expect("verified spec");
        self.read_source_rows("transfer_verified_objects", |engine, row| {
            let mut values = Vec::with_capacity(spec.columns.len());
            for column in spec.columns {
                let value = match row.get(column) {
                    Some(Value::Null) | None if *column == "generation" => {
                        let blob_key = row.text("blob_key").unwrap_or("");
                        let generation = engine
                            .object_generations
                            .get(blob_key)
                            .cloned()
                            .unwrap_or_default();
                        Value::Text(generation)
                    }
                    Some(value) => value.clone(),
                    None => engine.direct_fallback("transfer_verified_objects", column, row)?.ok_or_else(|| {
                        migration_err(format!("source table transfer_verified_objects row is missing required column {column}"))
                    })?,
                };
                values.push(value);
            }
            engine.upsert_target_row("transfer_verified_objects", spec.columns, spec.pk, &values, false, true)?;
            Ok(())
        })
    }

    fn migrate_novel_id_sequence(&mut self) -> Result<()> {
        let source = self.source;
        let source_present = self.source_has("novel_id_sequence");
        let mut source_next: Option<i64> = None;
        if source_present {
            let mut stmt = source
                .prepare("SELECT id, next_id FROM novel_id_sequence ORDER BY id")
                .map_err(source_err)?;
            let mut rows = stmt.query([]).map_err(source_err)?;
            let mut count = 0u64;
            while let Some(row) = rows.next().map_err(source_err)? {
                let id: i64 = row.get(0).map_err(source_err)?;
                let next_id: i64 = row.get(1).map_err(source_err)?;
                if id != 1 {
                    return Err(migration_err(format!(
                        "source table novel_id_sequence has unexpected id {id}; only id=1 is supported"
                    )));
                }
                source_next = Some(next_id);
                count += 1;
            }
            if count > 1 {
                return Err(migration_err(
                    "source table novel_id_sequence has duplicate id=1 rows",
                ));
            }
            if let Some(stats) = self.stats.get_mut("novel_id_sequence") {
                stats.source_rows = count;
            }
        }
        let max_source_novel: i64 = source
            .query_row("SELECT COALESCE(MAX(id), 0) FROM novels", [], |row| {
                row.get(0)
            })
            .map_err(source_err)?;
        let target_max_novel: i64 = self
            .tx
            .query_row("SELECT COALESCE(MAX(id), 0) FROM novels", [], |row| {
                row.get(0)
            })
            .map_err(target_err)?;
        let max_source_res: i64 = if self.schema.has_column("novel_id_reservations", "id") {
            source
                .query_row(
                    "SELECT COALESCE(MAX(id), 0) FROM novel_id_reservations",
                    [],
                    |row| row.get(0),
                )
                .map_err(source_err)?
        } else {
            0
        };
        let max_target_res: i64 = self
            .tx
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM novel_id_reservations",
                [],
                |row| row.get(0),
            )
            .map_err(target_err)?;
        let target_existing: Option<i64> = self
            .tx
            .query_row(
                "SELECT next_id FROM novel_id_sequence WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(target_err)?;
        let source_base = source_next.unwrap_or(1).max(1);
        let desired = source_base
            .max(target_existing.unwrap_or(1).max(1))
            .max(max_source_novel.saturating_add(1))
            .max(target_max_novel.saturating_add(1))
            .max(max_source_res.saturating_add(1))
            .max(max_target_res.saturating_add(1))
            .max(1);
        if source_next.is_some_and(|next| desired > next) {
            self.warn(format!(
                "novel_id_sequence の next_id を {} から {} に引き上げました (既存 ID / 予約 ID との衝突防止)",
                source_next.unwrap_or(1),
                desired
            ));
        }
        if let Some(stats) = self.stats.get_mut("novel_id_sequence") {
            stats.note = Some(format!(
                "next_id は既存 Novel ID・予約 ID と衝突しないよう max(source next_id, existing target next_id, max ids + 1) = {desired} に設定"
            ));
        }
        let values = [Value::Integer(1), Value::Integer(desired)];
        self.upsert_target_row(
            "novel_id_sequence",
            &["id", "next_id"],
            &["id"],
            &values,
            !source_present,
            false,
        )?;
        Ok(())
    }

    fn validate_section_body_refs(&self) -> Result<()> {
        for table in ["novel_sections", "novel_version_sections"] {
            let sql = format!(
                "SELECT COUNT(*) FROM {table} s WHERE s.body_hash IS NOT NULL AND NOT EXISTS (SELECT 1 FROM section_bodies b WHERE b.body_hash = s.body_hash)"
            );
            let missing: i64 = self
                .tx
                .query_row(&sql, [], |row| row.get(0))
                .map_err(target_err)?;
            if missing > 0 {
                return Err(migration_err(format!(
                    "{table}: {missing} row(s) reference a section_bodies hash that is missing from the source/target"
                )));
            }
        }
        Ok(())
    }

    fn check_foreign_keys(&self) -> Result<()> {
        let mut stmt = self
            .tx
            .prepare("PRAGMA foreign_key_check")
            .map_err(target_err)?;
        let mut rows = stmt.query([]).map_err(target_err)?;
        if let Some(row) = rows.next().map_err(target_err)? {
            let table: String = row.get(0).map_err(target_err)?;
            let parent: String = row.get(2).map_err(target_err)?;
            let mut count = 1u64;
            while rows.next().map_err(target_err)?.is_some() {
                count += 1;
            }
            return Err(migration_err(format!(
                "foreign key check failed after migration: {count} violation(s), first in table {table} referencing {parent}; transaction rolled back"
            )));
        }
        Ok(())
    }

    fn migrate_all(&mut self) -> Result<()> {
        self.migrate_novels()?;
        self.migrate_direct("novel_tags")?;
        self.migrate_direct("frozen_novels")?;
        self.migrate_app_state()?;
        self.migrate_direct("novel_outputs")?;
        self.migrate_novel_versions()?;
        self.migrate_section_bodies()?;
        self.migrate_sections("novel_sections")?;
        self.migrate_sections("novel_version_sections")?;
        self.migrate_direct("novel_version_diffs")?;
        self.migrate_objects()?;
        self.migrate_transfer_object_refs()?;
        self.migrate_transfer_verified_objects()?;
        self.migrate_direct("transfer_stage_ledger")?;
        self.migrate_direct("legacy_object_retirements")?;
        self.migrate_direct("content_objects")?;
        self.migrate_direct("content_garbage")?;
        self.migrate_direct("content_deletions")?;
        self.migrate_direct("novel_gate_bindings")?;
        self.migrate_direct("novel_access_gates")?;
        self.migrate_direct("novel_reader_leases")?;
        self.migrate_direct("native_gate_handoffs")?;
        self.migrate_direct("fs_gate_handoffs")?;
        self.migrate_direct("novel_revisions")?;
        self.migrate_direct("novel_id_reservations")?;
        self.migrate_novel_id_sequence()?;
        self.validate_section_body_refs()?;
        self.check_foreign_keys()?;
        Ok(())
    }
}

struct SavedTrigger {
    name: String,
    sql: String,
}

fn save_triggers(tx: &Transaction<'_>) -> Result<Vec<SavedTrigger>> {
    let mut stmt = tx
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND sql IS NOT NULL ORDER BY name")
        .map_err(target_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(SavedTrigger {
                name: row.get(0)?,
                sql: row.get(1)?,
            })
        })
        .map_err(target_err)?;
    let mut triggers = Vec::new();
    for row in rows {
        triggers.push(row.map_err(target_err)?);
    }
    Ok(triggers)
}

fn trigger_names(tx: &Transaction<'_>) -> Result<BTreeSet<String>> {
    let mut stmt = tx
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
        .map_err(target_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(target_err)?;
    let mut names = BTreeSet::new();
    for row in rows {
        names.insert(row.map_err(target_err)?);
    }
    Ok(names)
}

struct EngineOutcome {
    stats: BTreeMap<String, TableStats>,
    warnings: BTreeMap<String, u64>,
    semantic: BTreeMap<(String, String), &'static str>,
    derived: DerivedStateReport,
    source_present: BTreeMap<String, bool>,
}

fn run_engine(
    conn: &mut Connection,
    source: &Connection,
    schema: &SourceSchema,
) -> Result<EngineOutcome> {
    let mut source_present = BTreeMap::new();
    let mut stats = BTreeMap::new();
    for spec in TARGET_SPECS {
        source_present.insert(spec.name.to_string(), schema.has_table(spec.name));
        let count: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", qident(spec.name)),
                [],
                |row| row.get(0),
            )
            .map_err(target_err)?;
        stats.insert(
            spec.name.to_string(),
            TableStats {
                target_rows_before: u64::try_from(count).unwrap_or(0),
                ..Default::default()
            },
        );
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(target_err)?;
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;")
        .map_err(target_err)?;
    let triggers = save_triggers(&tx)?;
    for trigger in &triggers {
        tx.execute_batch(&format!("DROP TRIGGER {}", qident(&trigger.name)))
            .map_err(|error| {
                migration_err(format!(
                    "failed to disable target trigger {} for migration: {error}",
                    trigger.name
                ))
            })?;
    }
    let mut engine = Engine {
        tx: &tx,
        source,
        schema,
        stats,
        warnings: BTreeMap::new(),
        semantic_settings: BTreeMap::new(),
        derived: DerivedStateReport::default(),
        object_generations: HashMap::new(),
        derived_chunks_inserted: 0,
        derived_chunks_unchanged: 0,
        normalized_chunks_total: 0,
    };
    engine.migrate_all()?;
    for spec in TARGET_SPECS {
        let count: i64 = tx
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", qident(spec.name)),
                [],
                |row| row.get(0),
            )
            .map_err(target_err)?;
        if let Some(table_stats) = engine.stats.get_mut(spec.name) {
            table_stats.target_rows_after = u64::try_from(count).unwrap_or(0);
        }
    }
    let normalized_chunks = engine.normalized_chunks_total;
    if let Some(chunk_stats) = engine.stats.get_mut("object_chunks") {
        chunk_stats.target_only_override = Some(
            chunk_stats
                .target_rows_after
                .saturating_sub(normalized_chunks),
        );
    }
    for trigger in &triggers {
        tx.execute_batch(&trigger.sql).map_err(|error| {
            migration_err(format!(
                "failed to restore target trigger {}: {error}",
                trigger.name
            ))
        })?;
    }
    let expected_names: BTreeSet<String> = triggers
        .iter()
        .map(|trigger| trigger.name.clone())
        .collect();
    let actual_names = trigger_names(&tx)?;
    if actual_names != expected_names {
        return Err(migration_err(
            "target trigger set changed during migration; rolled back",
        ));
    }
    let outcome = EngineOutcome {
        stats: std::mem::take(&mut engine.stats),
        warnings: std::mem::take(&mut engine.warnings),
        semantic: std::mem::take(&mut engine.semantic_settings),
        derived: engine.derived.clone(),
        source_present,
    };
    drop(engine);
    tx.commit()
        .map_err(|error| migration_err(format!("commit failed; migration rolled back: {error}")))?;
    Ok(outcome)
}

fn read_target_version(path: &Path) -> Option<i64> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() == 0 {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .ok()
}

fn check_target_header(path: &Path) -> Result<()> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(migration_err(format!(
                "cannot inspect target {}: {error}",
                path.display()
            )));
        }
    };
    if metadata.is_dir() {
        return Err(migration_err(format!(
            "target {} is a directory",
            path.display()
        )));
    }
    if metadata.len() == 0 {
        return Ok(());
    }
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|error| {
        migration_err(format!("cannot open target {}: {error}", path.display()))
    })?;
    let mut header = [0u8; 16];
    file.read_exact(&mut header).map_err(|error| {
        migration_err(format!("cannot read target {}: {error}", path.display()))
    })?;
    if &header != SQLITE_MAGIC {
        return Err(migration_err(format!(
            "target database {} is not a SQLite database (missing SQLite header)",
            path.display()
        )));
    }
    Ok(())
}

fn shadow_copy_target(source: &Path, dest: &Path) -> Result<()> {
    let conn = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        migration_err(format!(
            "target database {} cannot be opened read-only for --dry-run: {error}",
            source.display()
        ))
    })?;
    let _ = conn.busy_timeout(Duration::from_secs(30));
    let dest_text = dest.to_string_lossy().into_owned();
    match conn.execute("VACUUM INTO ?1", [dest_text]) {
        Ok(_) => Ok(()),
        Err(vacuum_error) => {
            let _ = std::fs::remove_file(dest);
            copy_sqlite_with_sidecars(source, dest).map_err(|copy_error| migration_err(format!(
                "could not create dry-run shadow of target: VACUUM INTO failed ({vacuum_error}); file copy failed ({copy_error})"
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    dry_run: bool,
    input_path: &Path,
    input_kind: InputKind,
    target_path: &Path,
    storage_mode_before: state::StorageMode,
    sqlite_initialized_before: bool,
    sqlite_initialized_by_migration: bool,
    schema_version_before: Option<i64>,
    schema_version_after: Option<i64>,
    outcome: &EngineOutcome,
    ignored_tables: Vec<IgnoredTableReport>,
    ignored_columns: Vec<IgnoredColumnReport>,
) -> MigrationReport {
    let mut tables = Vec::new();
    let mut missing_tables = Vec::new();
    for spec in TARGET_SPECS {
        let stats = outcome.stats.get(spec.name).cloned().unwrap_or_default();
        let source_present = *outcome.source_present.get(spec.name).unwrap_or(&false);
        if !source_present {
            missing_tables.push(spec.name.to_string());
        }
        let target_only_preserved = stats.target_only_override.unwrap_or_else(|| {
            stats
                .target_rows_before
                .saturating_sub(stats.matched_existing)
        });
        let (
            planned_inserts,
            planned_updates,
            planned_unchanged,
            planned_skipped,
            planned_conflicts,
            inserted,
            updated,
            unchanged,
            skipped,
            conflicts,
        ) = if dry_run {
            (
                stats.inserted,
                stats.updated,
                stats.unchanged,
                stats.skipped,
                stats.conflicts,
                0,
                0,
                0,
                0,
                stats.conflicts,
            )
        } else {
            (
                stats.inserted,
                stats.updated,
                stats.unchanged,
                stats.skipped,
                stats.conflicts,
                stats.inserted,
                stats.updated,
                stats.unchanged,
                stats.skipped,
                stats.conflicts,
            )
        };
        tables.push(TableReport {
            table: spec.name.to_string(),
            source_present,
            source_rows: stats.source_rows,
            target_rows_before: stats.target_rows_before,
            target_rows_after: stats.target_rows_after,
            planned_inserts,
            planned_updates,
            planned_unchanged,
            planned_skipped,
            planned_conflicts,
            inserted,
            updated,
            unchanged,
            skipped,
            conflicts,
            target_only_preserved,
            derived_inserted: stats.derived_inserted,
            derived_updated: stats.derived_updated,
            note: stats.note,
        });
    }
    let semantically_different_settings = outcome
        .semantic
        .iter()
        .map(|((scope, key), note)| {
            let handling = if scope == "local" {
                "preserved_and_merged_into_inv_local_setting"
            } else if scope == "global" || scope == "global_replace" {
                "preserved_not_activated"
            } else {
                "preserved"
            };
            SettingNoteReport {
                scope: scope.clone(),
                key: key.clone(),
                handling: handling.to_string(),
                note: note.to_string(),
            }
        })
        .collect();
    let warnings = outcome
        .warnings
        .iter()
        .map(|(message, count)| {
            if *count > 1 {
                format!("{message} (x{count})")
            } else {
                message.clone()
            }
        })
        .collect();
    let mut notes = vec![
        "S3/content blob references (transfer_object_refs, content_objects, content_garbage, content_deletions, legacy_object_retirements) are copied as-is; no S3/network access is performed and blob keys are never rewritten.".to_string(),
        "Count semantics: skipped = unchanged + conflict rows left in place; conflicts = existing target PK rows with different content (updated to source) + secondary unique conflicts skipped; target_only_preserved = target rows whose PK was not present in source and were left untouched.".to_string(),
        "Backup is recommended before a real migration (copy .narou/db.sqlite or run narou_rs_backup). The migration itself runs in one transaction and rolls back on failure.".to_string(),
        "Worker-only worker_* job/queue tables, Worker transfer protocol tables, transient guards/locks and Worker-derived caches are not migrated; they are listed explicitly in ignored_tables.".to_string(),
        "Report contains only schema/table names and counts; app_state values, cookies, API tokens and other secrets are never written to the report.".to_string(),
    ];
    if dry_run {
        notes.push("dry-run: target DB and library settings were not modified. planned_* and target_rows_after are predictions from running the same engine against a temporary shadow copy/fresh temp DB.".to_string());
    }
    MigrationReport {
        tool: REPORT_TOOL.to_string(),
        version: REPORT_VERSION,
        dry_run,
        status: if dry_run {
            "planned".to_string()
        } else {
            "migrated".to_string()
        },
        input: InputReport {
            path: input_path.display().to_string(),
            kind: input_kind.as_str().to_string(),
        },
        target: TargetReport {
            path: target_path.display().to_string(),
            storage_mode_before: match storage_mode_before {
                state::StorageMode::Sqlite => "sqlite".to_string(),
                state::StorageMode::Yaml => "yaml".to_string(),
            },
            sqlite_initialized_before,
            sqlite_initialized_by_migration,
            schema_version_before,
            schema_version_after,
        },
        backup_recommended: true,
        tables,
        missing_tables,
        ignored_tables,
        ignored_columns,
        semantically_different_settings,
        derived_state: outcome.derived.clone(),
        warnings,
        notes,
    }
}

/// Run the D1 -> Native SQLite migration and return its report.
pub fn migrate_d1(input: &Path, dry_run: bool) -> Result<MigrationReport> {
    let root = crate::db::inventory::find_narou_root()?;
    let narou_dir = root.join(".narou");
    let target_path = narou_dir.join(state::DB_FILE_NAME);
    if state::legacy_yaml_active() {
        return Err(migration_err(
            "NAROU_RS_LEGACY_YAML が有効なため SQLite へ移行できません。SQLite ストレージを有効にして再実行してください",
        ));
    }
    let source = load_source(input)?;
    let schema = SourceSchema::loaded(&source.conn)?;
    validate_source_schema(&schema)?;
    let (ignored_tables, ignored_columns) = collect_source_ignored(&source.conn, &schema)?;
    let mode_before = state::read_mode(&narou_dir);
    let sqlite_before = mode_before == state::StorageMode::Sqlite;
    let version_before = read_target_version(&target_path);
    if dry_run {
        let temp = tempfile::tempdir().map_err(|error| {
            migration_err(format!(
                "could not create dry-run shadow directory: {error}"
            ))
        })?;
        let shadow_path = temp.path().join("target-shadow.sqlite");
        let target_nonempty = std::fs::metadata(&target_path)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false);
        if target_nonempty {
            check_target_header(&target_path)?;
            shadow_copy_target(&target_path, &shadow_path)?;
        }
        let shadow = crate::native::sqlite::open(&shadow_path)?;
        let mut guard = shadow.lock();
        let outcome = run_engine(&mut guard, &source.conn, &schema)?;
        drop(guard);
        drop(shadow);
        Ok(build_report(
            true,
            input,
            source.kind,
            &target_path,
            mode_before,
            sqlite_before,
            false,
            version_before,
            version_before,
            &outcome,
            ignored_tables,
            ignored_columns,
        ))
    } else {
        check_target_header(&target_path)?;
        let initialized_by_migration = if !sqlite_before {
            state::write_mode(&narou_dir, state::StorageMode::Sqlite)?;
            true
        } else {
            false
        };
        let state_db = state::configure(&narou_dir)?;
        let mut guard = state_db.conn_ref().lock();
        let outcome = run_engine(&mut guard, &source.conn, &schema)?;
        let version_after: Option<i64> = guard
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .ok();
        drop(guard);
        drop(state_db);
        Ok(build_report(
            false,
            input,
            source.kind,
            &target_path,
            mode_before,
            sqlite_before,
            initialized_by_migration,
            version_before,
            version_after,
            &outcome,
            ignored_tables,
            ignored_columns,
        ))
    }
}

/// Write a migration report as pretty JSON (ends with a newline).
pub fn write_report_file(report: &MigrationReport, path: &Path) -> Result<()> {
    let json = serde_json::to_string_pretty(report)
        .map_err(|error| migration_err(format!("could not serialize migration report: {error}")))?;
    std::fs::write(path, format!("{json}\n")).map_err(|error| {
        migration_err(format!(
            "could not write report {}: {error}",
            path.display()
        ))
    })
}

impl MigrationReport {
    /// Human-readable summary for console output. Never prints app_state values.
    pub fn render_summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{}: {} (input: {}, {})\n",
            self.tool,
            if self.dry_run {
                "dry-run / 計画のみ (対象は変更していません)"
            } else {
                "移行完了"
            },
            self.input.path,
            self.input.kind
        ));
        out.push_str(&format!(
            "target: {} (storage-backend: {}, sqlite initialized: {} -> {}, schema v{:?} -> v{:?})\n",
            self.target.path,
            self.target.storage_mode_before,
            self.target.sqlite_initialized_before,
            self.target.sqlite_initialized_before || self.target.sqlite_initialized_by_migration,
            self.target.schema_version_before,
            self.target.schema_version_after
        ));
        out.push_str(&format!(
            "{:<24} {:>7} {:>7} {:>7} {:>7}  {:<34} {:<34} {:>9} {:>9}\n",
            "table",
            "source",
            "before",
            "after",
            "planned",
            "planned(i/u/skip/conf)",
            "actual(i/u/skip/conf)",
            "conflicts",
            "target_only"
        ));
        for table in &self.tables {
            if !table.source_present
                && table.source_rows == 0
                && table.target_rows_after == 0
                && table.inserted == 0
                && table.updated == 0
            {
                continue;
            }
            let planned = table.planned_inserts + table.planned_updates + table.planned_skipped;
            out.push_str(&format!(
                "{:<24} {:>7} {:>7} {:>7} {:>7}  {}/{}/{}/{}  {}/{}/{}/{}  {:>9} {:>9}\n",
                table.table,
                table.source_rows,
                table.target_rows_before,
                table.target_rows_after,
                planned,
                table.planned_inserts,
                table.planned_updates,
                table.planned_skipped,
                table.planned_conflicts,
                table.inserted,
                table.updated,
                table.skipped,
                table.conflicts,
                table.conflicts,
                table.target_only_preserved,
            ));
            if let Some(note) = &table.note {
                out.push_str(&format!("  note: {note}\n"));
            }
        }
        if !self.missing_tables.is_empty() {
            out.push_str(&format!(
                "missing source tables (target rows preserved / reported): {}\n",
                self.missing_tables.join(", ")
            ));
        }
        if !self.ignored_tables.is_empty() {
            out.push_str("ignored/unsupported source tables (not migrated):\n");
            for ignored in &self.ignored_tables {
                out.push_str(&format!(
                    "  {}: {} rows - {}\n",
                    ignored.table, ignored.rows, ignored.reason
                ));
            }
        }
        if !self.ignored_columns.is_empty() {
            out.push_str("ignored source columns (no target equivalent):\n");
            for ignored in &self.ignored_columns {
                out.push_str(&format!(
                    "  {}.{} - {}\n",
                    ignored.table, ignored.column, ignored.reason
                ));
            }
        }
        if !self.semantically_different_settings.is_empty() {
            out.push_str(
                "semantically different settings (values not printed; see handling/note):\n",
            );
            for setting in &self.semantically_different_settings {
                out.push_str(&format!(
                    "  {}/{} [{}]: {}\n",
                    setting.scope, setting.key, setting.handling, setting.note
                ));
            }
        }
        let derived = &self.derived_state;
        out.push_str(&format!(
            "derived state: local settings rows merged={}, inv/local_setting synthesized={}, global rows preserved={}, legacy objects converted={}, generation derived={}, value_yaml fallbacks={}, section bodies derived={}\n",
            derived.local_setting_rows_merged,
            derived.local_setting_synthesized,
            derived.global_scope_rows_preserved,
            derived.objects_converted_from_legacy_text,
            derived.objects_generation_derived,
            derived.app_state_value_yaml_fallbacks,
            derived.section_bodies_derived_from_body_yaml,
        ));
        if self.backup_recommended {
            out.push_str("backup: 移行前に .narou/db.sqlite のバックアップを推奨します\n");
        }
        for warning in &self.warnings {
            out.push_str(&format!("warning: {warning}\n"));
        }
        for note in &self.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        out
    }
}
