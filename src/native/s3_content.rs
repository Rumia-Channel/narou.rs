//! Native S3 primary content backend (s3.content-backend=s3).
//!
//! Worker-compatible layout:
//! * body/history/cached YAML and converted text live in `content_objects` as
//!   immutable S3 blobs `content/<nonce>.bin` (none/brotli codec, crc32/sha256).
//! * raw/stream references and pooled illustrations live in
//!   `transfer_object_refs` (backend s3/d1/deleted).
//! * superseded or failed blobs stay in `content_garbage` for an explicit GC.
//!
//! Reads resolve, in order: `transfer_object_refs` (s3 verified raw bytes,
//! d1 via the local SQLite store, deleted as absent), `content_objects`
//! (decode + CRC + SHA-256), native `.narou-transfer/.refs/` markers and the
//! illustration S3 layout, then local SQLite/FS fallback. Existing objects are
//! never rewritten or re-uploaded; only new writes use the Worker layout.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::Arc;

use futures::StreamExt;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::{NarouError, Result};
use crate::native::object_store::{
    MAX_SMALL_OBJECT_BYTES, NativeRemoteStore, NativeStore, NativeStores, run_scoped_blocking,
};
use crate::native::s3::ContentBackend;
use crate::platform::asset_codec::{decode_stream, slice_stream};
use crate::platform::staging::validate_range;
use crate::platform::{
    AssetStore, AssetStream, ObjectEncoding, ObjectFingerprint, ObjectFingerprintMismatch,
    ObjectKey, ObjectListPage, ObjectListRequest, ObjectMetadata, ObjectPrefix, ObjectStore,
    ObjectUpdateResult, PlatformFuture, S3Store, SmallObjectMutator, WriteFence, WriteOnce,
    content_type_for_key, encode_object_payload, object_crc32, prefix_upper_bound,
};

/// Row limit of a content object (mirrors the Worker CHECK constraint).
pub(crate) const CONTENT_OBJECT_BYTES: usize = 16 * 1024 * 1024;
const CONTENT_GC_DELAY_HOURS: i64 = 24;
const CONTENT_RESERVATION_HOURS: i64 = 1;

fn platform_error(message: impl Into<String>) -> NarouError {
    NarouError::Platform(format!("content storage: {}", message.into()))
}

fn sqlite_error(error: rusqlite::Error) -> NarouError {
    NarouError::Platform(format!("sqlite: {error}"))
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

fn future_rfc3339(hours: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(hours))
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

fn parse_time(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&chrono::Utc))
}

/// Worker `is_content_key`: episode bodies, cached bodies and converted text.
/// Metadata YAML (toc/converter/illustration cache) stays in local SQLite.
pub(crate) fn is_content_key(key: &ObjectKey) -> bool {
    let value = key.as_ref();
    if value.starts_with("novels/") && value.ends_with("/novel.txt") {
        return true;
    }
    if !value.starts_with("novels/") || !value.ends_with(".yaml") {
        return false;
    }
    let mut tail = value.rsplit('/');
    // A subdirectory-layout novel may itself be named 本文. Its root YAML
    // metadata must remain in SQLite; episode filenames include their index.
    if matches!(
        tail.next(),
        Some("toc.yaml" | "converter.yaml" | ".illustration_cache.yaml")
    ) {
        return false;
    }
    let parent = tail.next();
    if parent == Some("本文") {
        return tail.count() >= 3;
    }
    matches!(tail.next(), Some("cache" | ".cache"))
        && tail.next() == Some("本文")
        && tail.count() >= 3
}

fn is_remote_tier_key(key: &ObjectKey) -> bool {
    crate::platform::is_illustration_key(key)
        || crate::platform::is_reserved_key(key)
        || key.as_ref().starts_with("generated/")
}

fn sha256_bytes(value: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(value.trim(), &mut out).ok()?;
    Some(out)
}

fn content_nonce() -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| platform_error(format!("content nonce: {error}")))?;
    Ok(hex::encode(nonce))
}

/// Worker-compatible `transfer_object_refs` row.
#[derive(Debug, Clone)]
pub(crate) struct TransferReferenceRow {
    #[allow(dead_code)]
    pub object_key: String,
    pub blob_key: String,
    pub size: u64,
    pub sha256: String,
    pub backend: String,
    pub updated_at: String,
    pub blob_generation: String,
}

/// Worker-compatible `content_objects` row.
#[derive(Debug, Clone)]
pub(crate) struct ContentObjectRow {
    pub object_key: String,
    pub blob_key: String,
    pub size: u64,
    pub stored_size: u64,
    pub encoding: String,
    pub crc32: u32,
    pub sha256: String,
    pub updated_at: String,
    pub content_type: Option<String>,
    pub verified: i64,
}

/// Public view of a `content_objects` row for browser EPUB plan resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentObjectRecord {
    pub object_key: String,
    pub blob_key: String,
    pub size: u64,
    pub stored_size: u64,
    pub encoding: String,
    pub crc32: u32,
    pub sha256: String,
    pub updated_at: String,
    pub content_type: Option<String>,
    pub verified: bool,
}

impl From<ContentObjectRow> for ContentObjectRecord {
    fn from(row: ContentObjectRow) -> Self {
        Self {
            object_key: row.object_key,
            blob_key: row.blob_key,
            size: row.size,
            stored_size: row.stored_size,
            encoding: row.encoding,
            crc32: row.crc32,
            sha256: row.sha256,
            updated_at: row.updated_at,
            content_type: row.content_type,
            verified: row.verified != 0,
        }
    }
}

/// Where a presigned browser input is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresignedInputSource {
    TransferReference,
    ContentObject,
    RemoteMarker,
    Illustration,
    DirectKey,
}

/// A short-lived presigned GET plus the metadata needed to decode/verify it.
/// Never log `url`: it is a read grant.
#[derive(Debug, Clone)]
pub struct PresignedObject {
    pub url: String,
    /// Decoded byte length.
    pub size: u64,
    /// Stored S3 object byte length (differs from `size` for brotli content).
    pub stored_size: u64,
    pub encoding: String,
    pub crc32: Option<u32>,
    pub sha256: Option<String>,
    pub expires_in_secs: u64,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub source: PresignedInputSource,
}

/// Detailed result of presigned input resolution.
#[derive(Debug, Clone)]
pub enum PresignedInput {
    Ready(PresignedObject),
    Missing,
    /// A reference exists but is not S3-backed (`d1` or `deleted`).
    NotS3 {
        backend: String,
    },
    /// S3 content is referenced but no S3 store is configured (or the
    /// reference is S3-backed while S3 is disabled).
    S3NotConfigured,
}

pub(crate) fn read_transfer_reference_row(
    conn: &Connection,
    key: &ObjectKey,
) -> Result<Option<TransferReferenceRow>> {
    conn.query_row(
        "SELECT object_key,blob_key,size,sha256,backend,updated_at,blob_generation FROM transfer_object_refs WHERE object_key=?",
        [key.as_ref()],
        |row| Ok(TransferReferenceRow {
            object_key: row.get(0)?,
            blob_key: row.get(1)?,
            size: row.get::<_, i64>(2)?.max(0) as u64,
            sha256: row.get(3)?,
            backend: row.get(4)?,
            updated_at: row.get(5)?,
            blob_generation: row.get(6)?,
        }),
    ).optional().map_err(sqlite_error)
}

pub(crate) fn read_content_object_row(
    conn: &Connection,
    key: &ObjectKey,
) -> Result<Option<ContentObjectRow>> {
    conn.query_row(
        "SELECT object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified FROM content_objects WHERE object_key=?",
        [key.as_ref()],
        |row| Ok(ContentObjectRow {
            object_key: row.get(0)?,
            blob_key: row.get(1)?,
            size: row.get::<_, i64>(2)?.max(0) as u64,
            stored_size: row.get::<_, i64>(3)?.max(0) as u64,
            encoding: row.get(4)?,
            crc32: row.get::<_, i64>(5)? as u32,
            sha256: row.get(6)?,
            updated_at: row.get(7)?,
            content_type: row.get(8)?,
            verified: row.get(9)?,
        }),
    ).optional().map_err(sqlite_error)
}

