//! Native Server S3 primary content backend contract tests.
//!
//! All S3 traffic goes to a local in-process fake S3-compatible HTTP server.
//! No real credentials or network endpoints are used.

#![cfg(feature = "native-runtime")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::IntoResponse;
use narou_rs::native::object_store::{NativeStores, PresignedInput, PresignedInputSource};
use narou_rs::native::s3::ContentBackend;
use narou_rs::platform::{
    NovelAccessFence, ObjectKey, ObjectPrefix, encode_object_payload, object_crc32,
};
use parking_lot::Mutex as ParkingMutex;
use sha2::{Digest, Sha256};

// --- process environment guard -------------------------------------------------------

static ENV_LOCK: ParkingMutex<()> = ParkingMutex::new(());

const ENV_KEYS: &[&str] = &[
    "NAROU_RS_LEGACY_YAML",
    "NAROU_RS_PROFILE",
    "NAROU_RS_ASSET_BACKEND",
    "NAROU_RS_CONTENT_BACKEND",
    "NAROU_RS_S3_TIMEOUT_SECONDS",
    "NAROU_RS_S3_MAX_RETRIES",
    "NAROU_RS_S3_MAX_CONNECTIONS",
    "S3_ENDPOINT",
    "S3_BUCKET",
    "S3_REGION",
    "S3_PREFIX",
    "S3_ACCESS_KEY_ID",
    "S3_SECRET_ACCESS_KEY",
];

struct EnvGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
    }
}

fn clean_env() -> EnvGuard {
    let guard = EnvGuard {
        _lock: ENV_LOCK.lock(),
    };
    for key in ENV_KEYS {
        unsafe { std::env::remove_var(key) };
    }
    guard
}

fn configure_s3(address: std::net::SocketAddr, content: &str, asset: &str) {
    unsafe {
        std::env::set_var("NAROU_RS_CONTENT_BACKEND", content);
        std::env::set_var("NAROU_RS_ASSET_BACKEND", asset);
        std::env::set_var("S3_ENDPOINT", format!("http://{address}"));
        std::env::set_var("S3_BUCKET", "bucket");
        std::env::set_var("S3_REGION", "us-east-1");
        std::env::set_var("S3_PREFIX", "fixture");
        std::env::set_var("S3_ACCESS_KEY_ID", "fixture-key");
        std::env::set_var("S3_SECRET_ACCESS_KEY", "fixture-secret");
        std::env::set_var("NAROU_RS_S3_MAX_RETRIES", "0");
    }
}

// --- local fake S3 ------------------------------------------------------------------

#[derive(Default)]
struct FakeState {
    objects: BTreeMap<String, Vec<u8>>,
    requests: Vec<(String, String)>,
    fail_puts: bool,
    wasabi_empty_range_416: bool,
}

struct FakeS3 {
    state: Arc<Mutex<FakeState>>,
    address: std::net::SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for FakeS3 {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn decoded_path(value: &str) -> String {
    let mut input = value.bytes();
    let mut output = Vec::with_capacity(value.len());
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let hi = input.next().unwrap();
            let lo = input.next().unwrap();
            let pair = [hi, lo];
            output.push(u8::from_str_radix(std::str::from_utf8(&pair).unwrap(), 16).unwrap());
        } else {
            output.push(byte);
        }
    }
    String::from_utf8(output).unwrap()
}

