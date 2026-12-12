-- Only parsed continuation pages; never store the HTTP response or cookies.
CREATE TABLE worker_job_toc_pages (
    job_id TEXT NOT NULL REFERENCES worker_jobs(job_id) ON DELETE CASCADE,
    slot TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    page_json TEXT NOT NULL,
    PRIMARY KEY (job_id, slot)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER worker_job_toc_cleanup AFTER UPDATE OF status ON worker_jobs
WHEN NEW.status IN ('succeeded','partial','blocked','permanent')
BEGIN
    DELETE FROM worker_job_toc_pages WHERE job_id = NEW.job_id;
END;