enum ObjectSource {
    Transfer(TransferReferenceRow),
    Content(ContentObjectRow),
    None,
}

fn resolve_sql_source(primary: &NativeStore, key: &ObjectKey) -> Result<ObjectSource> {
    if let Some(row) = primary.transfer_reference(key)? {
        return Ok(ObjectSource::Transfer(row));
    }
    if let Some(row) = primary.content_object(key)? {
        return Ok(ObjectSource::Content(row));
    }
    Ok(ObjectSource::None)
}

pub(crate) async fn raw_transfer_stream(
    remote: &S3Store,
    row: &TransferReferenceRow,
    range: Range<u64>,
) -> Result<Option<AssetStream>> {
    if row.backend == "deleted" {
        return Ok(None);
    }
    if row.backend != "s3" {
        return Err(platform_error(format!(
            "unknown transfer reference backend: {}",
            row.backend
        )));
    }
    let end = if range.end == u64::MAX {
        row.size
    } else {
        range.end
    };
    if range.start > end || end > row.size {
        return Err(platform_error("reference range exceeds object"));
    }
    let expected = end - range.start;
    let full = range.start == 0 && end == row.size;
    let stream = remote
        .read_stream_range(&ObjectKey::try_new(row.blob_key.clone())?, range.start..end)
        .await?
        .ok_or_else(|| platform_error("immutable transfer reference is missing"))?;
    let expected_sha = row.sha256.clone();
    Ok(Some(Box::pin(futures::stream::try_unfold(
        (stream, Sha256::new(), 0u64, expected_sha),
        move |(mut stream, mut hash, seen, sha)| async move {
            match stream.next().await {
                Some(chunk) => {
                    let chunk = chunk?;
                    let next = seen
                        .checked_add(chunk.len() as u64)
                        .filter(|value| *value <= expected)
                        .ok_or_else(|| platform_error("reference range overflow"))?;
                    if full {
                        hash.update(&chunk);
                    }
                    Ok(Some((chunk, (stream, hash, next, sha))))
                }
                None => {
                    if seen != expected
                        || (full && !hex::encode(hash.finalize()).eq_ignore_ascii_case(&sha))
                    {
                        return Err(platform_error("immutable reference size/SHA mismatch"));
                    }
                    Ok(None)
                }
            }
        },
    ))))
}

fn verify_content_stream(row: &ContentObjectRow, raw: AssetStream) -> Result<AssetStream> {
    let encoding = ObjectEncoding::parse(&row.encoding)
        .map_err(|error| platform_error(format!("invalid content encoding: {error}")))?;
    let expected_size = row.size;
    let expected_crc = row.crc32;
    let decoded = decode_stream(raw, encoding, expected_size, expected_crc);
    let expected = row.sha256.clone();
    Ok(Box::pin(futures::stream::try_unfold(
        (decoded, Sha256::new(), expected),
        |(mut stream, mut hash, expected)| async move {
            match stream.next().await {
                Some(bytes) => {
                    let bytes = bytes.map_err(|error| {
                        platform_error(format!("content decode/verification failed: {error}"))
                    })?;
                    hash.update(&bytes);
                    Ok(Some((bytes, (stream, hash, expected))))
                }
                None if !hex::encode(hash.finalize()).eq_ignore_ascii_case(&expected) => {
                    Err(platform_error("content asset SHA-256 mismatch"))
                }
                None => Ok(None),
            }
        },
    )))
}

async fn verified_content_stream(remote: &S3Store, row: &ContentObjectRow) -> Result<AssetStream> {
    let raw = remote
        .read_stream(&ObjectKey::try_new(row.blob_key.clone())?)
        .await?
        .ok_or_else(|| platform_error("referenced asset is missing"))?;
    verify_content_stream(row, raw)
}

async fn read_content_stream_range(
    remote: &S3Store,
    row: &ContentObjectRow,
    range: Range<u64>,
) -> Result<Option<AssetStream>> {
    let end = if range.end == u64::MAX {
        row.size
    } else {
        range.end
    };
    if range.start > end || end > row.size {
        return Err(platform_error("content range exceeds object"));
    }
    if range.start == 0 && end == row.size {
        return verified_content_stream(remote, row).await.map(Some);
    }
    if row.encoding == "none" {
        return remote
            .read_stream_range(&ObjectKey::try_new(row.blob_key.clone())?, range.start..end)
            .await;
    }
    let stream = verified_content_stream(remote, row).await?;
    Ok(Some(slice_stream(stream, range.start..end)))
}