fn etag_of(bytes: &[u8]) -> String {
    format!("\"{:08x}\"", crc32fast::hash(bytes))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl FakeS3 {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(FakeState::default()));
        let server_state = state.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let thread = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let app = axum::Router::new().fallback(axum::routing::any(
                    move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                        let state = server_state.clone();
                        async move {
                            let path = decoded_path(uri.path());
                            let query: BTreeMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
                            let mut guard = state.lock().unwrap();
                            guard.requests.push((method.to_string(), path.clone()));
                            if method == Method::GET && (path == "/bucket" || path == "/bucket/") {
                                let prefix = format!("/bucket/{}{}", query.get("prefix").map(String::as_str).unwrap_or(""), "");
                                let after = query.get("start-after").or_else(|| query.get("continuation-token")).cloned().unwrap_or_default();
                                let mut entries: Vec<(String, usize)> = guard.objects.iter()
                                    .filter(|(key, _)| key.starts_with(&prefix) && key.as_str() > after.as_str())
                                    .map(|(key, bytes)| (key.strip_prefix("/bucket/").unwrap().to_string(), bytes.len()))
                                    .collect();
                                entries.sort();
                                let truncated = entries.len() > 1000;
                                let entries = if truncated { &entries[..1000] } else { &entries[..] };
                                let contents = entries.iter().map(|(key, size)| format!(
                                    "<Contents><Key>{}</Key><Size>{size}</Size></Contents>", xml_escape(key)
                                )).collect::<String>();
                                return ([(header::CONTENT_TYPE, "application/xml")], format!(
                                    "<ListBucketResult><IsTruncated>{truncated}</IsTruncated>{contents}</ListBucketResult>"
                                )).into_response();
                            }
                            if method == Method::GET && path == "/bucket" {
                                return ([(header::CONTENT_TYPE, "application/xml")],
                                    "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>").into_response();
                            }
                            if method == Method::POST {
                                return (StatusCode::NOT_IMPLEMENTED, "multipart not implemented in this fixture").into_response();
                            }
                            if method == Method::PUT {
                                if let Some(source) = headers.get("x-amz-copy-source") {
                                    let source = decoded_path(source.to_str().unwrap());
                                    let Some(bytes) = guard.objects.get(&source).cloned() else {
                                        return StatusCode::NOT_FOUND.into_response();
                                    };
                                    let digest = etag_of(&bytes);
                                    guard.objects.insert(path, bytes);
                                    return ([(header::CONTENT_TYPE, "application/xml")],
                                        format!("<CopyObjectResult><LastModified>2026-12-25T00:00:00.000Z</LastModified><ETag>{digest}</ETag></CopyObjectResult>")).into_response();
                                }
                                if guard.fail_puts {
                                    return (StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code></Error>").into_response();
                                }
                                let bytes = body.to_vec();
                                let digest = etag_of(&bytes);
                                guard.objects.insert(path, bytes);
                                return ([(header::ETAG, digest)], "").into_response();
                            }
                            if method == Method::DELETE {
                                guard.objects.remove(&path);
                                return StatusCode::NO_CONTENT.into_response();
                            }
                            if method == Method::GET {
                                let Some(bytes) = guard.objects.get(&path).cloned() else {
                                    return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>").into_response();
                                };
                                let etag = etag_of(&bytes);
                                if let Some(range) = headers.get(header::RANGE) {
                                    let spec = range.to_str().unwrap().trim().strip_prefix("bytes=").unwrap();
                                    let (start, end) = spec.split_once('-').unwrap();
                                    let start: usize = start.parse().unwrap();
                                    let end: usize = if end.is_empty() { bytes.len().saturating_sub(1) } else { end.parse().unwrap() };
                                    // Wasabi answers Range bytes=0-0 on a zero-byte object with
                                    // 416 and no Content-Range header (unlike the normal branch below).
                                    if bytes.is_empty() && guard.wasabi_empty_range_416 {
                                        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                                    }
                                    if bytes.is_empty() || start > end || start >= bytes.len() {
                                        return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{}", bytes.len()))]).into_response();
                                    }
                                    let end = end.min(bytes.len() - 1);
                                    return (StatusCode::PARTIAL_CONTENT, [
                                        (header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", bytes.len())),
                                        (header::ETAG, etag),
                                        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                                    ], bytes[start..=end].to_vec()).into_response();
                                }
                                return ([(header::ETAG, etag), (header::CONTENT_TYPE, "application/octet-stream".to_string())], bytes).into_response();
                            }
                            StatusCode::METHOD_NOT_ALLOWED.into_response()
                        }
                    },
                ));
                axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app)
                    .with_graceful_shutdown(async { let _ = stopped.await; })
                    .await.unwrap();
            });
        });
        Self {
            state,
            address,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    fn put_prebuilt(&self, bucket_path: &str, bytes: Vec<u8>) {
        self.state
            .lock()
            .unwrap()
            .objects
            .insert(bucket_path.to_string(), bytes);
    }

    fn get(&self, bucket_path: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().objects.get(bucket_path).cloned()
    }

    fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    fn writes(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(method, _)| method != "GET")
            .count()
    }

    fn set_fail_puts(&self, fail: bool) {
        self.state.lock().unwrap().fail_puts = fail;
    }

    fn set_wasabi_empty_range_416(&self, enabled: bool) {
        self.state.lock().unwrap().wasabi_empty_range_416 = enabled;
    }
}

// --- fixture library ----------------------------------------------------------------

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn key(value: &str) -> ObjectKey {
    ObjectKey::try_new(value).unwrap()
}

fn fresh_sqlite_library() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
    std::fs::write(temp.path().join(".narou/storage-backend"), "sqlite").unwrap();
    let db = narou_rs::native::sqlite::state::active_for(&temp.path().join(".narou"))
        .expect("fresh sqlite state");
    drop(db);
    temp
}

fn seed_content_row(
    root: &Path,
    object_key: &str,
    blob_key: &str,
    decoded: &[u8],
    forced_encoding: Option<&str>,
    verified: bool,
) -> Vec<u8> {
    let crc = object_crc32(decoded);
    let sha = hex::encode(Sha256::digest(decoded));
    let (stored, encoding) = encode_object_payload(decoded);
    let encoding = forced_encoding.unwrap_or(encoding.as_str()).to_string();
    let stored: Vec<u8> = if encoding == "none" {
        decoded.to_vec()
    } else {
        stored.into_owned()
    };
    let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
    let conn = db.conn();
    let conn = conn.lock();
    conn.execute(
        "INSERT INTO content_objects(object_key,blob_key,size,stored_size,encoding,crc32,sha256,updated_at,content_type,verified)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        rusqlite::params![
            object_key, blob_key, decoded.len() as i64, stored.len() as i64, encoding, crc as i64, sha,
            "2026-12-25T00:00:00.000000Z", "application/x-yaml; charset=utf-8", i64::from(verified)
        ],
    ).unwrap();
    stored
}

fn row_for(root: &Path, object_key: &str) -> Option<(String, i64, i64, String, u32, String, i64)> {
    let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
    let conn = db.conn();
    let conn = conn.lock();
    conn.query_row(
        "SELECT blob_key,size,stored_size,encoding,crc32,sha256,verified FROM content_objects WHERE object_key=?",
        [object_key],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get::<_, i64>(4)? as u32, row.get(5)?, row.get(6)?)),
    ).ok()
}

