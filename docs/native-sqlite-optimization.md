# Native SQLite optimization notes

Date: 2026-12-21

This document describes the native-only SQLite fast paths added on top of the
issue #74 stability fixes. Worker D1 code, D1 migrations and Worker runtime
behaviour are unchanged; the shared `db::novel_query` semantics builder and
schema contracts remain the compatibility boundary.

## Connection profiles (`native/sqlite/config.rs`)

| Role | Configuration |
|------|---------------|
| Writer | WAL, `synchronous=NORMAL`, `busy_timeout=30s`, `journal_size_limit=64MiB`, `cache_size=-32768` (32MiB), `temp_store=MEMORY`, `foreign_keys=ON`, best-effort `mmap_size=256MiB`, prepared-statement cache 128 |
| Pool reader | `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `query_only=ON`, `busy_timeout=30s`, `cache_size=-16384` (16MiB), `temp_store=MEMORY`, `foreign_keys=ON`, best-effort `mmap_size=256MiB`, prepared-statement cache 128 |
| Auxiliary connections | Cache/temp-store/wait policy without `query_only`, used by cutover reconciliation and gate-authority consults |
| In-memory tests | Statement cache 128, `temp_store=MEMORY`, 16MiB cache, foreign keys on |

`mmap_size` is best effort: filesystems that reject memory mapping keep the
SQLite default and never fail the connection.

## Native WAL read pool (`native/sqlite/read_pool.rs`)

`StateDb` keeps the single writer connection and owns up to four lazy
read-only WAL connections. Readers borrow a pooled connection; reads see a
committed WAL snapshot and never wait on the writer mutex. Saturation waits at
most two seconds, and a failed open/checkout falls back to the writer, so the
pool cannot break a read path.

Used by:

- `NativeNovelRepository` point/many/query/find/scan/count reads and
  `metadata_page_snapshot_sync` (fast path only when the native SQLite
  non-compat authority is confirmed and no transfer metadata is pending;
  compatibility mode and YAML mode keep the existing locked path).
- `Database::refresh` full-record reloads.
- `SqliteObjectStore` metadata, payload, listing, asset header/chunk reads and
  `NativeStore::for_narou_root` stores. Leases and all mutations still pass
  through the writer and the existing access fences.

Writes remain single-writer and use `BEGIN IMMEDIATE`. Pool readers are
opened after migrations/configure complete; a schema transition is handled by
the existing cutover path. File-system mirrors keep their previous fallback
semantics.

## Native codec and statement reuse

- `record_map.rs` decodes the fixed `NOVEL_SELECT_SQL` row positions directly
  into `NovelRecord` (skipping the unused `author_fold` column) and binds
  UPSERT fields by reference with pre-folded tag values; no intermediate
  `NovelBind` vectors, `BTreeMap` column maps, whole-record clone, or
  per-upsert SQL column parsing.
- Point lookups and the full-record SELECT use `LazyLock` SQL constants plus
  `prepare_cached`; dynamic filter SQL also shares the 128-entry statement
  cache. Object-store payload resolution/list/chunk/header queries and StateDb
  reads use `prepare_cached` as well.
- `bulk::apply_record_diff_conn` upserts only records that differ from the
  acknowledged snapshot and deletes only vanished ids. Tag/freeze/batch edits
  no longer re-bind and re-execute every unchanged row.
- `init_database()` is idempotent for the same library root, avoiding the
  second full database build that CLI entry points and Web job children used
  to perform.

## Local measurement

Debug-build microbenchmark with 1,000 generated records (5 tags, 2 extra YAML
fields each), 30 iterations, repository scratch temp:

| Operation | Time per 1,000 records |
|-----------|------------------------:|
| Old shared-codec decode loop (SQL + old codec only) | 145.6 ms |
| New `NativeNovelRepository::query_current_sync` (WAL pool + direct decode + SQL sort) | 90.8 ms |
| New `metadata_page_snapshot_sync` (records + counts + gates) | 108.6 ms |
| New `Database::refresh` | 120.5 ms |

The benchmark is a local debug-build comparison, not a release throughput
claim; absolute numbers depend on hardware and library contents.

## Verification

- New tests: native decoder parity/roundtrip, borrowed encoder column parity
  (all `SELECT *` columns), oversized extra-field rejection, out-of-range
  `novel_type` parity, WAL reader-pool snapshot/fallback/read-only checks,
  writer/reader PRAGMA profiles, native read while writer holds an uncommitted
  `BEGIN IMMEDIATE` transaction, and diff persistence insert/update/tag/delete
  cascades.
- `cargo test --lib` (1838 passed / 2 ignored), `cargo test --bin narou_rs`
  (144 passed), `sqlite_record_consistency` (16 passed / 1 ignored), and the
  broken-SQLite Web server regression passed on this branch.
- `cargo check` and `cargo clippy --workspace --all-targets --all-features --
  -D warnings` passed.