async fn read_content_full(remote: &S3Store, row: &ContentObjectRow) -> Result<Vec<u8>> {
    if row.size > CONTENT_OBJECT_BYTES as u64 {
        return Err(platform_error("episode exceeds read cap"));
    }
    let mut stream = verified_content_stream(remote, row).await?;
    let mut bytes = Vec::with_capacity(row.size as usize);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) as u64 > row.size {
            return Err(platform_error("episode exceeds declared size"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn collect_small(mut stream: AssetStream) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) as u64 > MAX_SMALL_OBJECT_BYTES {
            return Err(platform_error("small remote object exceeds admission"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn collect_exact(mut stream: AssetStream, length: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(length);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) > length {
            return Err(platform_error("remote range overflow"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() != length {
        return Err(platform_error("remote range truncated"));
    }
    Ok(bytes)
}

async fn collect_bounded(mut stream: AssetStream, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) > cap {
            return Err(platform_error(format!(
                "content stream exceeds {cap} byte cap"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

// --- Worker-compatible content SQL -------------------------------------------------

const QUEUE_PREVIOUS_SQL: &str = r#"
INSERT INTO content_garbage(blob_key, not_before)
SELECT blob_key, ?8 FROM content_objects
WHERE object_key = ?1 AND blob_key != ?2
AND (?11 = '*' OR blob_key = ?11)
AND (?11 = '*' OR NOT EXISTS(SELECT 1 FROM transfer_object_refs WHERE object_key=?1))
AND EXISTS(SELECT 1 FROM content_garbage WHERE blob_key=?2 AND julianday(not_before)>julianday('now'))
AND (?12 = '' OR EXISTS(SELECT 1 FROM legacy_content_objects WHERE object_key = ?1 AND updated_at = ?12))
ON CONFLICT(blob_key) DO UPDATE SET not_before = excluded.not_before
"#;

const PUBLISH_SQL: &str = r#"
INSERT INTO content_objects(object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified)
SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10
WHERE EXISTS(SELECT 1 FROM content_garbage WHERE blob_key=?2 AND julianday(not_before)>julianday('now'))
AND (?11 = '*' OR COALESCE((SELECT blob_key FROM content_objects WHERE object_key = ?1),'') = ?11)
AND (?11 = '*' OR NOT EXISTS(SELECT 1 FROM transfer_object_refs WHERE object_key=?1))
AND (?12 = '' OR EXISTS(SELECT 1 FROM legacy_content_objects WHERE object_key = ?1 AND updated_at = ?12))
ON CONFLICT(object_key) DO UPDATE SET blob_key=excluded.blob_key,size=excluded.size,
stored_size=excluded.stored_size,encoding=excluded.encoding,crc32=excluded.crc32,
sha256=excluded.sha256,updated_at=excluded.updated_at,content_type=excluded.content_type,verified=excluded.verified
"#;

const QUEUE_DELETED_SQL: &str = r#"
INSERT INTO content_garbage(blob_key,not_before)
SELECT blob_key,?3 FROM content_objects WHERE object_key=?1 AND (?2='*' OR blob_key=?2)
ON CONFLICT(blob_key) DO UPDATE SET not_before=excluded.not_before
"#;

fn ensure_content_backend_marker(tx: &Connection) -> Result<()> {
    tx.execute(
        "INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','\"s3\"','s3')
         ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json,value_yaml=excluded.value_yaml",
        [],
    ).map_err(sqlite_error)?;
    Ok(())
}

fn remove_content_rows(
    tx: &Connection,
    key: &ObjectKey,
    expected: &str,
    deletion_time: &str,
) -> Result<bool> {
    tx.execute(
        QUEUE_DELETED_SQL,
        rusqlite::params![key.as_ref(), expected, deletion_time],
    )
    .map_err(sqlite_error)?;
    tx.execute(
        "INSERT INTO content_deletions(object_key) SELECT ?1 WHERE ?2='*' OR COALESCE((SELECT blob_key FROM content_objects WHERE object_key=?1),'')=?2",
        rusqlite::params![key.as_ref(), expected],
    ).map_err(sqlite_error)?;
    for sql in [
        "DELETE FROM object_chunks WHERE object_key=? AND EXISTS(SELECT 1 FROM content_deletions WHERE object_key=?)",
        "DELETE FROM objects WHERE object_key=? AND EXISTS(SELECT 1 FROM content_deletions WHERE object_key=?)",
        "DELETE FROM transfer_object_refs WHERE object_key=? AND EXISTS(SELECT 1 FROM content_deletions WHERE object_key=?)",
        "DELETE FROM content_objects WHERE object_key=? AND EXISTS(SELECT 1 FROM content_deletions WHERE object_key=?)",
    ] {
        tx.execute(sql, rusqlite::params![key.as_ref(), key.as_ref()])
            .map_err(sqlite_error)?;
    }
    let deleted: Option<String> = tx
        .query_row(
            "DELETE FROM content_deletions WHERE object_key=? RETURNING object_key",
            [key.as_ref()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_error)?;
    Ok(deleted.is_some())
}

struct ContentListRow {
    object_key: String,
    size: u64,
    updated_at: String,
    content_type: Option<String>,
}

struct TransferListRow {
    object_key: String,
    size: u64,
    updated_at: String,
    sha256: String,
    backend: String,
}

fn list_content_rows(
    primary: &NativeStore,
    prefix: &str,
    cursor: &str,
    limit: usize,
) -> Result<Vec<ContentListRow>> {
    let trimmed = prefix.trim_end_matches('/');
    primary.with_content_read(|conn| {
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ContentListRow> {
            Ok(ContentListRow {
                object_key: row.get(0)?,
                size: row.get::<_, i64>(1)?.max(0) as u64,
                updated_at: row.get(2)?,
                content_type: row.get(3)?,
            })
        };
        let mut rows = Vec::new();
        if trimmed.is_empty() {
            let mut statement = conn.prepare("SELECT object_key,size,updated_at,content_type FROM content_objects WHERE object_key>?1 ORDER BY object_key LIMIT ?2").map_err(sqlite_error)?;
            let mapped = statement.query_map(rusqlite::params![cursor, limit as i64], map_row).map_err(sqlite_error)?;
            for row in mapped { rows.push(row.map_err(sqlite_error)?); }
        } else {
            let lower = format!("{trimmed}/");
            let upper = prefix_upper_bound(&lower);
            let mut statement = conn.prepare("SELECT object_key,size,updated_at,content_type FROM content_objects WHERE object_key>?1 AND (object_key=?2 OR (object_key>=?3 AND object_key<?4)) ORDER BY object_key LIMIT ?5").map_err(sqlite_error)?;
            let mapped = statement.query_map(rusqlite::params![cursor, trimmed, lower, upper, limit as i64], map_row).map_err(sqlite_error)?;
            for row in mapped { rows.push(row.map_err(sqlite_error)?); }
        }
        Ok(rows)
    })
}

fn list_transfer_rows(
    primary: &NativeStore,
    prefix: &str,
    cursor: &str,
    limit: usize,
) -> Result<Vec<TransferListRow>> {
    let trimmed = prefix.trim_end_matches('/');
    primary.with_content_read(|conn| {
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<TransferListRow> {
            Ok(TransferListRow {
                object_key: row.get(0)?,
                size: row.get::<_, i64>(1)?.max(0) as u64,
                updated_at: row.get(2)?,
                sha256: row.get(3)?,
                backend: row.get(4)?,
            })
        };
        let mut rows = Vec::new();
        if trimmed.is_empty() {
            let mut statement = conn.prepare("SELECT object_key,size,updated_at,sha256,backend FROM transfer_object_refs WHERE object_key>?1 ORDER BY object_key LIMIT ?2").map_err(sqlite_error)?;
            let mapped = statement.query_map(rusqlite::params![cursor, limit as i64], map_row).map_err(sqlite_error)?;
            for row in mapped { rows.push(row.map_err(sqlite_error)?); }
        } else {
            let lower = format!("{trimmed}/");
            let upper = prefix_upper_bound(&lower);
            let mut statement = conn.prepare("SELECT object_key,size,updated_at,sha256,backend FROM transfer_object_refs WHERE object_key>?1 AND (object_key=?2 OR (object_key>=?3 AND object_key<?4)) ORDER BY object_key LIMIT ?5").map_err(sqlite_error)?;
            let mapped = statement.query_map(rusqlite::params![cursor, trimmed, lower, upper, limit as i64], map_row).map_err(sqlite_error)?;
            for row in mapped { rows.push(row.map_err(sqlite_error)?); }
        }
        Ok(rows)
    })
}

fn prefix_matches_key(prefix: &str, key: &str) -> bool {
    let trimmed = prefix.trim_end_matches('/');
    trimmed.is_empty()
        || key == trimmed
        || key
            .strip_prefix(trimmed)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn prefix_may_include_remote_assets(prefix: &str) -> bool {
    let trimmed = prefix.trim_end_matches('/');
    trimmed.is_empty()
        || trimmed == "novels"
        || trimmed.starts_with("novels/")
        || trimmed.starts_with("illustrations")
        || trimmed.starts_with(".narou-staging")
        || trimmed.starts_with("generated")
}

/// ObjectStore + AssetStore facade for s3.content-backend=s3.
///
/// Content keys are served from `transfer_object_refs` / `content_objects`;
/// illustrations and other large-tier keys use the existing NativeRemoteStore
/// pool/marker path when illustrations are S3-backed; everything else falls
/// back to the local SQLite/FS primary store without changing its behavior.
#[derive(Clone)]
pub(crate) struct S3ContentStore {
    primary: Arc<NativeStore>,
    remote: Arc<S3Store>,
    illustration_remote: Option<Arc<NativeRemoteStore>>,
}

impl S3ContentStore {
    pub(crate) fn new(
        primary: Arc<NativeStore>,
        remote: Arc<S3Store>,
        illustrations_in_s3: bool,
    ) -> Self {
        let illustration_remote = illustrations_in_s3
            .then(|| Arc::new(NativeRemoteStore::new(primary.clone(), remote.clone())));
        Self {
            primary,
            remote,
            illustration_remote,
        }
    }

    async fn tombstoned(&self, key: &ObjectKey) -> Result<bool> {
        Ok(self.illustration_remote.is_some()
            && self
                .primary
                .remote_reference(key)
                .await?
                .is_some_and(|reference| reference.physical.is_empty()))
    }

    async fn reserve_blob(&self) -> Result<(ObjectKey, String)> {
        let blob = ObjectKey::try_new(format!("content/{}.bin", content_nonce()?))?;
        let reserved_until = future_rfc3339(CONTENT_RESERVATION_HOURS);
        run_scoped_blocking(|| {
            self.primary.with_content_write(None, |tx| {
                tx.execute(
                    "INSERT INTO content_garbage(blob_key,not_before) VALUES (?,?)",
                    rusqlite::params![blob.as_ref(), reserved_until.as_str()],
                )
                .map_err(sqlite_error)?;
                Ok(())
            })
        })?;
        Ok((blob, now_rfc3339()))
    }

    async fn record_failed_blob(&self, blob: &ObjectKey) -> Result<()> {
        let not_before = future_rfc3339(CONTENT_GC_DELAY_HOURS);
        run_scoped_blocking(|| {
            self.primary.with_content_write(None, |tx| {
                tx.execute(
                    "INSERT INTO content_garbage(blob_key,not_before) VALUES (?1,?2)
                     ON CONFLICT(blob_key) DO UPDATE SET not_before=excluded.not_before",
                    rusqlite::params![blob.as_ref(), not_before.as_str()],
                )
                .map_err(sqlite_error)?;
                Ok(())
            })
        })
    }

    async fn commit_content_row(
        &self,
        row: &ContentObjectRow,
        expected: &str,
        legacy_time: &str,
        fence: Option<&WriteFence>,
    ) -> Result<bool> {
        if let Some(fence) = fence {
            let key = ObjectKey::try_new(row.object_key.clone())?;
            if !fence.prefix.matches(&key) {
                return Err(platform_error("content write outside fence"));
            }
        }
        let garbage_deadline = future_rfc3339(CONTENT_GC_DELAY_HOURS);
        let result = run_scoped_blocking(|| {
            self.primary.with_content_write(fence, |tx| {
                ensure_content_backend_marker(tx)?;
                tx.execute(
                    QUEUE_PREVIOUS_SQL,
                    rusqlite::params![
                        row.object_key.as_str(), row.blob_key.as_str(), row.size as i64, row.stored_size as i64,
                        row.encoding.as_str(), row.crc32 as i64, row.sha256.as_str(), garbage_deadline.as_str(),
                        row.content_type.as_deref(), row.verified, expected, legacy_time
                    ],
                ).map_err(sqlite_error)?;
                tx.execute(
                    PUBLISH_SQL,
                    rusqlite::params![
                        row.object_key.as_str(), row.blob_key.as_str(), row.size as i64, row.stored_size as i64,
                        row.encoding.as_str(), row.crc32 as i64, row.sha256.as_str(), row.updated_at.as_str(),
                        row.content_type.as_deref(), row.verified, expected, legacy_time
                    ],
                ).map_err(sqlite_error)?;
                if expected == "*" {
                    tx.execute(
                        "DELETE FROM transfer_object_refs WHERE object_key=?1 AND EXISTS(SELECT 1 FROM content_objects WHERE object_key=?1 AND blob_key=?2)",
                        rusqlite::params![row.object_key.as_str(), row.blob_key.as_str()],
                    ).map_err(sqlite_error)?;
                }
                tx.execute(
                    "DELETE FROM content_garbage WHERE blob_key=?1 AND EXISTS(SELECT 1 FROM content_objects WHERE blob_key=?1)",
                    [row.blob_key.as_str()],
                ).map_err(sqlite_error)?;
                let committed: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM content_objects WHERE object_key=?1 AND blob_key=?2",
                    rusqlite::params![row.object_key.as_str(), row.blob_key.as_str()],
                    |row| row.get(0),
                ).map_err(sqlite_error)?;
                Ok(committed == 1)
            })
        });
        let blob = ObjectKey::try_new(row.blob_key.clone())?;
        match result {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.record_failed_blob(&blob).await?;
                Ok(false)
            }
            Err(error) => {
                let _ = self.record_failed_blob(&blob).await;
                Err(error)
            }
        }
    }

    async fn publish_content(
        &self,
        key: &ObjectKey,
        data: Vec<u8>,
        expected: &str,
        legacy_time: &str,
        verified: bool,
        fence: Option<&WriteFence>,
    ) -> Result<bool> {
        if !is_content_key(key) {
            return Err(platform_error("not a content key"));
        }
        if let Some(fence) = fence
            && !fence.prefix.matches(key)
        {
            return Err(platform_error("content write outside fence"));
        }
        if data.len() > CONTENT_OBJECT_BYTES {
            return Err(platform_error("episode exceeds write cap"));
        }
        let size = data.len();
        let crc = object_crc32(&data);
        let sha = hex::encode(Sha256::digest(&data));
        let (encoded, encoding) = encode_object_payload(&data);
        let encoding = encoding.as_str();
        let stored: Vec<u8> = match encoded {
            Cow::Owned(bytes) => bytes,
            Cow::Borrowed(_) => data,
        };
        if stored.len() > CONTENT_OBJECT_BYTES {
            return Err(platform_error("stored episode exceeds write cap"));
        }
        let stored_size = stored.len();
        let (blob, updated_at) = self.reserve_blob().await?;
        if let Err(error) = self.remote.write_small(&blob, stored).await {
            let _ = self.record_failed_blob(&blob).await;
            return Err(error);
        }
        let row = ContentObjectRow {
            object_key: key.to_string(),
            blob_key: blob.to_string(),
            size: size as u64,
            stored_size: stored_size as u64,
            encoding: encoding.to_string(),
            crc32: crc,
            sha256: sha,
            updated_at,
            content_type: content_type_for_key(key).map(str::to_owned),
            verified: i64::from(verified),
        };
        self.commit_content_row(&row, expected, legacy_time, fence)
            .await
    }

    async fn update_content(
        &self,
        key: &ObjectKey,
        mutate: &mut SmallObjectMutator<'_>,
        fence: Option<&WriteFence>,
    ) -> Result<ObjectUpdateResult> {
        let fence_storage: Option<WriteFence>;
        let fence: Option<&WriteFence> = if let Some(fence) = fence {
            if !fence.prefix.matches(key) {
                return Err(platform_error("content write outside fence"));
            }
            Some(fence)
        } else {
            fence_storage = run_scoped_blocking(|| self.primary.fence_for_write(key))?;
            fence_storage.as_ref()
        };
        for _ in 0..4 {
            let row = self.primary.content_object(key)?;
            let (expected, legacy_time) = match &row {
                Some(row) => (row.blob_key.clone(), String::new()),
                None => (
                    String::new(),
                    run_scoped_blocking(|| self.primary.legacy_content_updated_at(key))?
                        .unwrap_or_default(),
                ),
            };
            let current = match &row {
                Some(row) => Some(read_content_full(&self.remote, row).await?),
                None => ObjectStore::read_small(self, key).await?,
            };
            let next = {
                let value = mutate(current.as_deref())?;
                match value {
                    None => return Ok(ObjectUpdateResult::Committed),
                    Some(value) => value.into_owned(),
                }
            };
            if next.len() > CONTENT_OBJECT_BYTES {
                return Err(platform_error("episode exceeds write cap"));
            }
            if self
                .publish_content(key, next, &expected, &legacy_time, true, fence)
                .await?
            {
                return Ok(ObjectUpdateResult::Committed);
            }
        }
        Ok(ObjectUpdateResult::Conflict)
    }

    async fn remove_content(
        &self,
        key: &ObjectKey,
        expected: &str,
        fence: Option<&WriteFence>,
    ) -> Result<bool> {
        if let Some(fence) = fence
            && !fence.prefix.matches(key)
        {
            return Err(platform_error("content deletion outside fence"));
        }
        let key = key.clone();
        let expected = expected.to_string();
        run_scoped_blocking(|| {
            let path = self.primary.path_for_canonical_key(&key)?;
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let deletion_time = future_rfc3339(CONTENT_GC_DELAY_HOURS);
            self.primary.with_content_write(fence, |tx| {
                remove_content_rows(tx, &key, &expected, &deletion_time)
            })
        })
    }

    async fn content_transfer(
        &self,
        source: &ObjectKey,
        destination: &ObjectKey,
        remove: bool,
    ) -> Result<()> {
        if !is_content_key(source) || !is_content_key(destination) {
            return Err(platform_error("cross-kind content copy is unsupported"));
        }
        if source == destination {
            return Ok(());
        }
        let reference = self.primary.content_object(source)?;
        let expected = reference
            .as_ref()
            .map(|row| row.blob_key.clone())
            .unwrap_or_default();
        let committed = if let Some(row) = &reference {
            if row.verified == 0 {
                let _ = read_content_full(&self.remote, row).await?;
            }
            let (blob, updated_at) = self.reserve_blob().await?;
            let copy = AssetStore::copy(
                self.remote.as_ref(),
                &ObjectKey::try_new(row.blob_key.clone())?,
                &blob,
            )
            .await;
            if let Err(error) = copy {
                let _ = self.record_failed_blob(&blob).await;
                return Err(error);
            }
            let mut copied = row.clone();
            copied.object_key = destination.to_string();
            copied.blob_key = blob.to_string();
            copied.updated_at = updated_at;
            copied.verified = 1;
            self.commit_content_row(&copied, "*", "", None).await?
        } else {
            let Some(data) = ObjectStore::read_small(self, source).await? else {
                return Ok(());
            };
            self.publish_content(destination, data, "*", "", true, None)
                .await?
        };
        if !committed {
            return Err(platform_error("history publication conflict"));
        }
        if remove && !self.remove_content(source, &expected, None).await? {
            return Err(platform_error("source changed during history move"));
        }
        Ok(())
    }

    pub(crate) async fn collect_garbage(&self, limit: usize) -> Result<u64> {
        let rows: Vec<String> = run_scoped_blocking(|| {
            self.primary.with_content_read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT blob_key FROM content_garbage g WHERE julianday(not_before)<=julianday('now')
                     AND NOT EXISTS(SELECT 1 FROM content_objects c WHERE c.blob_key=g.blob_key)
                     AND NOT EXISTS(SELECT 1 FROM transfer_object_refs r WHERE r.blob_key=g.blob_key)
                     ORDER BY blob_key LIMIT ?1",
                ).map_err(sqlite_error)?;
                let mapped = statement.query_map([limit as i64], |row| row.get::<_, String>(0)).map_err(sqlite_error)?;
                let mut rows = Vec::new();
                for row in mapped { rows.push(row.map_err(sqlite_error)?); }
                Ok(rows)
            })
        })?;
        let mut removed = 0u64;
        for blob in rows {
            let key = ObjectKey::try_new(blob.clone())?;
            ObjectStore::delete(self.remote.as_ref(), &key).await?;
            let deleted: u64 = run_scoped_blocking(|| {
                self.primary.with_content_write(None, |tx| {
                    let count = tx
                        .execute(
                            "DELETE FROM content_garbage WHERE blob_key=?1
                         AND NOT EXISTS(SELECT 1 FROM content_objects WHERE blob_key=?1)
                         AND NOT EXISTS(SELECT 1 FROM transfer_object_refs WHERE blob_key=?1)",
                            [blob.as_str()],
                        )
                        .map_err(sqlite_error)?;
                    Ok(count as u64)
                })
            })?;
            removed += deleted;
        }
        Ok(removed)
    }
}

impl ObjectStore for S3ContentStore {
    fn access_fence(&self) -> Option<&dyn crate::platform::NovelAccessFence> {
        Some(self.primary.as_ref())
    }

    fn pinned_digests<'a>(
        &'a self,
        keys: &'a [ObjectKey],
    ) -> PlatformFuture<'a, Result<Vec<Option<[u8; 32]>>>> {
        Box::pin(async move {
            let mut out = vec![None; keys.len()];
            for (index, key) in keys.iter().enumerate() {
                if let Some(row) = self.primary.transfer_reference(key)? {
                    out[index] = match row.backend.as_str() {
                        "s3" => sha256_bytes(&row.sha256),
                        "d1" if !row.blob_generation.is_empty() => sha256_bytes(&row.sha256),
                        _ => None,
                    };
                } else if let Some(row) = self.primary.content_object(key)? {
                    out[index] = sha256_bytes(&row.sha256);
                }
            }
            Ok(out)
        })
    }

    fn read_stream_leased<'a>(
        &'a self,
        prefix: &'a ObjectPrefix,
        lease: &'a crate::platform::GateLease,
        key: &'a ObjectKey,
        range: Range<u64>,
    ) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        Box::pin(async move {
            if !prefix.matches(key) {
                return Err(platform_error("reader outside novel"));
            }
            use crate::platform::{NovelAccessFence, access_fence as af};
            self.primary
                .renew_reader(prefix, lease, af::READER_LEASE_SECS)
                .await?;
            let stream = AssetStore::read_stream_range(self, key, range).await?;
            self.primary
                .renew_reader(prefix, lease, af::READER_LEASE_SECS)
                .await?;
            Ok(stream)
        })
    }

    fn verify_fingerprints<'a, 'input: 'a>(
        &'a self,
        fingerprints: &'input [ObjectFingerprint],
        reader: &'a mut dyn crate::platform::ObjectFingerprintReader,
    ) -> PlatformFuture<'a, Result<Option<ObjectFingerprintMismatch<'input>>>> {
        Box::pin(async move {
            let mut position = 0;
            while position < fingerprints.len() {
                let fingerprint = &fingerprints[position];
                if let Some(row) = self.primary.transfer_reference(&fingerprint.key)? {
                    if row.backend == "deleted" {
                        return Ok(Some(ObjectFingerprintMismatch::Missing(&fingerprint.key)));
                    }
                    if !row
                        .sha256
                        .eq_ignore_ascii_case(&hex::encode(fingerprint.sha256))
                    {
                        return Ok(Some(ObjectFingerprintMismatch::Changed(&fingerprint.key)));
                    }
                    position += 1;
                    continue;
                }
                if let Some(row) = self.primary.content_object(&fingerprint.key)? {
                    if !row
                        .sha256
                        .eq_ignore_ascii_case(&hex::encode(fingerprint.sha256))
                    {
                        return Ok(Some(ObjectFingerprintMismatch::Changed(&fingerprint.key)));
                    }
                    position += 1;
                    continue;
                }
                let mut end = position;
                while end < fingerprints.len()
                    && self
                        .primary
                        .transfer_reference(&fingerprints[end].key)?
                        .is_none()
                    && self
                        .primary
                        .content_object(&fingerprints[end].key)?
                        .is_none()
                {
                    end += 1;
                }
                if let Some(mismatch) = ObjectStore::verify_fingerprints(
                    self.primary.as_ref(),
                    &fingerprints[position..end],
                    reader,
                )
                .await?
                {
                    return Ok(Some(mismatch));
                }
                position = end;
            }
            Ok(None)
        })
    }

    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        Box::pin(async move {
            match resolve_sql_source(&self.primary, key)? {
                ObjectSource::Transfer(row) => {
                    if row.backend == "deleted" {
                        return Ok(None);
                    }
                    return Ok(Some(ObjectMetadata {
                        key: key.clone(),
                        size: row.size,
                        etag: Some(row.sha256),
                        content_type: content_type_for_key(key).map(str::to_owned),
                        last_modified: parse_time(&row.updated_at),
                    }));
                }
                ObjectSource::Content(row) => {
                    return Ok(Some(ObjectMetadata {
                        key: key.clone(),
                        size: row.size,
                        etag: None,
                        content_type: row
                            .content_type
                            .clone()
                            .or_else(|| content_type_for_key(key).map(str::to_owned)),
                        last_modified: parse_time(&row.updated_at),
                    }));
                }
                ObjectSource::None => {}
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                if self.tombstoned(key).await? {
                    return Ok(None);
                }
                if let Some(metadata) = ObjectStore::stat(remote.as_ref(), key).await? {
                    return Ok(Some(metadata));
                }
            }
            ObjectStore::stat(self.primary.as_ref(), key).await
        })
    }

    fn exists<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<bool>> {
        Box::pin(async move { Ok(ObjectStore::stat(self, key).await?.is_some()) })
    }

    fn is_remote_reference<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<bool>> {
        Box::pin(async move {
            if self.primary.transfer_reference(key)?.is_some()
                || self.primary.content_object(key)?.is_some()
            {
                return Ok(true);
            }
            if self.illustration_remote.is_some() && crate::platform::is_illustration_key(key) {
                return Ok(self.primary.remote_reference(key).await?.is_some());
            }
            Ok(false)
        })
    }

    fn read_small<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let direct = !matches!(resolve_sql_source(&self.primary, key)?, ObjectSource::None);
            if direct {
                let Some(stream) = AssetStore::read_stream_range(self, key, 0..u64::MAX).await?
                else {
                    return Ok(None);
                };
                return collect_small(stream).await.map(Some);
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                if self.tombstoned(key).await? {
                    return Ok(None);
                }
                if let Some(bytes) = ObjectStore::read_small(remote.as_ref(), key).await? {
                    return Ok(Some(bytes));
                }
            }
            ObjectStore::read_small(self.primary.as_ref(), key).await
        })
    }

    fn write_small<'a>(
        &'a self,
        key: &'a ObjectKey,
        data: Vec<u8>,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move { self.write_small_dispatch(key, data, None).await })
    }

    fn write_small_guarded<'a>(
        &'a self,
        fence: &'a WriteFence,
        key: &'a ObjectKey,
        data: Vec<u8>,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move { self.write_small_dispatch(key, data, Some(fence)).await })
    }

    fn update_small<'a, 'data: 'a>(
        &'a self,
        key: &'a ObjectKey,
        mutate: &'a mut SmallObjectMutator<'data>,
    ) -> PlatformFuture<'a, Result<ObjectUpdateResult>> {
        Box::pin(async move {
            if is_content_key(key) {
                return self.update_content(key, mutate, None).await;
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                return ObjectStore::update_small(remote.as_ref(), key, mutate).await;
            }
            ObjectStore::update_small(self.primary.as_ref(), key, mutate).await
        })
    }

    fn update_small_guarded<'a, 'data: 'a>(
        &'a self,
        fence: &'a WriteFence,
        key: &'a ObjectKey,
        mutate: &'a mut SmallObjectMutator<'data>,
    ) -> PlatformFuture<'a, Result<ObjectUpdateResult>> {
        Box::pin(async move {
            if is_content_key(key) {
                return self.update_content(key, mutate, Some(fence)).await;
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                return ObjectStore::update_small_guarded(remote.as_ref(), fence, key, mutate)
                    .await;
            }
            ObjectStore::update_small_guarded(self.primary.as_ref(), fence, key, mutate).await
        })
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if is_content_key(key) {
                let fence = run_scoped_blocking(|| self.primary.fence_for_write(key))?;
                if let Some(fence) = fence {
                    return self
                        .remove_content(key, "*", Some(&fence))
                        .await
                        .map(|_| ());
                }
                return self.remove_content(key, "*", None).await.map(|_| ());
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                return ObjectStore::delete(remote.as_ref(), key).await;
            }
            ObjectStore::delete(self.primary.as_ref(), key).await
        })
    }

    fn delete_guarded<'a>(
        &'a self,
        fence: &'a WriteFence,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if is_content_key(key) {
                return self.remove_content(key, "*", Some(fence)).await.map(|_| ());
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                return ObjectStore::delete_guarded(remote.as_ref(), fence, key).await;
            }
            ObjectStore::delete_guarded(self.primary.as_ref(), fence, key).await
        })
    }

    fn delete_closed<'a>(
        &'a self,
        prefix: &'a ObjectPrefix,
        owner: &'a str,
        epoch: u64,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        self.delete_closed_many(prefix, owner, epoch, std::slice::from_ref(key))
    }

    fn delete_closed_many<'a>(
        &'a self,
        prefix: &'a ObjectPrefix,
        owner: &'a str,
        epoch: u64,
        keys: &'a [ObjectKey],
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if keys.is_empty() {
                return Ok(());
            }
            crate::platform::access_fence::parse_removal_owner(owner)?;
            let (remote_keys, local_keys): (Vec<ObjectKey>, Vec<ObjectKey>) = keys
                .iter()
                .cloned()
                .partition(|key| self.illustration_remote.is_some() && is_remote_tier_key(key));
            if !remote_keys.is_empty() {
                ObjectStore::delete_closed_many(
                    self.illustration_remote
                        .as_ref()
                        .expect("checked above")
                        .as_ref(),
                    prefix,
                    owner,
                    epoch,
                    &remote_keys,
                )
                .await?;
            }
            if !local_keys.is_empty() {
                run_scoped_blocking(|| {
                    for key in &local_keys {
                        let path = self.primary.path_for_canonical_key(key)?;
                        match std::fs::remove_file(&path) {
                            Ok(()) => {}
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    let deletion_time = future_rfc3339(CONTENT_GC_DELAY_HOURS);
                    self.primary
                        .with_closed_content_write(prefix, owner, epoch, |tx| {
                            for key in &local_keys {
                                remove_content_rows(tx, key, "*", &deletion_time)?;
                            }
                            Ok(())
                        })
                })?;
            }
            Ok(())
        })
    }

    fn retire_legacy_guarded<'a>(
        &'a self,
        fence: &'a WriteFence,
        logical: &'a ObjectKey,
        pool: &'a ObjectKey,
        size: u64,
        sha: &'a str,
    ) -> PlatformFuture<'a, Result<()>> {
        if let Some(remote) = &self.illustration_remote {
            return ObjectStore::retire_legacy_guarded(
                remote.as_ref(),
                fence,
                logical,
                pool,
                size,
                sha,
            );
        }
        let _ = (fence, logical, pool, size, sha);
        Box::pin(async {
            Err(platform_error(
                "legacy retirement requires S3 illustrations",
            ))
        })
    }

    fn native_source_path(&self, key: &ObjectKey) -> Option<std::path::PathBuf> {
        if is_content_key(key) || is_remote_tier_key(key) {
            return None;
        }
        self.primary.native_source_path(key)
    }

    fn delete_prefix<'a>(&'a self, prefix: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut cursor: Option<String> = None;
            loop {
                let mut request = ObjectListRequest::new(
                    ObjectPrefix::from(prefix.clone()),
                    NonZeroUsize::new(100).expect("nonzero"),
                );
                if let Some(cursor) = &cursor {
                    request = request.after(cursor.clone());
                }
                let page = ObjectStore::list_page(self, &request).await?;
                let Some(last) = page.objects.last().map(|meta| meta.key.to_string()) else {
                    break;
                };
                for object in &page.objects {
                    ObjectStore::delete(self, &object.key).await?;
                }
                if page.next_cursor.is_none() {
                    break;
                }
                cursor = Some(last);
            }
            Ok(())
        })
    }

    fn list_page<'a>(
        &'a self,
        request: &'a ObjectListRequest,
    ) -> PlatformFuture<'a, Result<ObjectListPage>> {
        Box::pin(async move {
            let cap = request.limit.get();
            let cursor = request.cursor.clone().unwrap_or_default();
            let prefix = request.prefix.as_ref().to_string();
            let window_limit = cap.saturating_add(1);
            let mut window = request.clone();
            window.limit = NonZeroUsize::new(window_limit).expect("nonzero");
            let mut map: BTreeMap<String, ObjectMetadata> = BTreeMap::new();

            let base = self.primary.list_page(&window).await?;
            let mut truncated = base.objects.len() > cap;
            for meta in base.objects.into_iter().take(window_limit) {
                map.insert(meta.key.to_string(), meta);
            }

            let content_rows = run_scoped_blocking(|| {
                list_content_rows(&self.primary, &prefix, &cursor, window_limit)
            })?;
            truncated |= content_rows.len() > cap;
            for row in content_rows.into_iter().take(window_limit) {
                let key = ObjectKey::try_new(row.object_key.clone())?;
                let content_type = row
                    .content_type
                    .clone()
                    .or_else(|| content_type_for_key(&key).map(str::to_owned));
                map.insert(
                    row.object_key,
                    ObjectMetadata {
                        key,
                        size: row.size,
                        etag: None,
                        content_type,
                        last_modified: parse_time(&row.updated_at),
                    },
                );
            }

            let ref_rows = run_scoped_blocking(|| {
                list_transfer_rows(&self.primary, &prefix, &cursor, window_limit)
            })?;
            truncated |= ref_rows.len() > cap;
            for row in ref_rows.into_iter().take(window_limit) {
                if row.backend == "deleted" {
                    map.remove(&row.object_key);
                    continue;
                }
                let key = ObjectKey::try_new(row.object_key.clone())?;
                map.insert(
                    row.object_key,
                    ObjectMetadata {
                        key: key.clone(),
                        size: row.size,
                        etag: Some(row.sha256),
                        content_type: content_type_for_key(&key).map(str::to_owned),
                        last_modified: parse_time(&row.updated_at),
                    },
                );
            }

            if let Some(remote) = &self.illustration_remote {
                if prefix_may_include_remote_assets(&prefix) {
                    let remote_limit = if window_limit > 100 {
                        cap
                    } else {
                        window_limit
                    };
                    let mut remote_request = request.clone();
                    remote_request.limit = NonZeroUsize::new(remote_limit.max(1)).expect("nonzero");
                    let page = ObjectStore::list_page(remote.as_ref(), &remote_request).await?;
                    if page.objects.len() >= remote_limit {
                        truncated = true;
                    }
                    let staging_or_generated = {
                        let trimmed = prefix.trim_end_matches('/');
                        trimmed.starts_with(".narou-staging") || trimmed.starts_with("generated")
                    };
                    for meta in page.objects {
                        if !prefix_matches_key(&prefix, meta.key.as_ref()) {
                            continue;
                        }
                        let keep = if staging_or_generated {
                            true
                        } else {
                            crate::platform::is_illustration_key(&meta.key)
                        };
                        if keep {
                            map.insert(meta.key.to_string(), meta);
                        }
                    }
                }
                let known: Vec<String> = map.keys().cloned().collect();
                for key_str in known {
                    let Ok(key) = ObjectKey::try_new(key_str.clone()) else {
                        continue;
                    };
                    if !crate::platform::is_illustration_key(&key) {
                        continue;
                    }
                    if let Some(reference) = self.primary.remote_reference(&key).await? {
                        if reference.physical.is_empty() {
                            map.remove(&key_str);
                        } else if reference.logical == key.as_ref() {
                            map.insert(
                                key_str,
                                ObjectMetadata {
                                    key: key.clone(),
                                    size: reference.size,
                                    etag: Some(reference.sha256),
                                    content_type: content_type_for_key(&key).map(str::to_owned),
                                    last_modified: None,
                                },
                            );
                        }
                    }
                }
            }

            map.retain(|key, _| key.as_str() > cursor.as_str());
            let mut objects: Vec<ObjectMetadata> = map.into_values().collect();
            if objects.len() > cap {
                objects.truncate(cap);
                let next_cursor = objects.last().map(|meta| meta.key.to_string());
                return Ok(ObjectListPage {
                    objects,
                    next_cursor,
                });
            }
            let next_cursor = if truncated {
                objects.last().map(|meta| meta.key.to_string())
            } else {
                None
            };
            Ok(ObjectListPage {
                objects,
                next_cursor,
            })
        })
    }
}

