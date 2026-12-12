-- The descendant match `substr(key,1,length(prefix)+1)=prefix||'/'` cannot use
-- the prefix key: every object/reference/content write scanned all gates and
-- all gate bindings per row (tens of thousands of reads per D1 statement).
-- Replace it with an indexed IN-lookup over the key's own path ancestors,
-- enumerated by a tiny recursive CTE over '/' positions. Trigger behavior is
-- unchanged: the fence set is exactly `key = prefix` plus every proper '/'
-- ancestor prefix of the key.


-- Object and canonical-reference fences.

DROP TRIGGER transfer_object_insert_fence;
CREATE TRIGGER transfer_object_insert_fence BEFORE INSERT ON objects WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

DROP TRIGGER transfer_object_update_fence;
CREATE TRIGGER transfer_object_update_fence BEFORE UPDATE OF size,encoding,crc32,data ON objects WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

DROP TRIGGER transfer_object_delete_fence;
CREATE TRIGGER transfer_object_delete_fence BEFORE DELETE ON objects WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(OLD.object_key,'/') UNION ALL SELECT n+instr(substr(OLD.object_key,n+1),'/') FROM pos WHERE instr(substr(OLD.object_key,n+1),'/')>0) SELECT substr(OLD.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT OLD.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

DROP TRIGGER transfer_ref_insert_fence;
CREATE TRIGGER transfer_ref_insert_fence BEFORE INSERT ON transfer_object_refs WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

DROP TRIGGER transfer_ref_update_fence;
CREATE TRIGGER transfer_ref_update_fence BEFORE UPDATE ON transfer_object_refs WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

DROP TRIGGER transfer_ref_delete_fence;
CREATE TRIGGER transfer_ref_delete_fence BEFORE DELETE ON transfer_object_refs WHEN EXISTS(SELECT 1 FROM novel_access_gates g WHERE g.closed=1 AND g.prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(OLD.object_key,'/') UNION ALL SELECT n+instr(substr(OLD.object_key,n+1),'/') FROM pos WHERE instr(substr(OLD.object_key,n+1),'/')>0) SELECT substr(OLD.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT OLD.object_key) AND NOT EXISTS(SELECT 1 FROM transfer_storage_guards s WHERE s.prefix=g.prefix AND s.epoch=g.epoch AND s.owner=g.owner)) BEGIN SELECT RAISE(ABORT,'novel_recovering'); END;

-- Gate content-revision propagation on the same ancestor set.

DROP TRIGGER transfer_object_clear_ref;
CREATE TRIGGER transfer_object_clear_ref AFTER UPDATE OF size,encoding,crc32,data ON objects BEGIN DELETE FROM transfer_object_refs WHERE object_key=NEW.object_key; UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key); END;

DROP TRIGGER transfer_ref_revision;
CREATE TRIGGER transfer_ref_revision AFTER INSERT ON transfer_object_refs BEGIN UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key); END;

DROP TRIGGER transfer_ref_update_revision;
CREATE TRIGGER transfer_ref_update_revision AFTER UPDATE ON transfer_object_refs BEGIN UPDATE novel_access_gates SET content_revision=content_revision+1 WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key); END;

-- Per-novel content revisions resolve through the same ancestors via the binding prefix index.

DROP TRIGGER transfer_object_insert_content_revision;
CREATE TRIGGER transfer_object_insert_content_revision AFTER INSERT ON objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_object_update_content_revision;
CREATE TRIGGER transfer_object_update_content_revision AFTER UPDATE OF size,encoding,crc32,data ON objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_object_delete_content_revision;
CREATE TRIGGER transfer_object_delete_content_revision AFTER DELETE ON objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(OLD.object_key,'/') UNION ALL SELECT n+instr(substr(OLD.object_key,n+1),'/') FROM pos WHERE instr(substr(OLD.object_key,n+1),'/')>0) SELECT substr(OLD.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT OLD.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_reference_insert_content_revision;
CREATE TRIGGER transfer_reference_insert_content_revision AFTER INSERT ON transfer_object_refs BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_reference_update_content_revision;
CREATE TRIGGER transfer_reference_update_content_revision AFTER UPDATE ON transfer_object_refs BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_reference_delete_content_revision;
CREATE TRIGGER transfer_reference_delete_content_revision AFTER DELETE ON transfer_object_refs BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(OLD.object_key,'/') UNION ALL SELECT n+instr(substr(OLD.object_key,n+1),'/') FROM pos WHERE instr(substr(OLD.object_key,n+1),'/')>0) SELECT substr(OLD.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT OLD.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_content_insert_revision;
CREATE TRIGGER transfer_content_insert_revision AFTER INSERT ON content_objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_content_update_revision;
CREATE TRIGGER transfer_content_update_revision AFTER UPDATE ON content_objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(NEW.object_key,'/') UNION ALL SELECT n+instr(substr(NEW.object_key,n+1),'/') FROM pos WHERE instr(substr(NEW.object_key,n+1),'/')>0) SELECT substr(NEW.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT NEW.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;

DROP TRIGGER transfer_content_delete_revision;
CREATE TRIGGER transfer_content_delete_revision AFTER DELETE ON content_objects BEGIN INSERT INTO novel_revisions(novel_id,content_revision) SELECT novel_id,1 FROM novel_gate_bindings WHERE prefix IN (WITH RECURSIVE pos(n) AS (SELECT instr(OLD.object_key,'/') UNION ALL SELECT n+instr(substr(OLD.object_key,n+1),'/') FROM pos WHERE instr(substr(OLD.object_key,n+1),'/')>0) SELECT substr(OLD.object_key,1,n-1) FROM pos WHERE n>0 UNION ALL SELECT OLD.object_key) ON CONFLICT(novel_id) DO UPDATE SET content_revision=content_revision+1; END;
