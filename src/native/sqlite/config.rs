//! Native SQLite connection profiles.
//!
//! Every native connection is configured through this module so writer,
//! read-only pool members and diagnostic reads share one policy. Worker D1
//! has its own runtime and is intentionally not involved here.

use rusqlite::Connection;

use crate::error::Result;

use super::{
    SQLITE_BUSY_TIMEOUT, SQLITE_CACHE_SIZE_KIB, SQLITE_JOURNAL_SIZE_LIMIT_BYTES,
    SQLITE_READER_CACHE_SIZE_KIB, SQLITE_STATEMENT_CACHE_CAPACITY,
};

/// Best-effort memory-mapped I/O budget for database pages. Filesystems that
/// do not support mmap simply keep the default; this is never fatal.
pub(crate) const SQLITE_MMAP_SIZE_BYTES: i64 = 256 * 1024 * 1024;

fn configure_common(conn: &Connection, cache_size_kib: i64) -> Result<()> {
    // Busy budget first: journal/migration pragmas below are writes too and
    // must not fail immediately under a concurrent writer.
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT).map_err(super::sqlite_error)?;
    conn.set_prepared_statement_cache_capacity(SQLITE_STATEMENT_CACHE_CAPACITY);
    conn.pragma_update(None, "cache_size", cache_size_kib)
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "temp_store", 2)
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(super::sqlite_error)?;
    // mmap is an acceleration hint; unsupported filesystems keep the default.
    let _ = conn.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE_BYTES);
    Ok(())
}

/// Writer connection profile: WAL, durable-enough NORMAL sync, larger page
/// cache and a wide prepared-statement cache for the native write paths.
pub(crate) fn configure_writer(conn: &mut Connection) -> Result<()> {
    configure_common(conn, SQLITE_CACHE_SIZE_KIB)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "journal_size_limit", SQLITE_JOURNAL_SIZE_LIMIT_BYTES)
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(super::sqlite_error)?;
    Ok(())
}

/// Read-only connection profile for the native read pool. It must never try
/// to change the journal mode or write to the database.
pub(crate) fn configure_reader(conn: &Connection) -> Result<()> {
    configure_common(conn, SQLITE_READER_CACHE_SIZE_KIB)?;
    conn.pragma_update(None, "query_only", "ON")
        .map_err(super::sqlite_error)?;
    Ok(())
}

/// Auxiliary read-write connection used outside the main writer/read pool
/// (cutover reconciliation and gate authority consults). It gets the cache,
/// temp-store and wait-budget policy but stays writable.
pub(crate) fn configure_aux(conn: &Connection) -> Result<()> {
    configure_common(conn, SQLITE_READER_CACHE_SIZE_KIB)
}

/// In-memory connections used by unit tests keep their original behaviour
/// while sharing the statement-cache and temp-store policy.
pub(crate) fn configure_in_memory(conn: &Connection) -> Result<()> {
    conn.set_prepared_statement_cache_capacity(SQLITE_STATEMENT_CACHE_CAPACITY);
    conn.pragma_update(None, "cache_size", SQLITE_READER_CACHE_SIZE_KIB)
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "temp_store", 2)
        .map_err(super::sqlite_error)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(super::sqlite_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn pragma_i64(conn: &Connection, name: &str) -> i64 {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0)).unwrap()
    }

    fn pragma_text(conn: &Connection, name: &str) -> String {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn native_connection_profiles_apply_expected_pragmas() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("profile.sqlite");
        let mut writer = Connection::open(&path).unwrap();
        configure_writer(&mut writer).unwrap();
        assert_eq!(pragma_text(&writer, "journal_mode"), "wal");
        assert_eq!(pragma_i64(&writer, "synchronous"), 1, "WAL NORMAL");
        assert_eq!(pragma_i64(&writer, "foreign_keys"), 1);
        assert_eq!(pragma_i64(&writer, "temp_store"), 2, "MEMORY");
        assert_eq!(pragma_i64(&writer, "cache_size"), SQLITE_CACHE_SIZE_KIB);
        assert!(pragma_i64(&writer, "mmap_size") >= 0);

        let pool = super::super::ReadPool::new(path.clone(), 2);
        let reader = pool.try_checkout().expect("reader connection");
        assert_eq!(pragma_i64(&reader, "query_only"), 1);
        assert_eq!(pragma_i64(&reader, "temp_store"), 2);
        assert_eq!(pragma_i64(&reader, "cache_size"), SQLITE_READER_CACHE_SIZE_KIB);
        assert_eq!(pragma_i64(&reader, "foreign_keys"), 1);
        assert!(reader.execute_batch("CREATE TABLE readonly_probe(x)").is_err(), "readers must reject writes");
        drop(reader);

        let memory = Connection::open_in_memory().unwrap();
        configure_in_memory(&memory).unwrap();
        assert_eq!(pragma_i64(&memory, "temp_store"), 2);
        assert_eq!(pragma_i64(&memory, "foreign_keys"), 1);
        assert_eq!(pragma_i64(&memory, "cache_size"), SQLITE_READER_CACHE_SIZE_KIB);
    }
}