impl S3ContentStore {
    async fn write_small_dispatch(
        &self,
        key: &ObjectKey,
        data: Vec<u8>,
        fence: Option<&WriteFence>,
    ) -> Result<()> {
        if is_content_key(key) {
            if let Some(fence) = fence
                && !fence.prefix.matches(key)
            {
                return Err(platform_error("content write outside fence"));
            }
            let fence_storage: Option<WriteFence>;
            let selected = if let Some(fence) = fence {
                Some(fence)
            } else {
                fence_storage = run_scoped_blocking(|| self.primary.fence_for_write(key))?;
                fence_storage.as_ref()
            };
            if !self
                .publish_content(key, data, "*", "", true, selected)
                .await?
            {
                return Err(platform_error("content publication conflict"));
            }
            return Ok(());
        }
        if let Some(remote) = &self.illustration_remote
            && is_remote_tier_key(key)
        {
            return match fence {
                Some(fence) => {
                    ObjectStore::write_small_guarded(remote.as_ref(), fence, key, data).await
                }
                None => ObjectStore::write_small(remote.as_ref(), key, data).await,
            };
        }
        match fence {
            Some(fence) => {
                ObjectStore::write_small_guarded(self.primary.as_ref(), fence, key, data).await
            }
            None => ObjectStore::write_small(self.primary.as_ref(), key, data).await,
        }
    }

