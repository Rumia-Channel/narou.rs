//! Native SQLite storage engine (P1 of the SQLite migration plan).
//!
//! Native SQLite owns its connection profiles, WAL read-only pool, direct
//! positional row codec and prepared-statement fast paths. The Worker D1
//! adapter keeps its own column-name codec and runtime; only the semantic
//! query builder (`db::novel_query`) and schema contracts are shared.
//!
//! Connection policy lives in `config`: one WAL writer with bounded
//! `busy_timeout` (30s), `synchronous=NORMAL`, `temp_store=MEMORY`, a larger
//! page cache, best-effort `mmap_size` and a 128-entry prepared-statement
//! cache. Native reads borrow pooled read-only WAL connections so they never
//! wait behind the writer mutex; any pool failure falls back to the writer.

pub mod bulk;
pub(crate) mod config;
pub mod content;
pub mod export_yaml;
pub mod freeze_repair;
pub mod versions;
pub mod object_store;
mod migrations;
pub mod state;
mod record_map;
mod read_pool;
mod repository;
pub(crate) mod update_metadata;

pub use repository::{SqliteFreezeStore, SqliteNovelRepository};
pub(crate) use read_pool::{ReadPool, READ_POOL_SIZE};
pub(crate) use repository::upsert_record_conn;

use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::Connection;

use crate::error::{NarouError, Result};

pub(crate) const SQLITE_JOURNAL_SIZE_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
pub(crate) const SQLITE_CACHE_SIZE_KIB: i64 = -32768;
pub(crate) const SQLITE_READER_CACHE_SIZE_KIB: i64 = -16384;
pub(crate) const SQLITE_STATEMENT_CACHE_CAPACITY: usize = 128;
/// How long native connections wait for another process to release a write
/// lock. Web jobs and the server keep independent connections to the same
/// library, and a slow disk (exFAT HDD) can hold a transaction for seconds.
pub(crate) const SQLITE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Open (creating if needed) the database file at `path`, apply pending
/// migrations, and return the guarded connection.
pub fn open(path: &std::path::Path) -> Result<Arc<Mutex<Connection>>> {
    let mut conn = Connection::open(path)
        .map_err(|error| NarouError::Platform(format!("sqlite open: {error}")))?;
    config::configure_writer(&mut conn)?;
    migrations::apply(&mut conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

/// Open an in-memory database with the full schema applied. Intended for
/// tests and dual-run comparisons.
pub fn open_in_memory() -> Result<Arc<Mutex<Connection>>> {
    let mut conn = Connection::open_in_memory().map_err(sqlite_error)?;
    config::configure_in_memory(&conn)?;
    migrations::apply(&mut conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

pub(crate) fn sqlite_error(error: impl std::fmt::Display) -> NarouError {
    NarouError::Platform(format!("sqlite: {error}"))
}

pub(crate) fn read_u64(row:&rusqlite::Row<'_>,index:usize)->rusqlite::Result<u64>{let value:i64=row.get(index)?;u64::try_from(value).map_err(|error|rusqlite::Error::FromSqlConversionFailure(index,rusqlite::types::Type::Integer,Box::new(error)))}
