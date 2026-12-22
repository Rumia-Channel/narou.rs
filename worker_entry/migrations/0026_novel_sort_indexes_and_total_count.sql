-- Sort keys used by the shared novel query have no index, so every
-- length / episode-count / type ordered page sorts the whole table.
-- Cover them with (key, id) indexes matching the ORDER BY tie-break.
CREATE INDEX IF NOT EXISTS novels_length_id_idx ON novels(length, id);
CREATE INDEX IF NOT EXISTS novels_general_all_no_id_idx ON novels(general_all_no, id);
CREATE INDEX IF NOT EXISTS novels_novel_type_id_idx ON novels(novel_type, id);

-- Unfiltered totals (the snapshot total count and NovelFilter::all())
-- otherwise COUNT(*) the whole novels table on every list request.
-- Keep the exact total in a single-row counter maintained in the same
-- transaction as each novels insert/delete, like worker_job_counts.
-- Only truly unrestricted filters may read it; a filtered count still
-- runs its real COUNT(*). INSERT ... ON CONFLICT DO UPDATE (the novel
-- upsert) fires no insert trigger on the update path, and id-only
-- updates do not change the count, so no UPDATE trigger is needed.
CREATE TABLE IF NOT EXISTS novel_total_count (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    total INTEGER NOT NULL CHECK (total >= 0)
) STRICT;

INSERT INTO novel_total_count(id, total)
VALUES (1, (SELECT COUNT(*) FROM novels))
ON CONFLICT(id) DO UPDATE SET total = excluded.total;

DROP TRIGGER IF EXISTS novel_total_count_insert;
CREATE TRIGGER novel_total_count_insert AFTER INSERT ON novels
BEGIN
    UPDATE novel_total_count SET total = total + 1 WHERE id = 1;
END;

DROP TRIGGER IF EXISTS novel_total_count_delete;
CREATE TRIGGER novel_total_count_delete AFTER DELETE ON novels
BEGIN
    UPDATE novel_total_count SET total = total - 1 WHERE id = 1;
END;