    async fn write_stream_dispatch(
        &self,
        key: &ObjectKey,
        stream: AssetStream,
        fence: Option<&WriteFence>,
    ) -> Result<()> {
        if is_content_key(key) {
            if let Some(fence) = fence
                && !fence.prefix.matches(key)
            {
                return Err(platform_error("content write outside fence"));
            }
            let data = collect_bounded(stream, CONTENT_OBJECT_BYTES).await?;
            let fence_storage: Option<WriteFence>;
            let selected = if let Some(fence) = fence {
                Some(fence)
            } else {
                fence_storage = run_scoped_blocking(|| self.primary.fence_for_write(key))?;
                fence_storage.as_ref()
            };
            if !self
                .publish_content(key, data, "*", "", true, selected)
                .await?
            {
                return Err(platform_error("content publication conflict"));
            }
            return Ok(());
        }
        if let Some(remote) = &self.illustration_remote
            && is_remote_tier_key(key)
        {
            return match fence {
                Some(fence) => {
                    AssetStore::write_stream_guarded(remote.as_ref(), fence, key, stream).await
                }
                None => AssetStore::write_stream(remote.as_ref(), key, stream).await,
            };
        }
        match fence {
            Some(fence) => {
                AssetStore::write_stream_guarded(self.primary.as_ref(), fence, key, stream).await
            }
            None => AssetStore::write_stream(self.primary.as_ref(), key, stream).await,
        }
    }
}