fn garbage_rows(root: &Path) -> Vec<(String, String)> {
    let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
    let conn = db.conn();
    let conn = conn.lock();
    let mut stmt = conn
        .prepare("SELECT blob_key,not_before FROM content_garbage ORDER BY blob_key")
        .unwrap();
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn table_count(root: &Path, table: &str) -> i64 {
    let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
    let conn = db.conn();
    let conn = conn.lock();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn collect(mut stream: narou_rs::platform::AssetStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    futures::executor::block_on(async {
        use futures::StreamExt;
        while let Some(chunk) = stream.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
    });
    bytes
}

// --- tests --------------------------------------------------------------------------

#[test]
fn migration_18_adds_worker_content_schema_and_legacy_guards() {
    let _env = clean_env();
    let temp = fresh_sqlite_library();
    let db = narou_rs::native::sqlite::state::active_for(&temp.path().join(".narou")).unwrap();
    let conn = db.conn();
    let conn = conn.lock();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 18);
    for name in [
        "content_objects",
        "content_garbage",
        "content_deletions",
        "legacy_object_retirements",
        "content_migration_lock",
        "legacy_content_objects",
    ] {
        let found: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name=?",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "missing {name}");
    }
    for trigger in [
        "content_legacy_insert_guard",
        "content_legacy_update_guard",
        "content_legacy_delete_guard",
        "transfer_ref_delete_garbage",
        "transfer_ref_replace_garbage",
        "transfer_content_insert_revision",
        "transfer_content_update_revision",
        "transfer_content_delete_revision",
    ] {
        let found: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name=?",
                [trigger],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "missing trigger {trigger}");
    }
    let legacy_key = "novels/site/title/本文/1 第一話.yaml";
    // Default marker (d1): legacy local body writes remain allowed.
    conn.execute("INSERT INTO objects(object_key,size,updated_at,content_type,encoding,crc32,data) VALUES (?1,1,'t',NULL,'none',0,X'41')", [legacy_key]).unwrap();
    conn.execute("DELETE FROM objects WHERE object_key=?1", [legacy_key])
        .unwrap();
    // Once the S3 marker is published, legacy body writes/deletions are rejected.
    conn.execute("INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','\"s3\"','s3')", []).unwrap();
    let insert = conn.execute("INSERT INTO objects(object_key,size,updated_at,content_type,encoding,crc32,data) VALUES (?1,1,'t',NULL,'none',0,X'41')", [legacy_key]);
    assert!(
        insert.is_err(),
        "legacy body insert must be rejected while content backend is S3"
    );
    conn.execute("INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','\"d1\"','d1') ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json,value_yaml=excluded.value_yaml", []).unwrap();
    conn.execute("INSERT INTO objects(object_key,size,updated_at,content_type,encoding,crc32,data) VALUES (?1,1,'t',NULL,'none',0,X'41')", [legacy_key]).unwrap();
    conn.execute("INSERT INTO app_state(scope,key,value_json,value_yaml) VALUES ('inv','content_backend','\"s3\"','s3') ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json,value_yaml=excluded.value_yaml", []).unwrap();
    let delete = conn.execute("DELETE FROM objects WHERE object_key=?1", [legacy_key]);
    assert!(
        delete.is_err(),
        "legacy body delete must require the content transaction"
    );
    let view_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM legacy_content_objects WHERE object_key=?1",
            [legacy_key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(view_count, 1);
}

#[test]
fn worker_content_objects_read_without_rewrite_for_brotli_and_none() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();

    let brotli_key = "novels/site/title/本文/1 第一話.yaml";
    let brotli_data =
        format!("第一章の本文です。{}", "あいうえおかきくけこ".repeat(120)).into_bytes();
    let brotli_stored = seed_content_row(
        root,
        brotli_key,
        "content/0123456789abcdef0123456789abcdef.bin",
        &brotli_data,
        Some("brotli"),
        true,
    );
    assert!(
        brotli_stored.len() < brotli_data.len(),
        "fixture must actually compress"
    );
    s3.put_prebuilt(
        "/bucket/fixture/content/0123456789abcdef0123456789abcdef.bin",
        brotli_stored.clone(),
    );

    let none_key = "novels/site/title/本文/2 第二話.yaml";
    let none_data = b"plain body without compression".to_vec();
    let none_stored = seed_content_row(
        root,
        none_key,
        "content/fedcba9876543210fedcba9876543210.bin",
        &none_data,
        Some("none"),
        true,
    );
    assert_eq!(none_stored, none_data);
    s3.put_prebuilt(
        "/bucket/fixture/content/fedcba9876543210fedcba9876543210.bin",
        none_stored.clone(),
    );

    let stores = NativeStores::for_narou_root(root).unwrap();
    assert_eq!(stores.content_backend(), ContentBackend::S3);
    assert!(stores.s3.is_some());
    let runtime = runtime();
    runtime.block_on(async {
        // read_small decodes and verifies both codecs.
        assert_eq!(
            stores
                .objects
                .read_small(&key(brotli_key))
                .await
                .unwrap()
                .unwrap(),
            brotli_data
        );
        assert_eq!(
            stores
                .objects
                .read_small(&key(none_key))
                .await
                .unwrap()
                .unwrap(),
            none_data
        );
        assert_eq!(
            stores
                .objects
                .read_small(&key(brotli_key))
                .await
                .unwrap()
                .unwrap(),
            brotli_data
        );

        // stat reports decoded size/content_type/updated_at from the Worker row.
        let meta = stores
            .objects
            .stat(&key(brotli_key))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(meta.size, brotli_data.len() as u64);
        assert_eq!(
            meta.content_type.as_deref(),
            Some("application/x-yaml; charset=utf-8")
        );
        assert!(meta.last_modified.is_some());

        // Range reads: raw slice for encoding=none, decoded slice for brotli.
        assert_eq!(
            stores
                .assets
                .read_range(&key(none_key), 6..15)
                .await
                .unwrap()
                .unwrap(),
            b"body with"
        );
        assert_eq!(
            stores
                .assets
                .read_range(&key(brotli_key), 3..20)
                .await
                .unwrap()
                .unwrap(),
            &brotli_data[3..20]
        );
        let mut ranged = stores
            .assets
            .read_stream_range(&key(brotli_key), 100..160)
            .await
            .unwrap()
            .unwrap();
        let mut collected = Vec::new();
        use futures::StreamExt;
        while let Some(chunk) = ranged.next().await {
            collected.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(collected, &brotli_data[100..160]);
        // Full stream drain verifies CRC and SHA-256 at EOF.
        let stream = stores
            .assets
            .read_stream(&key(brotli_key))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(collect(stream), brotli_data);

        // Listing merges content_objects rows.
        let page = stores
            .objects
            .list_page(&narou_rs::platform::ObjectListRequest::new(
                ObjectPrefix::new("novels/site/title/本文").unwrap(),
                std::num::NonZeroUsize::new(10).unwrap(),
            ))
            .await
            .unwrap();
        let listed: Vec<String> = page
            .objects
            .iter()
            .map(|meta| meta.key.to_string())
            .collect();
        assert!(listed.contains(&brotli_key.to_string()), "{listed:?}");
        assert!(listed.contains(&none_key.to_string()), "{listed:?}");
    });

    // Existing Worker rows were read in place: no PUT/POST/DELETE, no key or codec rewrite.
    assert_eq!(
        s3.writes(),
        0,
        "reads must not rewrite Worker objects: {:?}",
        s3.state.lock().unwrap().requests
    );
    assert_eq!(
        s3.get("/bucket/fixture/content/0123456789abcdef0123456789abcdef.bin")
            .unwrap(),
        brotli_stored
    );
    assert_eq!(
        row_for(root, brotli_key).unwrap().0,
        "content/0123456789abcdef0123456789abcdef.bin"
    );
    assert_eq!(row_for(root, brotli_key).unwrap().3, "brotli");
    assert_eq!(
        row_for(root, none_key).unwrap().0,
        "content/fedcba9876543210fedcba9876543210.bin"
    );
    assert!(garbage_rows(root).is_empty());
    assert_eq!(table_count(root, "objects"), 0);

    // Corrupting the stored blob must fail verification rather than serve bad bytes.
    let corrupt = b"X".repeat(brotli_stored.len());
    s3.put_prebuilt(
        "/bucket/fixture/content/0123456789abcdef0123456789abcdef.bin",
        corrupt,
    );
    let stores = NativeStores::for_narou_root(root).unwrap();
    runtime.block_on(async {
        let error = stores
            .objects
            .read_small(&key(brotli_key))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mismatch") || error.contains("exceeds") || error.contains("content"),
            "{error}"
        );
    });
}

