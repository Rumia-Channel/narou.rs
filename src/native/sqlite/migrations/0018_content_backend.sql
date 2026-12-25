-- Worker-compatible S3 content backend schema (Native migration 18).
-- The definitions mirror worker_entry/migrations/0011_content_objects.sql,
-- 0012_content_metadata_boundary.sql and the content tables/triggers of
-- 0020_transfer_v2.sql so a library migrated from D1 keeps the same rows,
-- guards and reference semantics. Native-only additions are limited to the
-- novel_access_gates content revision bump on content_objects changes.

-- Episode bodies/history move independently of illustration storage. S3 bytes
-- are immutable; publishing or deleting the canonical reference is a DB commit.
CREATE TABLE content_objects (
    object_key TEXT PRIMARY KEY,
    blob_key TEXT NOT NULL UNIQUE,
    size INTEGER NOT NULL CHECK (size >= 0 AND size <= 16777216),
    stored_size INTEGER NOT NULL CHECK (stored_size >= 0 AND stored_size <= 16777216),
    encoding TEXT NOT NULL CHECK (encoding IN ('none', 'brotli')),
    crc32 INTEGER NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    updated_at TEXT NOT NULL,
    content_type TEXT,
    verified INTEGER NOT NULL DEFAULT 0 CHECK (verified IN (0, 1))
) WITHOUT ROWID;

-- An upload is reserved here before PUT. Publication removes the reservation
-- in the same transaction that queues the superseded revision. Crashes cannot
-- lose required cleanup; the delay protects an upload still in progress.
CREATE TABLE content_garbage (
    blob_key TEXT PRIMARY KEY,
    not_before TEXT NOT NULL
) WITHOUT ROWID;