impl AssetStore for S3ContentStore {
    fn legacy_etag<'a>(
        &'a self,
        logical: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<String>>> {
        if let Some(remote) = &self.illustration_remote {
            return AssetStore::legacy_etag(remote.as_ref(), logical);
        }
        let _ = logical;
        Box::pin(async {
            Err(platform_error(
                "legacy physical ETag lookup unsupported without S3 illustrations",
            ))
        })
    }

    fn delete_legacy_if_match<'a>(
        &'a self,
        logical: &'a ObjectKey,
        pool: &'a ObjectKey,
        etag: &'a str,
    ) -> PlatformFuture<'a, Result<()>> {
        if let Some(remote) = &self.illustration_remote {
            return AssetStore::delete_legacy_if_match(remote.as_ref(), logical, pool, etag);
        }
        let _ = (logical, pool, etag);
        Box::pin(async {
            Err(platform_error(
                "conditional legacy physical GC unsupported without S3 illustrations",
            ))
        })
    }

    fn write_stream_guarded<'a>(
        &'a self,
        fence: &'a WriteFence,
        key: &'a ObjectKey,
        stream: AssetStream,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move { self.write_stream_dispatch(key, stream, Some(fence)).await })
    }

    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        ObjectStore::stat(self, key)
    }

    fn read_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        Box::pin(async move { AssetStore::read_stream_range(self, key, 0..u64::MAX).await })
    }

    fn read_stream_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        range: Range<u64>,
    ) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        Box::pin(async move {
            match resolve_sql_source(&self.primary, key)? {
                ObjectSource::Transfer(row) => {
                    return match row.backend.as_str() {
                        "deleted" => Ok(None),
                        "d1" => {
                            AssetStore::read_stream_range(self.primary.as_ref(), key, range).await
                        }
                        "s3" => raw_transfer_stream(&self.remote, &row, range).await,
                        other => Err(platform_error(format!(
                            "unknown transfer reference backend: {other}"
                        ))),
                    };
                }
                ObjectSource::Content(row) => {
                    return read_content_stream_range(&self.remote, &row, range).await;
                }
                ObjectSource::None => {}
            }
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                if self.tombstoned(key).await? {
                    return Ok(None);
                }
                if let Some(stream) =
                    AssetStore::read_stream_range(remote.as_ref(), key, range.clone()).await?
                {
                    return Ok(Some(stream));
                }
            }
            AssetStore::read_stream_range(self.primary.as_ref(), key, range).await
        })
    }

    fn read_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        range: Range<u64>,
    ) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let length = validate_range(&range)?;
            let direct = !matches!(resolve_sql_source(&self.primary, key)?, ObjectSource::None);
            let remote = direct || (self.illustration_remote.is_some() && is_remote_tier_key(key));
            if remote {
                if !direct && self.tombstoned(key).await? {
                    return Ok(None);
                }
                let Some(stream) = AssetStore::read_stream_range(self, key, range).await? else {
                    return Ok(None);
                };
                return collect_exact(stream, length).await.map(Some);
            }
            AssetStore::read_range(self.primary.as_ref(), key, range).await
        })
    }

    fn stage_stream<'a>(
        &'a self,
        stream: AssetStream,
    ) -> PlatformFuture<'a, Result<crate::platform::staging::StagedAsset>> {
        Box::pin(async move {
            if let Some(remote) = &self.illustration_remote {
                return AssetStore::stage_stream(remote.as_ref(), stream).await;
            }
            AssetStore::stage_stream(self.primary.as_ref(), stream).await
        })
    }

    fn write_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        stream: AssetStream,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move { self.write_stream_dispatch(key, stream, None).await })
    }

    fn write_stream_once<'a>(
        &'a self,
        key: &'a ObjectKey,
        stream: AssetStream,
        size: u64,
        sha: &'a str,
    ) -> PlatformFuture<'a, Result<WriteOnce>> {
        Box::pin(async move {
            if let Some(remote) = &self.illustration_remote
                && is_remote_tier_key(key)
            {
                return AssetStore::write_stream_once(remote.as_ref(), key, stream, size, sha)
                    .await;
            }
            AssetStore::write_stream_once(self.primary.as_ref(), key, stream, size, sha).await
        })
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        ObjectStore::delete(self, key)
    }

    fn copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if source == destination {
                return Ok(());
            }
            if let Some(remote) = &self.illustration_remote
                && (is_remote_tier_key(source) || is_remote_tier_key(destination))
            {
                return AssetStore::copy(remote.as_ref(), source, destination).await;
            }
            if is_content_key(source) && is_content_key(destination) {
                return self.content_transfer(source, destination, false).await;
            }
            if is_content_key(source) || is_content_key(destination) {
                let Some(data) = ObjectStore::read_small(self, source).await? else {
                    return Err(platform_error("copy source missing"));
                };
                return ObjectStore::write_small(self, destination, data).await;
            }
            AssetStore::copy(self.primary.as_ref(), source, destination).await
        })
    }

    fn move_or_copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if source == destination {
                return Ok(());
            }
            if let Some(remote) = &self.illustration_remote
                && (is_remote_tier_key(source) || is_remote_tier_key(destination))
            {
                return AssetStore::move_or_copy(remote.as_ref(), source, destination).await;
            }
            if is_content_key(source) && is_content_key(destination) {
                return self.content_transfer(source, destination, true).await;
            }
            AssetStore::copy(self, source, destination).await?;
            AssetStore::delete(self, source).await
        })
    }
}

