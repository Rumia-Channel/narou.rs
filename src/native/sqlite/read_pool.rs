//! Small native-only read-only connection pool.
//!
//! WAL lets readers run concurrently with the single writer connection. Native
//! hot reads borrow a read-only connection from this pool instead of waiting
//! behind the writer mutex; any pool failure or timeout falls back to the
//! writer connection, so the pool can only improve throughput, never break a
//! read path.

use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rusqlite::{Connection, OpenFlags};

use crate::error::Result;

pub(crate) const READ_POOL_SIZE: usize = 4;
const CHECKOUT_WAIT: Duration = Duration::from_secs(2);

pub(crate) struct ReadPool {
    path: PathBuf,
    max: usize,
    idle: Mutex<Vec<Connection>>,
    available: Condvar,
    created: AtomicUsize,
}

impl std::fmt::Debug for ReadPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadPool")
            .field("path", &self.path)
            .field("max", &self.max)
            .field("created", &self.created.load(Ordering::Relaxed))
            .finish()
    }
}

impl ReadPool {
    pub(crate) fn new(path: PathBuf, max: usize) -> Arc<Self> {
        Arc::new(Self {
            path,
            max: max.max(1),
            idle: Mutex::new(Vec::new()),
            available: Condvar::new(),
            created: AtomicUsize::new(0),
        })
    }

    fn open_reader(&self) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(super::sqlite_error)?;
        super::config::configure_reader(&conn)?;
        Ok(conn)
    }

    /// Borrow an idle reader, lazily opening one up to `max`. Returns `None`
    /// when the pool is saturated for longer than `CHECKOUT_WAIT` or cannot
    /// open a read-only connection; callers then use the writer connection.
    pub(crate) fn try_checkout(self: &Arc<Self>) -> Option<PooledConnection> {
        let deadline = Instant::now() + CHECKOUT_WAIT;
        let mut idle = self.idle.lock();
        loop {
            if let Some(conn) = idle.pop() {
                return Some(PooledConnection { pool: Arc::clone(self), conn: Some(conn) });
            }
            let created = self.created.load(Ordering::Acquire);
            if created < self.max {
                if self.created.compare_exchange(created, created + 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    drop(idle);
                    return match self.open_reader() {
                        Ok(conn) => Some(PooledConnection { pool: Arc::clone(self), conn: Some(conn) }),
                        Err(_) => {
                            self.created.fetch_sub(1, Ordering::AcqRel);
                            self.available.notify_one();
                            None
                        }
                    };
                }
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let _ = self.available.wait_until(&mut idle, deadline.min(now + Duration::from_millis(250)));
        }
    }

    fn recycle(&self, conn: Connection) {
        let mut idle = self.idle.lock();
        if idle.len() < self.max {
            idle.push(conn);
            self.available.notify_one();
        } else {
            self.created.fetch_sub(1, Ordering::AcqRel);
            self.available.notify_one();
        }
    }
}

pub(crate) struct PooledConnection {
    pool: Arc<ReadPool>,
    conn: Option<Connection>,
}

impl Deref for PooledConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("pooled connection is present until drop")
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.recycle(conn);
        }
    }
}

impl std::fmt::Debug for PooledConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PooledConnection")
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_pool_reads_wal_snapshots_without_blocking_writer_and_falls_back() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pool.sqlite");
        let writer = crate::native::sqlite::open(&path).unwrap();
        {
            let conn = writer.lock();
            conn.execute_batch(
                "CREATE TABLE t(id INTEGER PRIMARY KEY, value TEXT); INSERT INTO t VALUES(1, 'old');",
            ).unwrap();
        }
        let pool = ReadPool::new(path.clone(), 2);
        let first = pool.try_checkout().expect("first reader");
        let second = pool.try_checkout().expect("second reader");
        let value: String = first.query_row("SELECT value FROM t WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(value, "old");
        let value: String = second.query_row("SELECT value FROM t WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(value, "old");
        drop(first);
        drop(second);

        let mut writer_guard = writer.lock();
        let transaction = writer_guard.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        transaction.execute("UPDATE t SET value = 'new' WHERE id = 1", []).unwrap();
        let reader = pool.try_checkout().expect("reader during writer tx");
        let value: String = reader.query_row("SELECT value FROM t WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(value, "old", "WAL readers keep the committed snapshot, not the uncommitted write");
        drop(reader);
        transaction.commit().unwrap();
        drop(writer_guard);

        let reader = pool.try_checkout().expect("reader after commit");
        let value: String = reader.query_row("SELECT value FROM t WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(value, "new");
        assert!(reader.execute("UPDATE t SET value = 'forbidden' WHERE id = 1", []).is_err());

        let missing = ReadPool::new(temp.path().join("missing.sqlite"), 1);
        assert!(missing.try_checkout().is_none(), "a missing database falls back to the writer instead of panicking");
    }
}