-- Transaction-local authorizations: inserted/deleted within one commit.
-- Old local writers cannot delete migrated content through the legacy tables.
CREATE TABLE content_deletions (object_key TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE content_migration_lock (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    token TEXT NOT NULL,
    expires_at TEXT NOT NULL
) STRICT;

-- Worker 0020: explicit retirements of legacy physical objects that were
-- replaced by a content-addressed pool object.
CREATE TABLE IF NOT EXISTS legacy_object_retirements (
    object_key TEXT PRIMARY KEY,
    legacy_key TEXT NOT NULL,
    pool_key TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    etag TEXT,
    backend TEXT NOT NULL,
    prefix TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    updated_at TEXT NOT NULL
) WITHOUT ROWID;

-- Worker 0012: match the episode suffix, not an arbitrary occurrence of 本文
-- in a novel title. Root YAML metadata names are never episode bodies.
CREATE VIEW legacy_content_objects AS
SELECT * FROM objects WHERE substr(object_key, 1, 7) = 'novels/'
AND substr(object_key, -5) = '.yaml'
AND (SELECT json_extract(p, '$[#-1]') NOT IN ('toc.yaml', 'converter.yaml', '.illustration_cache.yaml')
     AND ((json_array_length(p) >= 5 AND json_extract(p, '$[#-2]') = '本文')
          OR (json_array_length(p) >= 7 AND json_extract(p, '$[#-4]') = '本文' AND json_extract(p, '$[#-3]') IN ('cache', '.cache')))
     FROM (SELECT '[' || replace(json_quote(object_key), '/', '","') || ']' AS p));

CREATE TRIGGER content_legacy_insert_guard BEFORE INSERT ON objects
WHEN COALESCE((SELECT value_json FROM app_state WHERE scope = 'inv' AND key = 'content_backend'), '"d1"') NOT IN ('"d1"', 'd1')
AND substr(NEW.object_key, 1, 7) = 'novels/' AND substr(NEW.object_key, -5) = '.yaml'
AND (SELECT json_extract(p, '$[#-1]') NOT IN ('toc.yaml', 'converter.yaml', '.illustration_cache.yaml')
     AND ((json_array_length(p) >= 5 AND json_extract(p, '$[#-2]') = '本文')
          OR (json_array_length(p) >= 7 AND json_extract(p, '$[#-4]') = '本文' AND json_extract(p, '$[#-3]') IN ('cache', '.cache')))
     FROM (SELECT '[' || replace(json_quote(NEW.object_key), '/', '","') || ']' AS p))
BEGIN SELECT RAISE(ABORT, 'legacy body write rejected after content migration started'); END;

CREATE TRIGGER content_legacy_update_guard BEFORE UPDATE ON objects
WHEN COALESCE((SELECT value_json FROM app_state WHERE scope = 'inv' AND key = 'content_backend'), '"d1"') NOT IN ('"d1"', 'd1')
AND substr(NEW.object_key, 1, 7) = 'novels/' AND substr(NEW.object_key, -5) = '.yaml'
AND (SELECT json_extract(p, '$[#-1]') NOT IN ('toc.yaml', 'converter.yaml', '.illustration_cache.yaml')
     AND ((json_array_length(p) >= 5 AND json_extract(p, '$[#-2]') = '本文')
          OR (json_array_length(p) >= 7 AND json_extract(p, '$[#-4]') = '本文' AND json_extract(p, '$[#-3]') IN ('cache', '.cache')))
     FROM (SELECT '[' || replace(json_quote(NEW.object_key), '/', '","') || ']' AS p))
BEGIN SELECT RAISE(ABORT, 'legacy body write rejected after content migration started'); END;

CREATE TRIGGER content_legacy_delete_guard BEFORE DELETE ON objects
WHEN COALESCE((SELECT value_json FROM app_state WHERE scope = 'inv' AND key = 'content_backend'), '"d1"') NOT IN ('"d1"', 'd1')
AND EXISTS (SELECT 1 FROM legacy_content_objects WHERE object_key = OLD.object_key)
AND NOT EXISTS (SELECT 1 FROM content_deletions WHERE object_key = OLD.object_key)
BEGIN SELECT RAISE(ABORT, 'legacy body deletion requires content store transaction'); END;

-- Worker 0020: superseded S3 transfer blobs are queued for a delayed explicit
-- GC instead of being unlinked at replacement time. Illustration pool keys are
-- content-addressed and shared, so they are never queued here.
CREATE TRIGGER transfer_ref_delete_garbage AFTER DELETE ON transfer_object_refs
WHEN OLD.backend='s3' AND OLD.blob_key<>'' AND OLD.blob_key NOT GLOB 'illustrations/*'
BEGIN
    INSERT INTO content_garbage(blob_key,not_before)
    VALUES(OLD.blob_key,strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours'))
    ON CONFLICT(blob_key) DO UPDATE SET not_before=MAX(not_before,excluded.not_before);
END;

CREATE TRIGGER transfer_ref_replace_garbage AFTER UPDATE OF blob_key,backend ON transfer_object_refs
WHEN OLD.backend='s3' AND OLD.blob_key<>'' AND OLD.blob_key NOT GLOB 'illustrations/*' AND (OLD.blob_key<>NEW.blob_key OR OLD.backend<>NEW.backend)
BEGIN
    INSERT INTO content_garbage(blob_key,not_before)
    VALUES(OLD.blob_key,strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours'))
    ON CONFLICT(blob_key) DO UPDATE SET not_before=MAX(not_before,excluded.not_before);
END;

-- Content generations exist independently of whether a gate has ever closed.
-- Native bumps the open gate's content revision as well so admitted readers
-- observe the same snapshot boundary as for local objects.
CREATE TRIGGER transfer_content_insert_revision AFTER INSERT ON content_objects BEGIN
    UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE NEW.object_key=prefix OR substr(NEW.object_key,1,length(prefix)+1)=prefix||'/';
    INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE NEW.object_key=prefix OR substr(NEW.object_key,1,length(prefix)+1)=prefix||'/' ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1;
END;
CREATE TRIGGER transfer_content_update_revision AFTER UPDATE ON content_objects BEGIN
    UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE NEW.object_key=prefix OR substr(NEW.object_key,1,length(prefix)+1)=prefix||'/';
    INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE NEW.object_key=prefix OR substr(NEW.object_key,1,length(prefix)+1)=prefix||'/' ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1;
END;
CREATE TRIGGER transfer_content_delete_revision AFTER DELETE ON content_objects BEGIN
    UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE OLD.object_key=prefix OR substr(OLD.object_key,1,length(prefix)+1)=prefix||'/';
    INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE OLD.object_key=prefix OR substr(OLD.object_key,1,length(prefix)+1)=prefix||'/' ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1;
END;