impl NativeStores {
    /// Effective content backend from the native settings.
    pub fn content_backend(&self) -> ContentBackend {
        crate::native::s3::content_backend_choice().unwrap_or(ContentBackend::Sqlite)
    }

    /// Read the Worker-compatible `content_objects` row for one logical key.
    pub fn content_object_record(&self, key: &ObjectKey) -> Result<Option<ContentObjectRecord>> {
        Ok(self
            .primary
            .content_object(key)?
            .map(ContentObjectRecord::from))
    }

    /// Resolve a browser EPUB input into a presigned GET plus size/codec
    /// metadata. Resolution order:
    ///
    /// 1. `transfer_object_refs` — backend `s3` is a raw immutable blob
    ///    (Ready); backend `d1`/`deleted` is not S3-backed (NotS3). A d1 blob is
    ///    read through the local store by `stores.objects` instead.
    /// 2. `content_objects` — `content/<nonce>.bin` with none/brotli encoding,
    ///    decoded size, stored size, crc32 and sha256 of the decoded bytes.
    /// 3. Native `.narou-transfer/.refs/` illustration marker (pool or legacy
    ///    physical key already resolved by NativeRemoteStore).
    /// 4. Pooled/legacy illustration or direct S3 key: one S3 metadata probe
    ///    chooses the existing physical layout and presigns it.
    ///
    /// No object is rewritten. The returned URL is a short-lived read grant and
    /// must never be logged.
    pub async fn presigned_input_resolved(
        &self,
        key: &ObjectKey,
        ttl_secs: u64,
    ) -> Result<PresignedInput> {
        let expires_at =
            chrono::Utc::now() + chrono::Duration::seconds(ttl_secs.min(i64::MAX as u64) as i64);
        let Some(s3) = &self.s3 else {
            if let Some(row) = self.primary.transfer_reference(key)? {
                return Ok(match row.backend.as_str() {
                    "s3" => PresignedInput::S3NotConfigured,
                    _ => PresignedInput::NotS3 {
                        backend: row.backend,
                    },
                });
            }
            if self.primary.content_object(key)?.is_some() {
                return Ok(PresignedInput::S3NotConfigured);
            }
            return Ok(PresignedInput::Missing);
        };
        if let Some(row) = self.primary.transfer_reference(key)? {
            return Ok(match row.backend.as_str() {
                "s3" => {
                    if row.blob_key.is_empty() {
                        PresignedInput::Missing
                    } else {
                        let url = s3.presign_storage_key(&row.blob_key, ttl_secs);
                        PresignedInput::Ready(PresignedObject {
                            url,
                            size: row.size,
                            stored_size: row.size,
                            encoding: "none".to_string(),
                            crc32: None,
                            sha256: (!row.sha256.is_empty()).then_some(row.sha256),
                            expires_in_secs: ttl_secs,
                            expires_at,
                            source: PresignedInputSource::TransferReference,
                        })
                    }
                }
                other => PresignedInput::NotS3 {
                    backend: other.to_string(),
                },
            });
        }
        if let Some(row) = self.primary.content_object(key)? {
            let url = s3.presign_storage_key(&row.blob_key, ttl_secs);
            return Ok(PresignedInput::Ready(PresignedObject {
                url,
                size: row.size,
                stored_size: row.stored_size,
                encoding: row.encoding,
                crc32: Some(row.crc32),
                sha256: Some(row.sha256),
                expires_in_secs: ttl_secs,
                expires_at,
                source: PresignedInputSource::ContentObject,
            }));
        }
        if let Some(reference) = self.primary.remote_reference(key).await? {
            if reference.physical.is_empty() {
                return Ok(PresignedInput::NotS3 {
                    backend: "deleted".to_string(),
                });
            }
            let url = s3.presign_storage_key(&reference.physical, ttl_secs);
            return Ok(PresignedInput::Ready(PresignedObject {
                url,
                size: reference.size,
                stored_size: reference.size,
                encoding: "none".to_string(),
                crc32: None,
                sha256: (!reference.sha256.is_empty()).then_some(reference.sha256),
                expires_in_secs: ttl_secs,
                expires_at,
                source: PresignedInputSource::RemoteMarker,
            }));
        }
        if let Some((metadata, url)) = s3.stat_with_presigned_get(key, ttl_secs).await? {
            let illustration = crate::platform::is_illustration_key(key);
            return Ok(PresignedInput::Ready(PresignedObject {
                url,
                size: metadata.size,
                stored_size: metadata.size,
                encoding: "none".to_string(),
                crc32: None,
                sha256: None,
                expires_in_secs: ttl_secs,
                expires_at,
                source: if illustration {
                    PresignedInputSource::Illustration
                } else {
                    PresignedInputSource::DirectKey
                },
            }));
        }
        Ok(PresignedInput::Missing)
    }

