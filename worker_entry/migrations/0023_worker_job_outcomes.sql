-- API v2 keeps download outcomes independently of resumable checkpoints,
-- which terminal transitions and creation cleanup are allowed to clear.
ALTER TABLE worker_jobs ADD COLUMN progress_done INTEGER CHECK (progress_done >= 0);
ALTER TABLE worker_jobs ADD COLUMN progress_total INTEGER CHECK (progress_total >= 0);
-- Retry accounting counts failures, not the current logical attempt.
-- Claims start it; a recorded failure consumes it; continuations keep it.
ALTER TABLE worker_jobs ADD COLUMN attempt_started INTEGER NOT NULL DEFAULT 0 CHECK (attempt_started IN (0,1));
-- Preserve the legacy virtual-update no-op without reporting an acquisition.
ALTER TABLE worker_jobs ADD COLUMN no_acquisition_reason TEXT;

CREATE TABLE worker_job_outcomes (
    job_id TEXT NOT NULL REFERENCES worker_jobs(job_id) ON DELETE CASCADE,
    novel_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ok','none','canceled','failed')),
    total_sections INTEGER NOT NULL CHECK (total_sections >= 0),
    -- DownloadResult's complete snapshot is a lower bound. Section receipts
    -- also count actual saves from earlier continuations and retry attempts.
    updated_count INTEGER NOT NULL DEFAULT 0 CHECK (updated_count >= 0),
    PRIMARY KEY (job_id, novel_id)
) STRICT;

CREATE TABLE worker_job_section_outcomes (
    job_id TEXT NOT NULL,
    novel_id INTEGER NOT NULL,
    section_index TEXT NOT NULL,
    subtitle TEXT NOT NULL,
    section_position INTEGER NOT NULL CHECK (section_position >= 0),
    new_arrival INTEGER NOT NULL CHECK (new_arrival IN (0,1)),
    save_count INTEGER NOT NULL DEFAULT 1 CHECK (save_count >= 1),
    -- Replaying a batch after a lost D1 response must not count saves twice.
    last_execution_token TEXT NOT NULL,
    PRIMARY KEY (job_id, novel_id, section_index),
    FOREIGN KEY (job_id, novel_id) REFERENCES worker_job_outcomes(job_id, novel_id) ON DELETE CASCADE
) STRICT;
