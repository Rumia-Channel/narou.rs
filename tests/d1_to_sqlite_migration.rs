//! End-to-end tests for narou db migrate-d1 (Worker D1/SQLite -> Native SQLite).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::Engine as _;
use rusqlite::{Connection, params};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};

fn narou_bin() -> &'static str {
    env!("CARGO_BIN_EXE_narou_rs")
}

fn run_cli(root: &Path, args: &[&str]) -> Output {
    Command::new(narou_bin())
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("narou_rs must run")
}

fn run_ok(root: &Path, args: &[&str]) -> String {
    let output = run_cli(root, args);
    assert!(
        output.status.success(),
        "narou {} failed with {}\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn prepare_library_root() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let narou = root.join(".narou");
    std::fs::create_dir_all(&narou).unwrap();
    std::fs::write(narou.join("storage-backend"), "sqlite\n").unwrap();
    (temp, root)
}

fn seed_target_sentinel(root: &Path) -> PathBuf {
    let db_path = root.join(".narou").join("db.sqlite");
    let conn = narou_rs::native::sqlite::open(&db_path).unwrap();
    {
        let guard = conn.lock();
        guard
            .execute(
                "INSERT INTO novels (
                    id, author, author_fold, title, title_fold, file_title,
                    toc_url, toc_url_fold, sitename, sitename_fold, last_update
                 ) VALUES (
                    5, 'sentinel author', 'sentinel author', 'sentinel title', 'sentinel title', 'sentinel',
                    'https://sentinel.example/5/', 'https://sentinel.example/5/', 'Sentinel', 'sentinel',
                    '2026-01-01T00:00:00Z'
                 )",
                [],
            )
            .unwrap();
    }
    drop(conn);
    db_path
}