    /// Convenience form of `presigned_input_resolved` returning only `Ready`.
    pub async fn presigned_input_async(
        &self,
        key: &ObjectKey,
        ttl_secs: u64,
    ) -> Result<Option<PresignedObject>> {
        Ok(match self.presigned_input_resolved(key, ttl_secs).await? {
            PresignedInput::Ready(object) => Some(object),
            PresignedInput::Missing
            | PresignedInput::NotS3 { .. }
            | PresignedInput::S3NotConfigured => None,
        })
    }

    /// Blocking convenience for CLI/tests. Uses the native runtime bridge so it
    /// is safe from synchronous contexts and from inside a Tokio runtime.
    pub fn presigned_input(
        &self,
        key: &ObjectKey,
        ttl_secs: u64,
    ) -> Result<Option<PresignedObject>> {
        crate::native::materialization::block_on(self.presigned_input_async(key, ttl_secs))
    }

    /// Explicit GC: delete only `content_garbage` rows whose `not_before` has
    /// passed and that are referenced by neither `content_objects` nor
    /// `transfer_object_refs`. Publishing never calls this automatically.
    pub fn collect_content_garbage(&self, limit: usize) -> Result<u64> {
        let backend = crate::native::s3::content_backend_choice()?;
        if backend != ContentBackend::S3 {
            return Ok(0);
        }
        let s3 = self
            .s3
            .as_ref()
            .ok_or_else(|| platform_error("S3 content storage is not configured"))?;
        let store = S3ContentStore::new(self.primary.clone(), s3.clone(), false);
        crate::native::materialization::block_on(store.collect_garbage(limit))
    }
}