#[test]
fn transfer_refs_resolve_s3_raw_deleted_and_local_d1_backends() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();

    let raw_key = "novels/site/title/novel.txt";
    let raw_data = b"converted text stored as a raw transfer reference".to_vec();
    let raw_sha = hex::encode(Sha256::digest(&raw_data));
    s3.put_prebuilt("/bucket/fixture/content/rawref.bin", raw_data.clone());

    let deleted_key = "novels/site/title/本文/9 削除済み.yaml";
    let d1_key = "novels/site/title/本文/5 ローカル.yaml";
    let d1_physical = ".narou-transfer/data/d1fixture";
    let d1_data = b"legacy D1 body bytes".to_vec();
    let d1_sha = hex::encode(Sha256::digest(&d1_data));

    {
        let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
        let conn = db.conn();
        let conn = conn.lock();
        conn.execute(
            "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,?2,?3,?4,'s3',?5,'')",
            rusqlite::params![raw_key, "content/rawref.bin", raw_data.len() as i64, raw_sha, "2026-12-25T00:00:00.000000Z"],
        ).unwrap();
        conn.execute(
            "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,'',0,'','deleted',?2,'')",
            rusqlite::params![deleted_key, "2026-12-25T00:00:00.000000Z"],
        ).unwrap();
        conn.execute(
            "INSERT INTO objects(object_key,size,updated_at,content_type,encoding,crc32,data) VALUES (?1,?2,?3,NULL,'none',?4,?5)",
            rusqlite::params![d1_physical, d1_data.len() as i64, "2026-12-25T00:00:00.000000Z", object_crc32(&d1_data) as i64, d1_data.as_slice()],
        ).unwrap();
        let generation: String = conn
            .query_row(
                "SELECT generation FROM objects WHERE object_key=?",
                [d1_physical],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,?2,?3,?4,'d1',?5,?6)",
            rusqlite::params![d1_key, d1_physical, d1_data.len() as i64, d1_sha, "2026-12-25T00:00:00.000000Z", generation],
        ).unwrap();
    }

    let stores = NativeStores::for_narou_root(root).unwrap();
    let runtime = runtime();
    runtime.block_on(async {
        assert_eq!(
            stores
                .objects
                .read_small(&key(raw_key))
                .await
                .unwrap()
                .unwrap(),
            raw_data
        );
        assert_eq!(
            stores
                .assets
                .read_range(&key(raw_key), 10..18)
                .await
                .unwrap()
                .unwrap(),
            &raw_data[10..18]
        );
        let meta = stores.objects.stat(&key(raw_key)).await.unwrap().unwrap();
        assert_eq!(meta.size, raw_data.len() as u64);
        assert_eq!(meta.etag.as_deref(), Some(raw_sha.as_str()));
        // deleted ref: absent and hidden from listings.
        assert!(
            stores
                .objects
                .read_small(&key(deleted_key))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            stores
                .objects
                .stat(&key(deleted_key))
                .await
                .unwrap()
                .is_none()
        );
        let page = stores
            .objects
            .list_page(&narou_rs::platform::ObjectListRequest::new(
                ObjectPrefix::new("novels/site/title/本文").unwrap(),
                std::num::NonZeroUsize::new(10).unwrap(),
            ))
            .await
            .unwrap();
        assert!(
            !page
                .objects
                .iter()
                .any(|meta| meta.key.as_ref() == deleted_key)
        );
        // d1 ref reads the bound local row without touching S3.
        assert_eq!(
            stores
                .objects
                .read_small(&key(d1_key))
                .await
                .unwrap()
                .unwrap(),
            d1_data
        );
    });
    assert_eq!(s3.writes(), 0);
    let gets = s3
        .state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|(m, p)| m == "GET" && p.contains("rawref"))
        .count();
    assert!(gets >= 2, "raw ref reads should hit the raw S3 blob");

    // Tampering with raw bytes must fail full reads (size/SHA verification).
    let mut tampered = raw_data.clone();
    tampered[0] ^= 0xff;
    s3.put_prebuilt("/bucket/fixture/content/rawref.bin", tampered);
    runtime.block_on(async {
        let error = stores
            .objects
            .read_small(&key(raw_key))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("mismatch"), "{error}");
    });
}