fn snapshot_narou_dir(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries = Vec::new();
    let dir = root.join(".narou");
    if !dir.exists() {
        return entries;
    }
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Opening SQLite in WAL mode may touch WAL/SHM and lock files even
            // for read-only/dry-run commands; logical DB equality is checked
            // separately by database_logical_snapshot().
            if name.ends_with(".lock")
                || name == "db.sqlite"
                || name == "db.sqlite-wal"
                || name == "db.sqlite-shm"
            {
                continue;
            }
            entries.push((name, std::fs::read(entry.path()).unwrap()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn database_logical_snapshot(root: &Path) -> Vec<String> {
    let path = root.join(".narou").join("db.sqlite");
    let Ok(conn) = Connection::open(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap_or(-1);
    out.push(format!("user_version={version}"));
    let mut schema = conn
        .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
        .unwrap();
    for row in schema
        .query_map([], |row| {
            Ok(format!(
                "{}:{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?
            ))
        })
        .unwrap()
    {
        out.push(row.unwrap());
    }
    drop(schema);
    let table_names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for table in table_names {
        let quoted = table.replace('"', "\"\"");
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| {
                row.get(0)
            })
            .unwrap_or(-1);
        out.push(format!("{table}={count}"));
        if table == "novels" {
            let mut statement = conn
                .prepare("SELECT id, title, toc_url FROM novels ORDER BY id")
                .unwrap();
            for row in statement
                .query_map([], |row| {
                    Ok(format!(
                        "novel:{}:{}:{}",
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?
                    ))
                })
                .unwrap()
            {
                out.push(row.unwrap());
            }
        }
    }
    out
}

fn common_d1_schema() -> &'static str {
    r#"
CREATE TABLE novels (
    id INTEGER PRIMARY KEY,
    author TEXT NOT NULL, author_fold TEXT NOT NULL,
    title TEXT NOT NULL, title_fold TEXT NOT NULL, file_title TEXT NOT NULL,
    toc_url TEXT NOT NULL, toc_url_fold TEXT NOT NULL,
    sitename TEXT NOT NULL, sitename_fold TEXT NOT NULL,
    novel_type INTEGER NOT NULL DEFAULT 0, "end" INTEGER NOT NULL DEFAULT 0,
    last_update TEXT NOT NULL, new_arrivals_date TEXT,
    use_subdirectory INTEGER NOT NULL DEFAULT 0, general_firstup TEXT,
    novelupdated_at TEXT, general_lastup TEXT, last_mail_date TEXT,
    tags_json TEXT NOT NULL DEFAULT '[]', tags_fold TEXT NOT NULL DEFAULT '',
    tags_sort TEXT NOT NULL DEFAULT '',
    ncode TEXT, ncode_fold TEXT, domain TEXT, domain_fold TEXT,
    general_all_no INTEGER, length INTEGER, suspend INTEGER NOT NULL DEFAULT 0,
    is_narou INTEGER NOT NULL DEFAULT 0, last_check_date TEXT,
    status_sort TEXT NOT NULL DEFAULT '', convert_failure INTEGER NOT NULL DEFAULT 0,
    extra_fields_json TEXT NOT NULL DEFAULT '{}',
    extra_fields_yaml TEXT NOT NULL DEFAULT '{}',
    extra_fields_bytes INTEGER NOT NULL DEFAULT 2,
    requires_login INTEGER NOT NULL DEFAULT 0, login_session TEXT,
    attribute_tag TEXT
) STRICT;
CREATE TABLE novel_tags (
    novel_id INTEGER NOT NULL, position INTEGER NOT NULL,
    tag TEXT NOT NULL, tag_fold TEXT NOT NULL,
    PRIMARY KEY (novel_id, position), UNIQUE (novel_id, tag)
) STRICT;
CREATE TABLE frozen_novels (novel_id INTEGER PRIMARY KEY) STRICT;
CREATE TABLE app_state (
    scope TEXT NOT NULL, key TEXT NOT NULL,
    value_json TEXT NOT NULL, value_yaml TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (scope, key)
) STRICT;
"#
}

fn create_full_d1_source(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(common_d1_schema()).unwrap();
    conn.execute_batch(
        r#"
CREATE TABLE novel_outputs (
    novel_id INTEGER NOT NULL, kind TEXT NOT NULL, payload BLOB NOT NULL,
    updated_at TEXT NOT NULL, encoding TEXT NOT NULL DEFAULT 'none',
    PRIMARY KEY (novel_id, kind)
) STRICT;
CREATE TABLE section_bodies (
    body_hash BLOB PRIMARY KEY, size INTEGER NOT NULL,
    encoding TEXT NOT NULL DEFAULT 'none', crc32 INTEGER NOT NULL DEFAULT 0,
    data BLOB NOT NULL
) WITHOUT ROWID;
CREATE TABLE novel_sections (
    novel_id INTEGER NOT NULL, idx TEXT NOT NULL, subtitle TEXT,
    body_hash BLOB, PRIMARY KEY (novel_id, idx)
) WITHOUT ROWID;
CREATE TABLE novel_versions (
    id INTEGER PRIMARY KEY, novel_id INTEGER NOT NULL, parent_id INTEGER,
    origin TEXT NOT NULL, note TEXT, created_at TEXT NOT NULL
);
CREATE TABLE novel_version_sections (
    version_id INTEGER NOT NULL, idx TEXT NOT NULL, subtitle TEXT,
    body_hash BLOB, PRIMARY KEY (version_id, idx)
) WITHOUT ROWID;
CREATE TABLE novel_version_diffs (
    version_id INTEGER PRIMARY KEY, prev_version_id INTEGER,
    unified_diff TEXT NOT NULL, encoding TEXT NOT NULL DEFAULT 'none'
) WITHOUT ROWID;
CREATE TABLE objects (
    object_key TEXT PRIMARY KEY, size INTEGER NOT NULL, updated_at TEXT NOT NULL,
    content_type TEXT, encoding TEXT NOT NULL DEFAULT 'none',
    crc32 INTEGER NOT NULL DEFAULT 0, data BLOB,
    generation TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE TABLE object_chunks (
    object_key TEXT NOT NULL, seq INTEGER NOT NULL, data BLOB NOT NULL,
    PRIMARY KEY (object_key, seq)
) WITHOUT ROWID;
CREATE TABLE transfer_object_refs (
    object_key TEXT PRIMARY KEY, blob_key TEXT NOT NULL, size INTEGER NOT NULL,
    sha256 TEXT NOT NULL, backend TEXT NOT NULL DEFAULT 'd1',
    updated_at TEXT NOT NULL, blob_generation TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE TABLE transfer_verified_objects (
    blob_key TEXT PRIMARY KEY, size INTEGER NOT NULL, sha256 TEXT NOT NULL,
    generation TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE transfer_stage_ledger (
    stage_id TEXT PRIMARY KEY, record_json TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0, mutation_id TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE TABLE content_objects (
    object_key TEXT PRIMARY KEY, blob_key TEXT NOT NULL UNIQUE,
    size INTEGER NOT NULL, stored_size INTEGER NOT NULL, encoding TEXT NOT NULL,
    crc32 INTEGER NOT NULL, sha256 TEXT NOT NULL, updated_at TEXT NOT NULL,
    content_type TEXT, verified INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE content_garbage (blob_key TEXT PRIMARY KEY, not_before TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE content_deletions (object_key TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE content_migration_lock (
    id INTEGER PRIMARY KEY CHECK (id = 1), token TEXT NOT NULL, expires_at TEXT NOT NULL
) STRICT;
CREATE TABLE legacy_object_retirements (
    object_key TEXT PRIMARY KEY, legacy_key TEXT NOT NULL, pool_key TEXT NOT NULL,
    size INTEGER NOT NULL, sha256 TEXT NOT NULL, etag TEXT,
    backend TEXT NOT NULL, prefix TEXT NOT NULL, epoch INTEGER NOT NULL,
    updated_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE novel_access_gates (
    prefix TEXT PRIMARY KEY, epoch INTEGER NOT NULL DEFAULT 0,
    closed INTEGER NOT NULL DEFAULT 0, owner TEXT,
    updated_at INTEGER NOT NULL DEFAULT 0, content_revision INTEGER NOT NULL DEFAULT 0,
    origin_url_fold TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE TABLE novel_gate_bindings (novel_id INTEGER PRIMARY KEY, prefix TEXT NOT NULL);
CREATE TABLE novel_reader_leases (
    prefix TEXT NOT NULL, reader_id TEXT NOT NULL, epoch INTEGER NOT NULL,
    expires_at INTEGER NOT NULL, PRIMARY KEY (prefix, reader_id)
) WITHOUT ROWID;
CREATE TABLE novel_revisions (
    novel_id INTEGER PRIMARY KEY, record_revision INTEGER NOT NULL DEFAULT 0,
    content_revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE novel_id_reservations (
    id INTEGER PRIMARY KEY CHECK (id >= 0), generation INTEGER NOT NULL UNIQUE,
    available INTEGER NOT NULL DEFAULT 0, job_id TEXT
);
CREATE TABLE novel_id_sequence (id INTEGER PRIMARY KEY CHECK (id = 1), next_id INTEGER NOT NULL);
CREATE TABLE worker_jobs (
    job_id TEXT PRIMARY KEY, kind TEXT NOT NULL, target TEXT NOT NULL,
    status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE worker_job_counts (
    status TEXT NOT NULL, lane INTEGER NOT NULL, reason INTEGER NOT NULL,
    n INTEGER NOT NULL, PRIMARY KEY (status, lane, reason)
);
CREATE TABLE transfer_sessions (
    session_id TEXT PRIMARY KEY, owner TEXT NOT NULL
);
"#,
    )
    .unwrap();

    // Three novels with non-sequential IDs, Japanese content and one virtual novel.
    let insert_novel = "INSERT INTO novels (
        id, author, author_fold, title, title_fold, file_title, toc_url, toc_url_fold,
        sitename, sitename_fold, novel_type, \"end\", last_update, general_firstup,
        general_lastup, tags_json, tags_fold, tags_sort, ncode, ncode_fold, domain,
        domain_fold, general_all_no, length, suspend, is_narou, last_check_date,
        status_sort, convert_failure, extra_fields_json, extra_fields_yaml,
        extra_fields_bytes, requires_login, login_session, attribute_tag
    ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35)";
    let mut insert = conn.prepare(insert_novel).unwrap();
    insert
        .execute(params![
            10,
            "山田 太郎",
            "山田 太郎",
            "テスト小説",
            "テスト小説",
            "テスト小説",
            "https://example.test/novel/10/",
            "https://example.test/novel/10/",
            "Example",
            "example",
            1,
            1,
            "2026-01-05T00:00:00Z",
            "2026-01-01T00:00:00Z",
            "2026-01-05T00:00:00Z",
            "[\"end\",\"お気に入り\"]",
            "end お気に入り",
            "end お気に入り",
            "n0010aa",
            "n0010aa",
            "example.test",
            "example.test",
            2,
            1200,
            0,
            0,
            "2026-01-06T00:00:00Z",
            "完結",
            0,
            "{\"k\":\"v\"}",
            "k: v\n",
            0,
            1,
            "session-uuid-10",
            "小説"
        ])
        .unwrap();
    insert
        .execute(params![
            25,
            "作者 次郎",
            "作者 次郎",
            "凍結された作品",
            "凍結された作品",
            "凍結された作品",
            "https://example.test/novel/25/",
            "https://example.test/novel/25/",
            "Example",
            "example",
            1,
            0,
            "2026-01-04T00:00:00Z",
            "2026-01-02T00:00:00Z",
            "2026-01-04T00:00:00Z",
            "[\"中断\"]",
            "中断",
            "中断",
            "n0025bb",
            "n0025bb",
            "example.test",
            "example.test",
            5,
            3000,
            1,
            0,
            "2026-01-05T00:00:00Z",
            "中断",
            1,
            "{}",
            "{}\n",
            2,
            0,
            Option::<String>::None,
            "漫画"
        ])
        .unwrap();
    insert
        .execute(params![
            102,
            "作者 次郎",
            "作者 次郎",
            "バーチャル作品",
            "バーチャル作品",
            "バーチャル作品",
            "https://narou.rs/virtual/vs_102",
            "https://narou.rs/virtual/vs_102",
            "Example",
            "example",
            1,
            1,
            "2026-01-07T00:00:00Z",
            Option::<String>::None,
            "2026-01-07T00:00:00Z",
            "[\"vs_102\"]",
            "vs_102",
            "vs_102",
            "vs_102",
            "vs_102",
            Option::<String>::None,
            Option::<String>::None,
            2,
            4200,
            0,
            0,
            Option::<String>::None,
            "完結",
            0,
            "{}",
            "{}\n",
            2,
            0,
            Option::<String>::None,
            "小説"
        ])
        .unwrap();
    drop(insert);

    conn.execute_batch(
        r#"
INSERT INTO novel_tags (novel_id, position, tag, tag_fold) VALUES
    (10, 0, 'end', 'end'),
    (10, 1, 'お気に入り', 'お気に入り'),
    (25, 0, '中断', '中断'),
    (102, 0, 'vs_102', 'vs_102');
INSERT INTO frozen_novels (novel_id) VALUES (25);
"#,
    )
    .unwrap();

    // Content generation: sections/versions/outputs are native-only but preserved when present.
    let body = "---\nindex: '1'\nsubtitle: 第一話\n";
    let body_hash = Sha256::digest(body.as_bytes()).to_vec();
    let body_crc = narou_rs::platform::object_crc32(body.as_bytes()) as i64;
    conn.execute(
        "INSERT INTO section_bodies (body_hash, size, encoding, crc32, data) VALUES (?1, ?2, 'none', ?3, ?4)",
        params![body_hash, body.len() as i64, body_crc, body.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_sections (novel_id, idx, subtitle, body_hash) VALUES (10, '1', '第一話', ?1)",
        params![body_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_versions (id, novel_id, parent_id, origin, note, created_at) VALUES (100, 10, NULL, 'update', '初回', '2026-01-05T01:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_version_sections (version_id, idx, subtitle, body_hash) VALUES (100, '1', '第一話', ?1)",
        params![body_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_version_diffs (version_id, prev_version_id, unified_diff, encoding) VALUES (100, NULL, '--- a\n+++ b\n', 'none')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_outputs (novel_id, kind, payload, updated_at, encoding) VALUES (10, 'converted_text', ?1, '2026-01-05T02:00:00Z', 'none')",
        params![b"converted body".as_slice()],
    )
    .unwrap();

    // objects: one small inline object and one 600 KiB chunked object.
    let small_payload = b"body: small object";
    let small_crc = narou_rs::platform::object_crc32(small_payload) as i64;
    conn.execute(
        "INSERT INTO objects (object_key, size, updated_at, content_type, encoding, crc32, data, generation) VALUES (?1, ?2, '2026-01-05T00:00:00Z', 'text/yaml', 'none', ?3, ?4, 'gen-small')",
        params!["novels/Example/テスト小説/本文/1 第一話.yaml", small_payload.len() as i64, small_crc, small_payload.as_slice()],
    )
    .unwrap();
    let big_payload = vec![0x5au8; 600 * 1024];
    let big_crc = narou_rs::platform::object_crc32(&big_payload) as i64;
    conn.execute(
        "INSERT INTO objects (object_key, size, updated_at, content_type, encoding, crc32, data, generation) VALUES (?1, ?2, '2026-01-05T00:00:00Z', 'application/octet-stream', 'none', ?3, NULL, 'gen-big')",
        params!["novels/Example/テスト小説/挿絵/big.bin", big_payload.len() as i64, big_crc],
    )
    .unwrap();
    for (seq, chunk) in big_payload.chunks(300 * 1024).enumerate() {
        conn.execute(
            "INSERT INTO object_chunks (object_key, seq, data) VALUES (?1, ?2, ?3)",
            params!["novels/Example/テスト小説/挿絵/big.bin", seq as i64, chunk],
        )
        .unwrap();
    }

    let sha_content = "a".repeat(64);
    let sha_ref = "b".repeat(64);
    conn.execute(
        "INSERT INTO content_objects (object_key, blob_key, size, stored_size, encoding, crc32, sha256, updated_at, content_type, verified) VALUES (?1, 'content/0123456789abcdef.bin', 100, 84, 'brotli', 424242, ?2, '2026-01-05T03:00:00Z', 'application/octet-stream', 1)",
        params!["novels/Example/テスト小説/本文/1 第一話.yaml", sha_content],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transfer_object_refs (object_key, blob_key, size, sha256, backend, updated_at, blob_generation) VALUES (?1, 'illustrations/abcdef.png', 77, ?2, 's3', '2026-01-05T04:00:00Z', 's3-generation-1')",
        params!["novels/Example/テスト小説/挿絵/pic.png", sha_ref],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transfer_object_refs (object_key, blob_key, size, sha256, backend, updated_at, blob_generation) VALUES ('logical/small-object', ?1, ?2, ?3, 'd1', '2026-01-05T05:00:00Z', 'gen-small')",
        params!["novels/Example/テスト小説/本文/1 第一話.yaml", small_payload.len() as i64, "c".repeat(64)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transfer_verified_objects (blob_key, size, sha256, generation) VALUES (?1, ?2, ?3, 'gen-small')",
        params!["novels/Example/テスト小説/本文/1 第一話.yaml", small_payload.len() as i64, "c".repeat(64)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transfer_stage_ledger (stage_id, record_json, revision, mutation_id) VALUES ('stage-1', '{\"state\":\"ready\"}', 2, 'mut-1')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO content_garbage (blob_key, not_before) VALUES ('content/old-garbage.bin', '2026-01-06T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO content_deletions (object_key) VALUES ('deleted/logical-key')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO legacy_object_retirements (object_key, legacy_key, pool_key, size, sha256, etag, backend, prefix, epoch, updated_at) VALUES ('retired/key', 'old/raw/key', 'illustrations/retired.png', 55, ?1, 'etag-1', 's3', 'novels/Example/テスト小説', 9, '2026-01-03T00:00:00Z')",
        params!["d".repeat(64)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO novel_access_gates (prefix, epoch, closed, owner, updated_at, content_revision, origin_url_fold) VALUES ('novels/Example/テスト小説', 4, 0, NULL, 1700000000, 7, 'https://example.test/novel/10/')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO novel_gate_bindings (novel_id, prefix) VALUES (10, 'novels/Example/テスト小説')", []).unwrap();
    conn.execute(
        "INSERT INTO novel_reader_leases (prefix, reader_id, epoch, expires_at) VALUES ('novels/Example/テスト小説', 'reader-1', 4, 1999999999)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO novel_revisions (novel_id, record_revision, content_revision) VALUES (10, 5, 6)", []).unwrap();
    conn.execute("INSERT INTO novel_id_reservations (id, generation, available, job_id) VALUES (500, 3, 0, 'job-link-ignored')", []).unwrap();
    conn.execute(
        "INSERT INTO novel_id_sequence (id, next_id) VALUES (1, 770)",
        [],
    )
    .unwrap();

    // Worker-only tables that must be reported as ignored, never copied.
    conn.execute_batch(
        r#"
INSERT INTO worker_jobs (job_id, kind, target, status, attempts) VALUES
    ('job-1', 'download', '10', 'succeeded', 1),
    ('job-2', 'update', '*', 'pending', 0);
INSERT INTO worker_job_counts (status, lane, reason, n) VALUES ('pending', 0, 0, 1);
INSERT INTO transfer_sessions (session_id, owner) VALUES ('sess-1', 'worker');
"#,
    )
    .unwrap();

    // app_state: shared inventory states, Worker local/global settings and fake secrets.
    let insert_state =
        "INSERT INTO app_state (scope, key, value_json, value_yaml) VALUES (?1, ?2, ?3, ?4)";
    let mut insert_state = conn.prepare(insert_state).unwrap();
    for (scope, key, json, yaml) in [
        ("inv", "tag_colors", "{}", "1: '#ff0000'\n"),
        (
            "inv",
            "virtual_novel_members",
            "{\"102\":{\"members\":[10,25]}}",
            "102:\n  members:\n  - 10\n  - 25\n",
        ),
        ("inv", "hidden", "{}", "novels: []\n"),
        (
            "inv",
            "author",
            "{\"https://example.test/author/1\":\"Example\"}",
            "https://example.test/author/1: Example\n",
        ),
        ("inv", "favorite_tags", "[\"お気に入り\"]", "- お気に入り\n"),
        (
            "inv",
            "tag_sequence",
            "{\"end\":1,\"お気に入り\":2}",
            "end: 1\nお気に入り: 2\n",
        ),
        (
            "inv",
            "api_tokens",
            "[{\"token\":\"FAKE_API_TOKEN_VALUE\"}]",
            "{}",
        ),
        (
            "inv",
            "login_cookie",
            "{}",
            "session: FAKE_SESSION_COOKIE_VALUE\n",
        ),
        ("inv", "content_backend", "\"s3\"", "s3\n"),
        ("local", "webui.theme", "\"dark\"", "dark\n"),
        ("local", "queue.max-retries", "7", "7\n"),
        ("global", "download.interval", "5", "5\n"),
        (
            "global_replace",
            "replace.txt",
            "{}",
            "FAKE_REPLACE_VALUE\n",
        ),
    ] {
        insert_state
            .execute(params![scope, key, json, yaml])
            .unwrap();
    }
    drop(insert_state);
}

fn main_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let narou = root.join(".narou");
    std::fs::create_dir_all(&narou).unwrap();
    std::fs::write(narou.join("storage-backend"), "sqlite\n").unwrap();
    let source_path = root.join("d1-export.sqlite");
    create_full_d1_source(&source_path);
    (temp, root, source_path)
}

fn find_table<'a>(report: &'a Json, name: &str) -> &'a Json {
    report["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|table| table["table"] == name)
        .unwrap_or_else(|| panic!("table {name} missing from report"))
}

fn assert_report_has_no_fake_secrets(tag: &str, report_text: &str) {
    for secret in [
        "FAKE_API_TOKEN_VALUE",
        "FAKE_SESSION_COOKIE_VALUE",
        "FAKE_REPLACE_VALUE",
        "session-uuid-10",
        "job-link-ignored",
    ] {
        assert!(
            !report_text.contains(secret),
            "{tag}: report leaked {secret}"
        );
    }
}

#[test]
fn dry_run_does_not_modify_target_and_reports_plan() {
    let (_source_temp, root, source_path) = main_fixture();
    let db_path = seed_target_sentinel(&root);
    let before = snapshot_narou_dir(&root);
    let before_db = database_logical_snapshot(&root);
    assert!(db_path.is_file());
    assert!(before_db.iter().any(|line| line == "novels=1"));
    let report_path = root.join("dry-run-report.json");
    let stdout = run_ok(
        &root,
        &[
            "db",
            "migrate-d1",
            source_path.to_str().unwrap(),
            "--dry-run",
            "--report",
            report_path.to_str().unwrap(),
        ],
    );
    assert!(stdout.contains("dry-run"));
    let after = snapshot_narou_dir(&root);
    assert_eq!(before, after, "dry-run must not modify .narou files");
    assert_eq!(
        before_db,
        database_logical_snapshot(&root),
        "dry-run must not change target database contents"
    );
    let report_text = std::fs::read_to_string(&report_path).unwrap();
    assert_report_has_no_fake_secrets("dry-run report", &report_text);
    let report: Json = serde_json::from_str(&report_text).unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["status"], "planned");
    let novels = find_table(&report, "novels");
    assert_eq!(novels["source_rows"], 3);
    assert_eq!(novels["target_rows_before"], 1);
    assert_eq!(novels["target_rows_after"], 4);
    assert_eq!(novels["planned_inserts"], 3);
    assert_eq!(novels["planned_conflicts"], 0);
    assert_eq!(novels["inserted"], 0);
    assert_eq!(novels["updated"], 0);
    assert_eq!(novels["target_only_preserved"], 1);
    let content = find_table(&report, "content_objects");
    assert_eq!(content["planned_inserts"], 1);
    assert_eq!(content["target_rows_after"], 1);
    let refs = find_table(&report, "transfer_object_refs");
    assert_eq!(refs["source_rows"], 2);
    assert_eq!(refs["planned_inserts"], 2);
    let ignored = report["ignored_tables"].as_array().unwrap();
    let worker_jobs = ignored
        .iter()
        .find(|item| item["table"] == "worker_jobs")
        .unwrap();
    assert_eq!(worker_jobs["rows"], 2);
    assert!(
        worker_jobs["reason"]
            .as_str()
            .unwrap()
            .contains("Worker-only")
    );
    let ignored_columns = report["ignored_columns"].as_array().unwrap();
    assert!(
        ignored_columns
            .iter()
            .any(|item| item["table"] == "novel_id_reservations" && item["column"] == "job_id")
    );
    // The target file itself is byte-identical.
    let conn = Connection::open(&db_path).unwrap();
    let novel_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM novels", [], |row| row.get(0))
        .unwrap();
    assert_eq!(novel_count, 1, "only the pre-existing sentinel remains");
    assert_eq!(
        conn.query_row("SELECT id FROM novels", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        5
    );
}

#[test]
fn migrate_preserves_ids_refs_state_and_is_idempotent() {
    let (_source_temp, root, source_path) = main_fixture();
    seed_target_sentinel(&root);
    let report_path = root.join("report.json");
    let stdout = run_ok(
        &root,
        &[
            "db",
            "migrate-d1",
            source_path.to_str().unwrap(),
            "--report",
            report_path.to_str().unwrap(),
        ],
    );
    assert!(stdout.contains("移行完了"));
    let report_text = std::fs::read_to_string(&report_path).unwrap();
    assert_report_has_no_fake_secrets("real report", &report_text);
    let report: Json = serde_json::from_str(&report_text).unwrap();
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["status"], "migrated");
    assert_eq!(find_table(&report, "novels")["inserted"], 3);
    assert_eq!(find_table(&report, "novels")["target_rows_before"], 1);
    assert_eq!(find_table(&report, "novels")["target_rows_after"], 4);
    assert_eq!(find_table(&report, "novels")["target_only_preserved"], 1);
    assert_eq!(find_table(&report, "content_objects")["inserted"], 1);
    assert_eq!(find_table(&report, "transfer_object_refs")["inserted"], 2);
    assert_eq!(find_table(&report, "objects")["inserted"], 2);
    assert_eq!(find_table(&report, "object_chunks")["target_rows_after"], 2);
    assert_eq!(find_table(&report, "novel_id_sequence")["updated"], 1);
    assert_eq!(report["derived_state"]["local_setting_rows_merged"], 2);
    assert_eq!(report["derived_state"]["local_setting_synthesized"], true);
    let settings = report["semantically_different_settings"]
        .as_array()
        .unwrap();
    assert!(
        settings
            .iter()
            .any(|s| s["scope"] == "local" && s["key"] == "queue.max-retries")
    );
    assert!(
        settings
            .iter()
            .any(|s| s["scope"] == "inv" && s["key"] == "content_backend")
    );
    assert!(
        settings
            .iter()
            .any(|s| s["scope"] == "global_replace" && s["key"] == "replace.txt")
    );
    let missing = report["missing_tables"].as_array().unwrap();
    assert!(
        missing
            .iter()
            .any(|name| name.as_str() == Some("native_gate_handoffs"))
    );
    assert!(!missing.iter().any(|name| name.as_str() == Some("novels")));

    let target_path = root.join(".narou").join("db.sqlite");
    let conn = Connection::open(&target_path).unwrap();
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM novels ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(ids, vec![5, 10, 25, 102]);
    let virtual_ncode: String = conn
        .query_row("SELECT ncode FROM novels WHERE id = 102", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(virtual_ncode, "vs_102");
    let (attr, requires_login, login_session, status_sort, extra_yaml, extra_json): (
        String, i64, String, String, String, String,
    ) = conn
        .query_row(
            "SELECT attribute_tag, requires_login, login_session, status_sort, extra_fields_yaml, extra_fields_json FROM novels WHERE id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap();
    assert_eq!(attr, "小説");
    assert_eq!(requires_login, 1);
    assert_eq!(login_session, "session-uuid-10");
    assert_eq!(status_sort, "完結");
    assert_eq!(extra_yaml, "k: v\n");
    assert_eq!(extra_json, "{\"k\":\"v\"}");
    let frozen: Vec<i64> = conn
        .prepare("SELECT novel_id FROM frozen_novels ORDER BY novel_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(frozen, vec![25]);
    let tags: Vec<(i64, i64, String)> = conn
        .prepare("SELECT novel_id, position, tag FROM novel_tags ORDER BY novel_id, position")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(tags.contains(&(10, 1, "お気に入り".to_string())));
    assert!(tags.contains(&(102, 0, "vs_102".to_string())));

    // app_state: raw Worker rows preserved plus merged native local_setting.
    let state_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM app_state", [], |row| row.get(0))
        .unwrap();
    assert_eq!(state_count, 13 + 1);
    let virtual_members: String = conn
        .query_row("SELECT value_yaml FROM app_state WHERE scope = 'inv' AND key = 'virtual_novel_members'", [], |row| row.get(0))
        .unwrap();
    assert!(virtual_members.contains("members:"));
    let api_tokens: (String, String) = conn
        .query_row("SELECT value_json, value_yaml FROM app_state WHERE scope = 'inv' AND key = 'api_tokens'", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    assert_eq!(api_tokens.0, "[{\"token\":\"FAKE_API_TOKEN_VALUE\"}]");
    assert_eq!(
        api_tokens.1, api_tokens.0,
        "value_yaml falls back to value_json when value_yaml is placeholder"
    );
    let login_yaml: String = conn
        .query_row(
            "SELECT value_yaml FROM app_state WHERE scope = 'inv' AND key = 'login_cookie'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(login_yaml.contains("FAKE_SESSION_COOKIE_VALUE"));
    let local_setting: String = conn
        .query_row(
            "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='local_setting'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let parsed_local: serde_yaml::Value = serde_yaml::from_str(&local_setting).unwrap();
    assert_eq!(parsed_local["webui.theme"].as_str(), Some("dark"));
    assert_eq!(parsed_local["queue.max-retries"].as_i64(), Some(7));
    let local_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM app_state WHERE scope='local'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        local_rows, 2,
        "original Worker local rows are preserved too"
    );
    let replacement: String = conn
        .query_row(
            "SELECT value_yaml FROM app_state WHERE scope='global_replace'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(replacement.contains("FAKE_REPLACE_VALUE"));

    // content_objects + S3 transfer refs preserved verbatim.
    let content: (String, String, i64, i64, String, i64, String, i64) = conn
        .query_row(
            "SELECT blob_key, encoding, size, stored_size, sha256, crc32, updated_at, verified FROM content_objects WHERE object_key = ?1",
            ["novels/Example/テスト小説/本文/1 第一話.yaml"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        )
        .unwrap();
    assert_eq!(content.0, "content/0123456789abcdef.bin");
    assert_eq!(content.1, "brotli");
    assert_eq!(content.2, 100);
    assert_eq!(content.3, 84);
    assert_eq!(content.4, "a".repeat(64));
    assert_eq!(content.5, 424242);
    assert_eq!(content.6, "2026-01-05T03:00:00Z");
    assert_eq!(content.7, 1);
    let s3_ref: (String, i64, String, String, String) = conn
        .query_row(
            "SELECT blob_key, size, sha256, backend, blob_generation FROM transfer_object_refs WHERE object_key = ?1",
            ["novels/Example/テスト小説/挿絵/pic.png"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        s3_ref,
        (
            "illustrations/abcdef.png".to_string(),
            77,
            "b".repeat(64),
            "s3".to_string(),
            "s3-generation-1".to_string()
        )
    );
    let d1_ref: (String, String) = conn
        .query_row(
            "SELECT blob_key, blob_generation FROM transfer_object_refs WHERE object_key='logical/small-object'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(d1_ref.0, "novels/Example/テスト小説/本文/1 第一話.yaml");
    assert_eq!(d1_ref.1, "gen-small");
    let garbage: String = conn
        .query_row("SELECT blob_key FROM content_garbage", [], |row| row.get(0))
        .unwrap();
    assert_eq!(garbage, "content/old-garbage.bin");
    let deleted: String = conn
        .query_row("SELECT object_key FROM content_deletions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(deleted, "deleted/logical-key");

    // objects generation/crc/encoding and chunks normalized to 512 KiB boundaries.
    let (generation, crc, data): (String, i64, Option<Vec<u8>>) = conn
        .query_row(
            "SELECT generation, crc32, data FROM objects WHERE object_key = ?1",
            ["novels/Example/テスト小説/本文/1 第一話.yaml"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(generation, "gen-small");
    assert_eq!(
        crc,
        narou_rs::platform::object_crc32(b"body: small object") as i64
    );
    assert_eq!(data.unwrap(), b"body: small object");
    let (big_gen, big_data): (String, Option<Vec<u8>>) = conn
        .query_row(
            "SELECT generation, data FROM objects WHERE object_key = ?1",
            ["novels/Example/テスト小説/挿絵/big.bin"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(big_gen, "gen-big");
    assert!(big_data.is_none());
    let chunk_rows: Vec<(i64, Vec<u8>)> = conn
        .prepare("SELECT seq, data FROM object_chunks WHERE object_key = ?1 ORDER BY seq")
        .unwrap()
        .query_map(["novels/Example/テスト小説/挿絵/big.bin"], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(chunk_rows.len(), 2);
    assert_eq!(chunk_rows[0].0, 0);
    assert_eq!(chunk_rows[0].1.len(), 512 * 1024);
    assert_eq!(chunk_rows[1].1.len(), 600 * 1024 - 512 * 1024);
    assert!(
        chunk_rows
            .iter()
            .all(|(_, chunk)| chunk.iter().all(|byte| *byte == 0x5a))
    );

    // gates / bindings / leases / revisions / reservations / sequence.
    let gate: (i64, i64, Option<String>, i64, i64, String) = conn
        .query_row(
            "SELECT epoch, closed, owner, updated_at, content_revision, origin_url_fold FROM novel_access_gates WHERE prefix = ?1",
            ["novels/Example/テスト小説"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        gate,
        (
            4,
            0,
            None,
            1700000000,
            7,
            "https://example.test/novel/10/".to_string()
        )
    );
    let revisions: (i64, i64) = conn
        .query_row(
            "SELECT record_revision, content_revision FROM novel_revisions WHERE novel_id=10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(revisions, (5, 6));
    let next_id: i64 = conn
        .query_row(
            "SELECT next_id FROM novel_id_sequence WHERE id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(next_id, 770);
    let reservation: (i64, i64) = conn
        .query_row(
            "SELECT generation, available FROM novel_id_reservations WHERE id=500",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(reservation, (3, 0));
    // Native-only content tables present in the source were preserved.
    let output: Vec<u8> = conn
        .query_row(
            "SELECT payload FROM novel_outputs WHERE novel_id=10 AND kind='converted_text'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(output, b"converted body");
    let version_origin: String = conn
        .query_row(
            "SELECT origin FROM novel_versions WHERE id=100",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version_origin, "update");

    // Idempotent rerun: no inserts, updates or conflicts; content unchanged.
    let before_rerun = snapshot_narou_dir(&root);
    let before_rerun_db = database_logical_snapshot(&root);
    let rerun_report_path = root.join("rerun-report.json");
    run_ok(
        &root,
        &[
            "db",
            "migrate-d1",
            source_path.to_str().unwrap(),
            "--report",
            rerun_report_path.to_str().unwrap(),
        ],
    );
    let rerun: Json =
        serde_json::from_str(&std::fs::read_to_string(&rerun_report_path).unwrap()).unwrap();
    for table in rerun["tables"].as_array().unwrap() {
        assert_eq!(
            table["inserted"], 0,
            "rerun inserted rows in {}",
            table["table"]
        );
        assert_eq!(
            table["updated"], 0,
            "rerun updated rows in {}",
            table["table"]
        );
        assert_eq!(
            table["conflicts"], 0,
            "rerun reported conflicts in {}",
            table["table"]
        );
    }
    let after_rerun = snapshot_narou_dir(&root);
    assert_eq!(before_rerun, after_rerun);
    assert_eq!(
        before_rerun_db,
        database_logical_snapshot(&root),
        "idempotent rerun must not change target DB contents"
    );
}

#[test]
fn sql_dump_input_with_trigger_and_semicolon_literals_is_loaded() {
    let (_lib_temp, root) = prepare_library_root();
    let dump_path = root.join("d1-export.sql");
    let dump = concat!(
        "-- wrangler d1 export style dump\n",
        "PRAGMA defer_foreign_keys=TRUE;\n",
        "BEGIN TRANSACTION;\n",
        "CREATE TABLE novels (\n",
        "  id INTEGER PRIMARY KEY,\n",
        "  author TEXT NOT NULL, title TEXT NOT NULL, file_title TEXT NOT NULL,\n",
        "  toc_url TEXT NOT NULL, sitename TEXT NOT NULL, last_update TEXT NOT NULL,\n",
        "  extra_fields_json TEXT NOT NULL DEFAULT '{}'\n",
        ");\n",
        "CREATE TABLE app_state (\n",
        "  scope TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL,\n",
        "  value_yaml TEXT NOT NULL DEFAULT '{}', PRIMARY KEY (scope, key)\n",
        ");\n",
        "CREATE TABLE worker_jobs (job_id TEXT PRIMARY KEY, kind TEXT NOT NULL);\n",
        "CREATE TRIGGER novels_after_insert AFTER INSERT ON novels BEGIN\n",
        "  UPDATE novels SET extra_fields_json = CASE WHEN NEW.extra_fields_json = '' THEN '{}' ELSE NEW.extra_fields_json END WHERE id = NEW.id;\n",
        "END;\n",
        "INSERT INTO novels (id, author, title, file_title, toc_url, sitename, last_update, extra_fields_json)\n",
        "VALUES (7, '作者; テスト', 'セミコロン ; 小説', 'semidump', 'https://dump.example/7/', 'DumpSite', '2026-02-01T00:00:00Z', '{\"note\":\"a;b -- x\"}');\n",
        "INSERT INTO novels (id, author, title, file_title, toc_url, sitename, last_update)\n",
        "VALUES (8, '著者', '二作目', 'second', 'https://dump.example/8/', 'DumpSite', '2026-02-02T00:00:00Z');\n",
        "INSERT INTO app_state (scope, key, value_json, value_yaml) VALUES ('inv', 'notepad', '{}', 'memo: \"semi;colon\"\n');\n",
        "INSERT INTO worker_jobs (job_id, kind) VALUES ('dump-job-1', 'convert');\n",
        "COMMIT;\n",
    );
    std::fs::write(&dump_path, dump).unwrap();
    let report_path = root.join("dump-report.json");
    run_ok(
        &root,
        &[
            "db",
            "migrate-d1",
            dump_path.to_str().unwrap(),
            "--report",
            report_path.to_str().unwrap(),
        ],
    );
    let report: Json =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["input"]["kind"], "sql_dump");
    assert_eq!(find_table(&report, "novels")["inserted"], 2);
    let ignored = report["ignored_tables"].as_array().unwrap();
    let jobs = ignored
        .iter()
        .find(|item| item["table"] == "worker_jobs")
        .unwrap();
    assert_eq!(jobs["rows"], 1);
    let target = Connection::open(root.join(".narou").join("db.sqlite")).unwrap();
    let title: String = target
        .query_row("SELECT title FROM novels WHERE id = 7", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(title, "セミコロン ; 小説");
    let note: String = target
        .query_row(
            "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='notepad'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(note, "memo: \"semi;colon\"\n");
}

#[test]
fn malformed_sql_dump_reports_line_and_rolls_back_sqlite_migration() {
    let (_lib_temp, root) = prepare_library_root();
    let db_path = seed_target_sentinel(&root);
    let before = snapshot_narou_dir(&root);
    let before_db = database_logical_snapshot(&root);

    // SQL dump syntax error: line number must be reported and target untouched.
    let bad_dump = root.join("bad.sql");
    std::fs::write(
        &bad_dump,
        "-- header comment\nPRAGMA defer_foreign_keys=TRUE;\nCREATE TABLE novels (id INTEGER PRIMARY KEY, author TEXT, title TEXT, file_title TEXT, toc_url TEXT, sitename TEXT, last_update TEXT);\nINSERT INTO novels (id) VALUES (1,);\n",
    )
    .unwrap();
    let output = run_cli(&root, &["db", "migrate-d1", bad_dump.to_str().unwrap()]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("line 4"),
        "expected SQL dump line 4 in error: {stderr}"
    );
    assert_eq!(
        before,
        snapshot_narou_dir(&root),
        "bad SQL dump must not touch target"
    );
    assert_eq!(before_db, database_logical_snapshot(&root));

    // Semantic failure during write (dangling FK) rolls back already-copied rows and triggers.
    let source_path = root.join("broken-d1.sqlite");
    {
        let conn = Connection::open(&source_path).unwrap();
        conn.execute_batch(common_d1_schema()).unwrap();
        conn.execute_batch(
            "INSERT INTO novels (id, author, author_fold, title, title_fold, file_title, toc_url, toc_url_fold, sitename, sitename_fold, last_update) VALUES (50, 'a', 'a', 'broken', 'broken', 'broken', 'https://broken.example/50/', 'https://broken.example/50/', 's', 's', '2026-01-01T00:00:00Z');
             INSERT INTO novel_tags (novel_id, position, tag, tag_fold) VALUES (50, 0, 'ok', 'ok');
             INSERT INTO novel_tags (novel_id, position, tag, tag_fold) VALUES (777, 0, 'orphan', 'orphan');",
        )
        .unwrap();
    }
    let before = snapshot_narou_dir(&root);
    let before_db = database_logical_snapshot(&root);
    let output = run_cli(&root, &["db", "migrate-d1", source_path.to_str().unwrap()]);
    assert!(!output.status.success(), "dangling FK source must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("foreign key") || stderr.contains("FOREIGN KEY"),
        "unexpected error: {stderr}"
    );
    assert_eq!(
        before,
        snapshot_narou_dir(&root),
        "failed migration must roll back all target changes"
    );
    assert_eq!(before_db, database_logical_snapshot(&root));
    let conn = Connection::open(&db_path).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM novels", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    let sentinel_id: i64 = conn
        .query_row("SELECT id FROM novels", [], |row| row.get(0))
        .unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(sentinel_id, 5);
    assert!(
        version >= 18,
        "target schema version should be preserved after rollback, got {version}"
    );
    let trigger_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        trigger_count > 10,
        "target triggers must be restored after rollback (count={trigger_count})"
    );
}

#[test]
fn legacy_text_objects_are_converted_with_crc_encoding_and_generation() {
    let (_lib_temp, root) = prepare_library_root();
    let source_path = root.join("legacy-objects.sqlite");
    let payload_inline: Vec<u8> = (0..4096u32).map(|n| (n % 251) as u8).collect();
    let (stored_inline, encoding_inline) =
        narou_rs::platform::compress_object_payload(&payload_inline);
    let inline_b64 = base64::engine::general_purpose::STANDARD.encode(&stored_inline);

    let payload_raw = vec![0x33u8; 700 * 1024];
    let raw_b64 = base64::engine::general_purpose::STANDARD.encode(&payload_raw);
    {
        let conn = Connection::open(&source_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE novels (id INTEGER PRIMARY KEY, author TEXT NOT NULL, title TEXT NOT NULL, file_title TEXT NOT NULL, toc_url TEXT NOT NULL, sitename TEXT NOT NULL, last_update TEXT NOT NULL);
             CREATE TABLE objects (
                 object_key TEXT PRIMARY KEY, size INTEGER NOT NULL, updated_at TEXT NOT NULL,
                 content_type TEXT, data TEXT, encoding TEXT
             ) WITHOUT ROWID;
             CREATE TABLE object_chunks (
                 object_key TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL,
                 PRIMARY KEY (object_key, seq)
             ) WITHOUT ROWID;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO objects (object_key, size, updated_at, content_type, data, encoding) VALUES ('legacy/inline.bin', ?, '2026-01-01T00:00:00Z', 'application/octet-stream', ?, ?)",
            params![payload_inline.len() as i64, inline_b64, encoding_inline.as_str()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO objects (object_key, size, updated_at, content_type, data, encoding) VALUES ('legacy/chunked.bin', ?, '2026-01-01T00:00:00Z', 'application/octet-stream', NULL, 'none')",
            params![payload_raw.len() as i64],
        )
        .unwrap();
        for (seq, chunk) in raw_b64.as_bytes().chunks(100_000).enumerate() {
            conn.execute(
                "INSERT INTO object_chunks (object_key, seq, data) VALUES ('legacy/chunked.bin', ?, ?)",
                params![seq as i64, std::str::from_utf8(chunk).unwrap()],
            )
            .unwrap();
        }
    }
    let report_path = root.join("legacy-report.json");
    run_ok(
        &root,
        &[
            "db",
            "migrate-d1",
            source_path.to_str().unwrap(),
            "--report",
            report_path.to_str().unwrap(),
        ],
    );
    let report: Json =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(
        report["derived_state"]["objects_converted_from_legacy_text"],
        2
    );
    assert_eq!(report["derived_state"]["objects_generation_derived"], 2);
    let conn = Connection::open(root.join(".narou").join("db.sqlite")).unwrap();
    let (encoding, crc, data, generation): (String, i64, Vec<u8>, String) = conn
        .query_row(
            "SELECT encoding, crc32, data, generation FROM objects WHERE object_key='legacy/inline.bin'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(encoding, encoding_inline.as_str());
    assert_eq!(
        crc,
        narou_rs::platform::object_crc32(&payload_inline) as i64
    );
    assert_eq!(
        data, stored_inline,
        "stored compressed bytes must be kept, only base64 decoding/normalization applied"
    );
    assert_eq!(
        generation.len(),
        32,
        "derived generation should be 32 hex chars"
    );
    let decoded = narou_rs::platform::decompress_object_payload(
        &data,
        narou_rs::platform::ObjectEncoding::parse(&encoding).unwrap(),
    )
    .unwrap();
    assert_eq!(decoded, payload_inline);

    let (data_null, chunk_count, total_chunk_bytes): (Option<Vec<u8>>, i64, i64) = conn
        .query_row(
            "SELECT data, (SELECT COUNT(*) FROM object_chunks c WHERE c.object_key='legacy/chunked.bin'), (SELECT COALESCE(SUM(length(data)),0) FROM object_chunks c WHERE c.object_key='legacy/chunked.bin') FROM objects WHERE object_key='legacy/chunked.bin'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(data_null.is_none());
    assert_eq!(chunk_count, 2);
    assert_eq!(total_chunk_bytes as usize, payload_raw.len());
    let chunk0: Vec<u8> = conn
        .query_row(
            "SELECT data FROM object_chunks WHERE object_key='legacy/chunked.bin' AND seq=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(chunk0.len(), 512 * 1024);
    assert!(chunk0.iter().all(|byte| *byte == 0x33));
}