#[test]
fn zero_byte_s3_transfer_refs_survive_wasabi_headerless_416() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    s3.set_wasabi_empty_range_416(true);
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();

    let empty_key = "novels/site/title/本文/cache/2026.01.01@00.00.00/.version";
    let empty_blob = "content/zero-version.bin";
    let empty_sha = hex::encode(Sha256::digest(b""));
    s3.put_prebuilt(&format!("/bucket/fixture/{empty_blob}"), Vec::new());

    let missing_key = "novels/site/title/本文/cache/2026.01.02@00.00.00/.version";
    let missing_blob = "content/missing-version.bin";
    let bad_sha_key = "novels/site/title/本文/cache/2026.01.03@00.00.00/.version";
    let bad_sha_blob = "content/bad-sha-version.bin";
    s3.put_prebuilt(&format!("/bucket/fixture/{bad_sha_blob}"), Vec::new());
    {
        let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
        let conn = db.conn();
        let conn = conn.lock();
        let insert = |object_key: &str, blob_key: &str, sha: &str| {
            conn.execute(
                "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,?2,0,?3,'s3',?4,'')",
                rusqlite::params![object_key, blob_key, sha, "2026-12-25T00:00:00.000000Z"],
            )
            .unwrap();
        };
        insert(empty_key, empty_blob, &empty_sha);
        insert(missing_key, missing_blob, &empty_sha);
        insert(bad_sha_key, bad_sha_blob, &"0".repeat(64));
    }

    let stores = NativeStores::for_narou_root(root).unwrap();
    let runtime = runtime();
    runtime.block_on(async {
        // The exact failure path from compressed conversion: a zero-byte raw
        // reference read as a small object and as a full asset stream.
        assert_eq!(
            stores
                .objects
                .read_small(&key(empty_key))
                .await
                .unwrap()
                .unwrap(),
            Vec::<u8>::new()
        );
        let stream = stores
            .assets
            .read_stream_range(&key(empty_key), 0..u64::MAX)
            .await
            .unwrap()
            .expect("a zero-byte S3 reference must not be reported missing");
        assert!(collect(stream).is_empty());
        let metadata = stores.objects.stat(&key(empty_key)).await.unwrap().unwrap();
        assert_eq!(metadata.size, 0);

        // A genuinely missing blob still fails as an immutable reference loss.
        let error = stores
            .objects
            .read_small(&key(missing_key))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("immutable transfer reference is missing"),
            "{error}"
        );

        // Integrity verification still applies to zero-byte payloads.
        let error = stores
            .objects
            .read_small(&key(bad_sha_key))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("mismatch"), "{error}");
    });

    let requests = &s3.state.lock().unwrap().requests;
    let empty_gets = requests
        .iter()
        .filter(|(method, path)| method == "GET" && path.contains("zero-version.bin"))
        .count();
    assert!(
        empty_gets >= 4,
        "each zero-byte read must send the range probe and a plain existence GET: {requests:?}"
    );
}

#[test]
fn s3_write_creates_worker_row_and_superseded_blob_stays_in_garbage() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();
    let stores = NativeStores::for_narou_root(root).unwrap();
    let runtime = runtime();
    let content_key = key("novels/site/title/本文/1 第一話.yaml");
    let data = format!("新しくS3へ書く本文。{}", "漢字かな交じり文".repeat(80)).into_bytes();
    let prefix = ObjectPrefix::new("novels/site/title").unwrap();

    let fence = runtime.block_on(async { stores.primary.capture_writer(&prefix).await.unwrap() });
    runtime.block_on(async {
        stores
            .objects
            .write_small_guarded(&fence, &content_key, data.clone())
            .await
            .unwrap();
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            data
        );
    });

    let (blob1, size1, stored1, encoding1, crc1, sha1, verified1) =
        row_for(root, content_key.as_ref()).expect("content row");
    assert!(
        blob1.starts_with("content/") && blob1.ends_with(".bin"),
        "{blob1}"
    );
    assert_eq!(size1, data.len() as i64);
    assert_eq!(encoding1, "brotli");
    assert!(stored1 > 0 && stored1 < size1);
    assert_eq!(crc1, object_crc32(&data));
    assert_eq!(sha1, hex::encode(Sha256::digest(&data)));
    assert_eq!(verified1, 1);
    let stored_blob = s3
        .get(&format!("/bucket/fixture/{blob1}"))
        .expect("S3 blob uploaded");
    assert_eq!(stored_blob.len() as i64, stored1);
    // New write is NOT stored in local objects, and the reservation is cleared.
    assert_eq!(table_count(root, "objects"), 0);
    assert!(garbage_rows(root).iter().all(|(blob, _)| blob != &blob1));
    let marker: String = {
        let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
        let conn = db.conn();
        let conn = conn.lock();
        conn.query_row(
            "SELECT value_json FROM app_state WHERE scope='inv' AND key='content_backend'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(marker, "\"s3\"");

    // Superseding write: old blob moves to content_garbage (future), stays in S3.
    let data2 = format!("二度目の本文。{}", "更新された本文です。".repeat(70)).into_bytes();
    runtime.block_on(async {
        stores
            .objects
            .write_small_guarded(&fence, &content_key, data2.clone())
            .await
            .unwrap();
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            data2
        );
    });
    let (blob2, _, _, _, _, sha2, _) = row_for(root, content_key.as_ref()).unwrap();
    assert_ne!(blob1, blob2);
    assert_eq!(sha2, hex::encode(Sha256::digest(&data2)));
    let garbage = garbage_rows(root);
    let old = garbage
        .iter()
        .find(|(blob, _)| blob == &blob1)
        .expect("old blob queued in content_garbage");
    let not_before = chrono::DateTime::parse_from_rfc3339(&old.1)
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert!(
        not_before > chrono::Utc::now(),
        "superseded blob must be queued for a future GC: {}",
        old.1
    );
    assert_eq!(
        s3.get(&format!("/bucket/fixture/{blob1}")).unwrap(),
        stored_blob,
        "old S3 blob must not be deleted on replace"
    );
    assert!(s3.get(&format!("/bucket/fixture/{blob2}")).is_some());
    assert_eq!(s3.writes(), 2, "only the two content PUTs, no S3 DELETE");
    assert!(
        s3.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|(method, _)| method != "DELETE")
    );

    // Unconditional write_small (no fence) also uses the Worker layout.
    let data3 = b"third body".to_vec();
    runtime.block_on(async {
        stores
            .objects
            .write_small(&content_key, data3.clone())
            .await
            .unwrap();
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            data3
        );
    });
    let (blob3, _, _, encoding3, _, _, _) = row_for(root, content_key.as_ref()).unwrap();
    assert_ne!(blob2, blob3);
    assert_eq!(encoding3, "none");
    assert!(garbage_rows(root).iter().any(|(blob, _)| blob == &blob2));
}

#[test]
fn failed_s3_write_keeps_previous_content_and_tracks_reservation() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();
    let stores = NativeStores::for_narou_root(root).unwrap();
    let runtime = runtime();
    let content_key = key("novels/site/title/本文/1 第一話.yaml");
    let original = b"original content that must survive".to_vec();

    runtime.block_on(async {
        stores
            .objects
            .write_small(&content_key, original.clone())
            .await
            .unwrap();
    });
    let (good_blob, good_size, _, _, good_crc, good_sha, _) =
        row_for(root, content_key.as_ref()).unwrap();
    let before_garbage = garbage_rows(root);

    s3.set_fail_puts(true);
    let replacement = b"replacement content that fails to upload".to_vec();
    runtime.block_on(async {
        let error = stores
            .objects
            .write_small(&content_key, replacement.clone())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("403") || error.to_lowercase().contains("s3 put"),
            "{error}"
        );
        // Previous content remains readable and the row is unchanged.
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            original
        );
    });
    let after = row_for(root, content_key.as_ref()).unwrap();
    assert_eq!(
        (after.0.as_str(), after.1, after.4, after.5.as_str()),
        (good_blob.as_str(), good_size, good_crc, good_sha.as_str())
    );
    assert_eq!(table_count(root, "objects"), 0);
    let garbage = garbage_rows(root);
    let new_entries: Vec<_> = garbage
        .iter()
        .filter(|(blob, _)| !before_garbage.iter().any(|(old, _)| old == blob))
        .collect();
    assert_eq!(
        new_entries.len(),
        1,
        "failed upload blob must be reserved for GC: {garbage:?}"
    );
    let new_blob = &new_entries[0].0;
    assert!(new_blob.starts_with("content/") && new_blob.ends_with(".bin"));
    let not_before = chrono::DateTime::parse_from_rfc3339(&new_entries[0].1)
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert!(not_before > chrono::Utc::now());
    assert!(
        s3.get(&format!("/bucket/fixture/{new_blob}")).is_none(),
        "failed PUT must not leave a published blob"
    );
    assert!(s3.get(&format!("/bucket/fixture/{good_blob}")).is_some());

    // Recovery after the failure: a later successful write publishes normally.
    s3.set_fail_puts(false);
    let recovered = b"content after recovery".to_vec();
    runtime.block_on(async {
        stores
            .objects
            .write_small(&content_key, recovered.clone())
            .await
            .unwrap();
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            recovered
        );
    });
    let (recovered_blob, _, _, _, _, recovered_sha, _) =
        row_for(root, content_key.as_ref()).unwrap();
    assert_ne!(recovered_blob, good_blob);
    assert_eq!(recovered_sha, hex::encode(Sha256::digest(&recovered)));
    assert!(
        garbage_rows(root)
            .iter()
            .any(|(blob, _)| blob == &good_blob),
        "superseded good blob queued after recovery"
    );
}

#[test]
fn local_default_path_remains_sqlite_and_never_touches_s3() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    // Explicit local backend: even with S3 settings present, no S3 traffic may occur.
    unsafe {
        std::env::set_var("NAROU_RS_CONTENT_BACKEND", "sqlite");
        std::env::set_var("NAROU_RS_ASSET_BACKEND", "local");
        std::env::set_var("S3_ENDPOINT", format!("http://{}", s3.address));
        std::env::set_var("S3_BUCKET", "bucket");
        std::env::set_var("S3_REGION", "us-east-1");
        std::env::set_var("S3_PREFIX", "fixture");
        std::env::set_var("S3_ACCESS_KEY_ID", "fixture-key");
        std::env::set_var("S3_SECRET_ACCESS_KEY", "fixture-secret");
    }
    let temp = fresh_sqlite_library();
    let root = temp.path();
    let stores = NativeStores::for_narou_root(root).unwrap();
    assert_eq!(stores.content_backend(), ContentBackend::Sqlite);
    assert!(stores.s3.is_none());
    let runtime = runtime();
    let content_key = key("novels/site/title/本文/1 第一話.yaml");
    let data = format!("local body {}", "あ".repeat(700)).into_bytes();
    runtime.block_on(async {
        stores
            .objects
            .write_small(&content_key, data.clone())
            .await
            .unwrap();
        assert_eq!(
            stores
                .objects
                .read_small(&content_key)
                .await
                .unwrap()
                .unwrap(),
            data
        );
        assert_eq!(
            stores
                .assets
                .read_range(&content_key, 0..5)
                .await
                .unwrap()
                .unwrap(),
            b"local"
        );
    });
    assert_eq!(s3.request_count(), 0, "local default must never touch S3");
    assert_eq!(table_count(root, "content_objects"), 0);
    assert_eq!(table_count(root, "content_garbage"), 0);
    let (blob, size, encoding): (String, i64, String) = {
        let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
        let conn = db.conn();
        let conn = conn.lock();
        conn.query_row(
            "SELECT object_key,size,encoding FROM objects WHERE object_key=?",
            [content_key.as_ref()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    };
    assert_eq!(blob, content_key.as_ref());
    assert_eq!(size, data.len() as i64);
    assert!(encoding == "brotli" || encoding == "none");
}

#[test]
fn presigned_input_resolves_worker_refs_content_and_pooled_illustrations() {
    let _env = clean_env();
    let s3 = FakeS3::start();
    configure_s3(s3.address, "s3", "local");
    let temp = fresh_sqlite_library();
    let root = temp.path();

    let content_key = "novels/site/title/本文/1 第一話.yaml";
    let decoded = format!("presigned brotli body {}", "本文".repeat(200)).into_bytes();
    let stored = seed_content_row(
        root,
        content_key,
        "content/aaaabbbbccccddddeeeeffff00001111.bin",
        &decoded,
        Some("brotli"),
        true,
    );
    s3.put_prebuilt(
        "/bucket/fixture/content/aaaabbbbccccddddeeeeffff00001111.bin",
        stored,
    );

    let raw_key = "novels/site/title/novel.txt";
    let raw = b"raw referenced object".to_vec();
    let raw_sha = hex::encode(Sha256::digest(&raw));
    s3.put_prebuilt("/bucket/fixture/content/rawpresign.bin", raw.clone());
    let deleted_key = "novels/site/title/本文/2 削除.yaml";
    let illustration_key = "novels/site/title/挿絵/001.png";
    let illustration_pool = "illustrations/aWxsdXN0cmF0aW9uLWhhc2g.png";
    let illustration_bytes = b"\x89PNG fake illustration bytes".to_vec();
    s3.put_prebuilt(
        &format!("/bucket/fixture/{illustration_pool}"),
        illustration_bytes.clone(),
    );
    let direct_key = "generated/epub/book.epub";
    let direct_bytes = b"PK fake epub bytes".to_vec();
    s3.put_prebuilt(
        "/bucket/fixture/generated/epub/book.epub",
        direct_bytes.clone(),
    );

    {
        let db = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
        let conn = db.conn();
        let conn = conn.lock();
        conn.execute(
            "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,'content/rawpresign.bin',?2,?3,'s3',?4,'')",
            rusqlite::params![raw_key, raw.len() as i64, raw_sha, "2026-12-25T00:00:00.000000Z"],
        ).unwrap();
        conn.execute(
            "INSERT INTO transfer_object_refs(object_key,blob_key,size,sha256,backend,updated_at,blob_generation) VALUES (?1,'',0,'','deleted',?2,'')",
            rusqlite::params![deleted_key, "2026-12-25T00:00:00.000000Z"],
        ).unwrap();
        let prefix = "novels/site/title";
        let reference = serde_json::json!({
            "physical": illustration_pool,
            "size": illustration_bytes.len(),
            "sha256": hex::encode(Sha256::digest(&illustration_bytes)),
            "logical": illustration_key,
            "prefix": prefix,
            "etag": "\"pool-etag\"",
        });
        let reference_bytes = serde_json::to_vec(&reference).unwrap();
        let reference_crc = narou_rs::platform::object_crc32(&reference_bytes) as i64;
        conn.execute(
            "INSERT INTO objects(object_key,size,updated_at,content_type,encoding,crc32,data) VALUES (?1,?2,?3,'application/json','none',?4,?5)",
            rusqlite::params![
                format!(".narou-transfer/.refs/{illustration_key}"),
                reference_bytes.len() as i64,
                "2026-12-25T00:00:00.000000Z",
                reference_crc,
                reference_bytes,
            ],
        ).unwrap();
    }

    let stores = NativeStores::for_narou_root(root).unwrap();
    let runtime = runtime();
    runtime.block_on(async {
        let content = stores
            .presigned_input_resolved(&key(content_key), 120)
            .await
            .unwrap();
        match content {
            PresignedInput::Ready(object) => {
                assert_eq!(object.source, PresignedInputSource::ContentObject);
                assert_eq!(object.size, decoded.len() as u64);
                assert!(object.stored_size < object.size);
                assert_eq!(object.encoding, "brotli");
                assert_eq!(object.crc32, Some(object_crc32(&decoded)));
                assert_eq!(
                    object.sha256.as_deref(),
                    Some(hex::encode(Sha256::digest(&decoded)).as_str())
                );
                assert_eq!(object.expires_in_secs, 120);
                assert!(object.expires_at > chrono::Utc::now());
                assert!(
                    object
                        .url
                        .contains("/bucket/fixture/content/aaaabbbbccccddddeeeeffff00001111.bin"),
                    "{}",
                    object.url
                );
                assert!(
                    object.url.contains("X-Amz-Signature=")
                        || object.url.contains("x-amz-signature="),
                    "{}",
                    object.url
                );
            }
            other => panic!("expected Ready content, got {other:?}"),
        }

        let raw_result = stores
            .presigned_input_resolved(&key(raw_key), 60)
            .await
            .unwrap();
        match raw_result {
            PresignedInput::Ready(object) => {
                assert_eq!(object.source, PresignedInputSource::TransferReference);
                assert_eq!(object.size, raw.len() as u64);
                assert_eq!(object.stored_size, raw.len() as u64);
                assert_eq!(object.encoding, "none");
                assert_eq!(object.crc32, None);
                assert_eq!(object.sha256.as_deref(), Some(raw_sha.as_str()));
                assert!(
                    object
                        .url
                        .contains("/bucket/fixture/content/rawpresign.bin"),
                    "{}",
                    object.url
                );
            }
            other => panic!("expected Ready transfer ref, got {other:?}"),
        }

        match stores
            .presigned_input_resolved(&key(deleted_key), 60)
            .await
            .unwrap()
        {
            PresignedInput::NotS3 { backend } => assert_eq!(backend, "deleted"),
            other => panic!("expected NotS3 deleted, got {other:?}"),
        }

        match stores
            .presigned_input_resolved(&key(illustration_key), 90)
            .await
            .unwrap()
        {
            PresignedInput::Ready(object) => {
                assert_eq!(object.source, PresignedInputSource::RemoteMarker);
                assert_eq!(object.size, illustration_bytes.len() as u64);
                assert_eq!(
                    object.sha256.as_deref(),
                    Some(hex::encode(Sha256::digest(&illustration_bytes)).as_str())
                );
                assert!(
                    object
                        .url
                        .contains(&format!("/bucket/fixture/{illustration_pool}")),
                    "{}",
                    object.url
                );
            }
            other => panic!("expected Ready pooled illustration, got {other:?}"),
        }

        // Sync helper mirrors the async result.
        let sync = stores
            .presigned_input(&key(content_key), 30)
            .unwrap()
            .unwrap();
        assert_eq!(sync.encoding, "brotli");
        assert_eq!(sync.expires_in_secs, 30);

        match stores
            .presigned_input_resolved(&key(direct_key), 60)
            .await
            .unwrap()
        {
            PresignedInput::Ready(object) => {
                assert_eq!(object.source, PresignedInputSource::DirectKey);
                assert_eq!(object.size, direct_bytes.len() as u64);
                assert!(
                    object
                        .url
                        .contains("/bucket/fixture/generated/epub/book.epub"),
                    "{}",
                    object.url
                );
            }
            other => panic!("expected Ready direct key, got {other:?}"),
        }

        match stores
            .presigned_input_resolved(&key("novels/site/title/本文/404 欠落.yaml"), 60)
            .await
            .unwrap()
        {
            PresignedInput::Missing => {}
            other => panic!("expected Missing, got {other:?}"),
        }
    });
    assert_eq!(s3.writes(), 0, "presigning is read-only");
}

#[test]
fn content_s3_requires_sqlite_and_missing_settings_fail_closed() {
    let _env = clean_env();
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
    // No storage-backend marker: YAML/FS backend, so content S3 must be rejected.
    configure_s3("127.0.0.1:9".parse().unwrap(), "s3", "local");
    let error = match NativeStores::for_narou_root(temp.path()) {
        Ok(_) => panic!("content S3 on non-SQLite storage must fail closed"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("SQLite"), "{error}");

    // SQLite storage but missing S3 connection settings: fail closed, no secret leak.
    let sqlite_temp = fresh_sqlite_library();
    for key in [
        "S3_ENDPOINT",
        "S3_BUCKET",
        "S3_REGION",
        "S3_ACCESS_KEY_ID",
        "S3_SECRET_ACCESS_KEY",
    ] {
        unsafe { std::env::remove_var(key) };
    }
    let error = match NativeStores::for_narou_root(sqlite_temp.path()) {
        Ok(_) => panic!("content S3 without connection settings must fail closed"),
        Err(error) => error.to_string(),
    };
    assert!(error.to_lowercase().contains("s3"), "{error}");
    assert!(!error.contains("fixture-secret"), "{error}");
    // Invalid backend value also fails closed.
    unsafe { std::env::set_var("NAROU_RS_CONTENT_BACKEND", "bogus") };
    let error = match NativeStores::for_narou_root(sqlite_temp.path()) {
        Ok(_) => panic!("invalid content backend must fail closed"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("s3.content-backend"), "{error}");
}
