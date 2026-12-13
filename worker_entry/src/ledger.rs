//! D1-backed job ledger and scheduler checkpoint (Phase 8).
//!
//! Implements [`JobQueue`] over the `worker_jobs` table (migration 0005):
//! idempotent claims, durable terminal transitions, bounded retryable
//! attempts with a durable backoff hold (`lease_until` on `retryable`
//! rows), active dedupe (one active job per kind+target+effective
//! options), and per-novel exclusion — a claim can never flip to `running`
//! while another row covering the same novel id is running (native
//! `job_conflicts_with_running` parity; the claim SQL lives in
//! `narou_rs::application::worker_ledger` so host tests pin it against
//! SQLite). The scheduler checkpoint lives in `app_state`.
//!
//! All SQL is D1 prepared statements with the same conventions as
//! `d1_repository.rs` (RFC3339 nanosecond TEXT timestamps, bound parameters).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use narou_rs::application::{
    CheckpointClaim, JobClaim, JobId, JobKind, JobLedgerStatus, JobPlan, JobQueue, JobTarget,
    QueuedJob, QueuedJobView, SchedulerCheckpoint, WorkerExecutionCheckpoint,
};
use narou_rs::application::job_status::{
    JobNewSection, JobOutcomeReport, JobProgressView, JobStatusResponse,
    UnifiedJobStatus, unified_from_ledger_status, update_status_str,
};
use narou_rs::error::{NarouError, Result};
use narou_rs::platform::{Clock, PlatformFuture};
use narou_rs::application::acquisition_lanes::{self, AcquisitionEnvelope, LaneAssignment};
use serde::Deserialize;
use wasm_bindgen::JsValue;
use worker::{D1PreparedStatement, D1Result};

use crate::db_handle::DbHandle;

/// A running claim remains owned until this lease expires. The bounded
/// execution guard is shorter than the lease, so a live redelivery is never
/// allowed to execute concurrently with the original invocation.
const JOB_LEASE: chrono::TimeDelta = chrono::TimeDelta::minutes(15);

/// Plans per ledger batch round trip. Bounded so one invocation never builds
/// an unbounded statement vector; the D1 batch and the 100-message Queue
/// batch both stay at or below this page size.
const ENQUEUE_CHUNK: usize = 100;

/// Fresh-id retries per chunk before an enqueue is reported as failed. The
/// only expected retry is an improbable job-id collision; a dedupe race is
/// resolved by re-reading the key instead of a retry.
const ENQUEUE_MAX_ATTEMPTS: usize = 3;

/// Active rows for a batch of dedupe keys in one request. The partial unique
/// index (`worker_jobs_active_dedupe`) keeps at most one active row per key;
/// should legacy rows violate that, the oldest `(created_at, job_id)` row
/// wins so repeated calls agree on the same job identity. `json_each` keeps
/// the key list to a single bind (same pattern as `d1_repository`).
const ACTIVE_BY_DEDUPE_KEYS_SQL: &str = r#"
SELECT job_id, kind, target, options, status, attempts, last_error, created_at, updated_at,
       checkpoint_json, dedupe_key
FROM worker_jobs
WHERE status IN ('pending', 'running', 'retryable')
  AND dedupe_key IN (SELECT value FROM json_each(?))
ORDER BY created_at ASC, job_id ASC
"#;

/// Fresh pending rows. `INSERT OR IGNORE` maps a dedupe race or an id
/// collision to a zero-change statement instead of aborting the whole batch;
/// the caller re-reads the dedupe key and rebuilds only the ignored rows.
const INSERT_OR_IGNORE_SQL: &str = r#"
INSERT OR IGNORE INTO worker_jobs
    (job_id, kind, target, options, status, dedupe_key, attempts, last_error, created_at, updated_at)
VALUES (?, ?, ?, ?, 'pending', ?, 0, NULL, ?, ?)
"#;

/// Fold one frozen-skipped job into the terminal `partial` state. The status
/// guard is what keeps a batch's frozen snapshot from touching a job that is
/// already executing: a dedupe hit on a running row keeps its status, lease,
/// token and checkpoint, so the live execution still owns the row (only the
/// executor's own recheck can settle it).
const SETTLE_SKIPPED_SQL: &str = r#"
UPDATE worker_jobs
SET status = ?, last_error = ?, updated_at = ?,
    lease_until = NULL, execution_token = NULL,
    checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END
WHERE job_id = ? AND status IN ('pending', 'retryable')
"#;

/// One plan's outcome from [`D1JobLedger::enqueue_batch`]: the active row that
/// now owns the plan's dedupe key (freshly inserted or pre-existing) and that
/// row's status. The payload is the requested plan — the dedupe key fixes
/// kind, target and effective options, so whoever created the row stored the
/// same job.
#[derive(Debug, Clone)]
pub struct EnqueuedJob {
    pub queued: QueuedJob,
    pub status: JobLedgerStatus,
    /// True only for the INSERT that created this row, never a dedupe hit.
    pub created: bool,
}

/// D1-backed [`JobQueue`] adapter.
pub struct D1JobLedger {
    db: DbHandle,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for D1JobLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D1JobLedger").finish_non_exhaustive()
    }
}

impl Clone for D1JobLedger {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            clock: self.clock.clone(),
        }
    }
}

/// Admission must not decode unrelated (and potentially damaged) novel fields.
#[derive(Deserialize)]
pub(crate) struct AcquisitionNovel {
    pub id: i64,
    pub ncode: Option<String>,
    pub toc_url: String,
}

impl D1JobLedger {
    pub fn new(db: DbHandle, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    pub(crate) async fn acquisition_novel(&self, target: &str) -> Result<Option<AcquisitionNovel>> {
        self.prepare_core(acquisition_lanes::lookup_novel(target))?
            .first::<AcquisitionNovel>(None).await.map_err(worker_error)
    }

    fn prepare(&self, sql: &str, values: Vec<BindValue>) -> Result<D1PreparedStatement> {
        bind_statement(self.db.prepare(sql), values)
    }

    fn prepare_core(&self, statement: narou_rs::application::worker_ledger::Statement) -> Result<D1PreparedStatement> {
        self.prepare(&statement.sql, statement.binds.into_iter().map(BindValue::Text).collect())
    }

    fn now_rfc3339(&self) -> String {
        self.clock
            .now_utc()
            .to_rfc3339_opts(SecondsFormat::Nanos, true)
    }

    fn lease_until_rfc3339(&self) -> String {
        (self.clock.now_utc() + JOB_LEASE)
            .to_rfc3339_opts(SecondsFormat::Nanos, true)
    }

    fn new_execution_token() -> String {
        let now = js_sys::Date::now() as u64;
        let random = (js_sys::Math::random() * 18_446_744_073_709_551_616.0) as u64;
        format!("e{now:016x}{random:016x}")
    }

    pub(crate) async fn toc_page(&self, job: &JobId, slot: &str, fingerprint: &str) -> Result<Option<String>> {
        self.prepare(
            "SELECT page_json FROM worker_job_toc_pages WHERE job_id=? AND slot=? AND fingerprint=?",
            vec![BindValue::Text(job.as_str().into()), BindValue::Text(slot.into()), BindValue::Text(fingerprint.into())],
        )?.first(Some("page_json")).await.map_err(worker_error)
    }

    /// Only the first durable insertion counts as progress. A changed page
    /// cannot earn unlimited renewals by oscillating between fingerprints.
    pub(crate) async fn save_toc_page(
        &self, owner: &narou_rs::platform::JobExecutionOwner, slot: &str, fingerprint: &str, payload: String,
    ) -> Result<bool> {
        let result = self.prepare(
            "INSERT INTO worker_job_toc_pages(job_id,slot,fingerprint,page_json) \
             SELECT job_id,?1,?2,?3 FROM worker_jobs WHERE job_id=?4 AND execution_token=?5 AND status='running' \
             ON CONFLICT(job_id,slot) DO NOTHING",
            vec![BindValue::Text(slot.into()), BindValue::Text(fingerprint.into()), BindValue::Text(payload),
                BindValue::Text(owner.job_id().into()), BindValue::Text(owner.execution_token().into())],
        )?.run().await.map_err(worker_error)?;
        Ok(changed_rows(&result)? != 0)
    }

    /// Read one job row by id.
    async fn select_row(&self, job_id: &str) -> Result<Option<JobRow>> {
        let statement = self.prepare(
            "SELECT job_id, kind, target, options, status, attempts, last_error, created_at, updated_at,
                    checkpoint_json, site_key, normalized_target,
                    CASE WHEN status NOT IN ('pending','retryable') OR kind NOT IN ('download','update','author_check') THEN NULL
                      WHEN wait_reason = 'capacity' AND lease_until > ?2 THEN 'capacity'
                      WHEN EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = worker_jobs.job_id) THEN 'dispatch'
                      WHEN EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE site_key = worker_jobs.site_key)
                        OR EXISTS (SELECT 1 FROM worker_jobs AS owner WHERE owner.job_id != worker_jobs.job_id
                          AND owner.kind IN ('download','update','author_check')
                          AND (owner.site_key IS NULL OR owner.site_key = worker_jobs.site_key) AND owner.lease_until > ?2
                          AND (owner.status = 'running' OR (owner.status = 'permanent' AND owner.execution_token IS NOT NULL)))
                        THEN 'site' ELSE 'lane' END AS wait_reason
             FROM worker_jobs WHERE job_id = ?1 LIMIT 1",
            vec![BindValue::Text(job_id.to_string()), BindValue::Text(self.now_rfc3339())],
        )?;
        let row = statement.first::<JobRow>(None).await.map_err(worker_error)?;
        Ok(row)
    }

    /// Active rows for a chunk of dedupe keys, in one request.
    async fn select_active_by_dedupe_keys(
        &self,
        dedupe_keys: &[String],
    ) -> Result<HashMap<String, JobRow>> {
        if dedupe_keys.is_empty() {
            return Ok(HashMap::new());
        }
        let keys = serde_json::to_string(dedupe_keys).map_err(|error| {
            NarouError::Platform(format!("job dedupe key serialization: {error}"))
        })?;
        let statement = self.prepare(ACTIVE_BY_DEDUPE_KEYS_SQL, vec![BindValue::Text(keys)])?;
        let rows: Vec<JobRow> = statement
            .all()
            .await
            .map_err(worker_error)?
            .results()
            .map_err(worker_error)?;
        let mut active = HashMap::with_capacity(rows.len());
        for row in rows {
            // Oldest row wins for a legacy duplicate; the partial unique
            // index makes this unreachable for rows this ledger wrote.
            if let Some(key) = row.dedupe_key.clone() {
                active.entry(key).or_insert(row);
            }
        }
        Ok(active)
    }

    /// One fresh pending insert statement (id, kind, target, options, dedupe
    /// key, timestamps). `INSERT OR IGNORE` keeps an id collision or a dedupe
    /// race from failing the whole batch.
    fn pending_insert_statement(
        &self,
        job_id: &JobId,
        job: &JobPlan,
        options: &str,
        dedupe_key: &str,
        now: &str,
    ) -> Result<D1PreparedStatement> {
        self.prepare(
            INSERT_OR_IGNORE_SQL,
            vec![
                BindValue::Text(job_id.as_str().to_string()),
                BindValue::Text(job.kind.as_str().to_string()),
                BindValue::Text(job.target.as_str()),
                BindValue::Text(options.to_string()),
                BindValue::Text(dedupe_key.to_string()),
                BindValue::Text(now.to_string()),
                BindValue::Text(now.to_string()),
            ],
        )
    }

    /// Enqueue several plans with the same dedupe/insert semantics as the
    /// single-plan path, but with bounded batch round trips: one active-key
    /// SELECT per chunk, one INSERT OR IGNORE batch per chunk, and a dedupe
    /// re-read only for statements that were ignored. Outcomes stay in input
    /// order, and two plans that share a dedupe key (duplicate targets in one
    /// request) get the same job id — no double insertion.
    pub async fn enqueue_batch(&self, jobs: &[JobPlan]) -> Result<Vec<EnqueuedJob>> {
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let mut options = Vec::with_capacity(jobs.len());
        for job in jobs {
            options.push(serde_json::to_string(&job.options).map_err(|error| {
                NarouError::Platform(format!("job options serialization: {error}"))
            })?);
        }
        let dedupe_keys: Vec<String> = jobs.iter().map(JobPlan::dedupe_key).collect();
        let mut outcomes: Vec<Option<EnqueuedJob>> =
            std::iter::repeat_with(|| None).take(jobs.len()).collect();
        for start in (0..jobs.len()).step_by(ENQUEUE_CHUNK) {
            let end = (start + ENQUEUE_CHUNK).min(jobs.len());
            let existing = self
                .select_active_by_dedupe_keys(&dedupe_keys[start..end])
                .await?;
            let mut pending: Vec<usize> = Vec::new();
            for index in start..end {
                match existing.get(&dedupe_keys[index]) {
                    Some(row) => {
                        outcomes[index] = Some(EnqueuedJob {
                            queued: QueuedJob {
                                job_id: JobId(row.job_id.clone()),
                                job: jobs[index].clone(),
                            },
                            status: JobLedgerStatus::parse(&row.status)?,
                            created: false,
                        });
                    }
                    None => pending.push(index),
                }
            }
            for _ in 0..ENQUEUE_MAX_ATTEMPTS {
                if pending.is_empty() {
                    break;
                }
                let now = self.now_rfc3339();
                let mut statements = Vec::with_capacity(pending.len());
                let mut planned: Vec<(usize, JobId)> = Vec::with_capacity(pending.len());
                for &index in &pending {
                    let job_id = JobId(Self::new_job_id());
                    statements.push(self.pending_insert_statement(
                        &job_id,
                        &jobs[index],
                        &options[index],
                        &dedupe_keys[index],
                        &now,
                    )?);
                    planned.push((index, job_id));
                }
                let results = self.db.batch(statements).await.map_err(worker_error)?;
                ensure_batch_success(&results)?;
                let mut ignored: Vec<usize> = Vec::new();
                for (position, (index, job_id)) in planned.iter().enumerate() {
                    if changed_rows(&results[position])? > 0 {
                        outcomes[*index] = Some(EnqueuedJob {
                            queued: QueuedJob {
                                job_id: job_id.clone(),
                                job: jobs[*index].clone(),
                            },
                            status: JobLedgerStatus::Pending,
                            created: true,
                        });
                    } else {
                        ignored.push(*index);
                    }
                }
                if ignored.is_empty() {
                    pending.clear();
                    break;
                }
                // A zero-change INSERT is either a dedupe race (another
                // writer won the same key) or an id collision. One re-read
                // resolves the races; the rest regenerate ids.
                let retry_keys: Vec<String> =
                    ignored.iter().map(|index| dedupe_keys[*index].clone()).collect();
                let winners = self.select_active_by_dedupe_keys(&retry_keys).await?;
                let mut retry = Vec::new();
                for index in ignored {
                    match winners.get(&dedupe_keys[index]) {
                        Some(row) => {
                            outcomes[index] = Some(EnqueuedJob {
                                queued: QueuedJob {
                                    job_id: JobId(row.job_id.clone()),
                                    job: jobs[index].clone(),
                                },
                                status: JobLedgerStatus::parse(&row.status)?,
                                created: false,
                            });
                        }
                        None => retry.push(index),
                    }
                }
                pending = retry;
            }
            if let Some(index) = pending.first() {
                return Err(NarouError::Platform(format!(
                    "D1 job enqueue failed after {ENQUEUE_MAX_ATTEMPTS} attempts for {} plan(s) \
                     (first target {:?})",
                    pending.len(),
                    jobs[*index].target.as_str(),
                )));
            }
        }
        outcomes
            .into_iter()
            .map(|outcome| {
                outcome.ok_or_else(|| {
                    NarouError::Platform("job enqueue left a plan unresolved".to_string())
                })
            })
            .collect()
    }

    /// A chained conversion belongs to the acquisition's original epoch.
    /// Its checkpoint and pending row become visible in the same INSERT.
    pub(crate) async fn enqueue_with_origin(
        &self,
        job: &JobPlan,
        origin: &narou_rs::application::novel_access::AccessOrigin,
    ) -> Result<EnqueuedJob> {
        let origin_json = serde_json::to_string(origin).map_err(worker_error)?;
        let dedupe = format!("{}:write_origin:{origin_json}", job.dedupe_key());
        let from_existing = |row: JobRow| -> Result<EnqueuedJob> {
            if Self::checkpoint_from_row(&row)?.and_then(|checkpoint| checkpoint.write_origin).as_ref() != Some(origin) {
                return Err(NarouError::Platform("queued conversion writer origin changed".into()));
            }
            Ok(EnqueuedJob {
                status: JobLedgerStatus::parse(&row.status)?,
                created: false,
                queued: QueuedJob { job_id: JobId(row.job_id), job: job.clone() },
            })
        };
        if let Some(row) = self.select_active_by_dedupe_keys(std::slice::from_ref(&dedupe)).await?.remove(&dedupe) {
            return from_existing(row);
        }
        let options = serde_json::to_string(&job.options).map_err(worker_error)?;
        let novel_id = match job.target { JobTarget::Id(id) => Some(id), _ => None };
        for _ in 0..ENQUEUE_MAX_ATTEMPTS {
            let job_id = JobId(Self::new_job_id());
            let checkpoint = serde_json::to_string(&WorkerExecutionCheckpoint::planned(job_id.clone(), novel_id).with_write_origin(origin.clone())).map_err(worker_error)?;
            let now = self.now_rfc3339();
            let statement = self.prepare(
                "INSERT OR IGNORE INTO worker_jobs(job_id,kind,target,options,status,dedupe_key,attempts,last_error,created_at,updated_at,checkpoint_json) VALUES(?,?,?,?,'pending',?,0,NULL,?,?,?)",
                vec![BindValue::Text(job_id.as_str().into()), BindValue::Text(job.kind.as_str().into()), BindValue::Text(job.target.as_str()), BindValue::Text(options.clone()), BindValue::Text(dedupe.clone()), BindValue::Text(now.clone()), BindValue::Text(now), BindValue::Text(checkpoint)],
            )?;
            if changed_rows(&statement.run().await.map_err(worker_error)?)? > 0 {
                return Ok(EnqueuedJob { queued: QueuedJob { job_id, job: job.clone() }, status: JobLedgerStatus::Pending, created: true });
            }
            if let Some(row) = self.select_active_by_dedupe_keys(std::slice::from_ref(&dedupe)).await?.remove(&dedupe) {
                return from_existing(row);
            }
        }
        Err(NarouError::Platform("queued conversion could not reserve its original writer epoch".into()))
    }

    /// A fresh, practically-unique job id (timestamp + random hex).
    fn new_job_id() -> String {
        let now = js_sys::Date::now() as u64;
        let random = (js_sys::Math::random() * 4_294_967_296.0) as u64;
        format!("j{now:016x}{random:08x}")
    }
    fn checkpoint_from_row(row: &JobRow) -> Result<Option<WorkerExecutionCheckpoint>> {
        row.checkpoint_json
            .as_deref()
            .map(|value| {
                serde_json::from_str(value).map_err(|error| {
                    NarouError::Platform(format!(
                        "execution checkpoint for job {} is corrupt: {error}",
                        row.job_id
                    ))
                })
            })
            .transpose()
    }

    /// Pre-claim discovery for preparing storage under the saved origin.
    /// The claim still returns the authoritative checkpoint for execution.
    pub(crate) async fn execution_checkpoint(&self, job_id: &JobId) -> Result<Option<WorkerExecutionCheckpoint>> {
        match self.select_row(job_id.as_str()).await? {
            Some(row) => Self::checkpoint_from_row(&row),
            None => Ok(None),
        }
    }

    pub(crate) async fn restart_checkpoint(&self, job_id: &JobId, execution_token: &str, checkpoint: &WorkerExecutionCheckpoint) -> Result<()> {
        let value = serde_json::to_string(checkpoint).map_err(worker_error)?;
        let now = self.now_rfc3339();
        let results = self.db.batch(vec![
            self.prepare_core(narou_rs::application::worker_ledger::restart_checkpoint(&now, job_id.as_str(), execution_token, &value))?,
            self.prepare(
                "UPDATE worker_jobs SET progress_done = ?, progress_total = NULL
                 WHERE job_id = ? AND status = 'running' AND execution_token = ?",
                vec![
                    BindValue::Int(i64::try_from(checkpoint.next_section_index.unwrap_or(0)).map_err(worker_error)?),
                    BindValue::Text(job_id.as_str().into()),
                    BindValue::Text(execution_token.into()),
                ],
            )?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        if changed_rows(results.first().ok_or_else(|| worker_error("missing checkpoint restart result"))?)? == 0 {
            return Err(NarouError::Platform(format!("execution checkpoint restart ownership for job {job_id} is no longer valid")));
        }
        Ok(())
    }

    /// A terminal token is only a revocation candidate after expiry. The
    /// repository rechecks it and fences the old epoch in its release batch.
    pub(crate) async fn terminal_creation_checkpoint(&self, job_id: &JobId) -> Result<Option<(String, bool)>> {
        #[derive(Deserialize)]
        struct TerminalCreation { checkpoint_json: String, eligible: u32 }
        let row = self.prepare(
            "SELECT checkpoint_json,CASE WHEN execution_token IS NULL OR lease_until<=?2 THEN 1 ELSE 0 END AS eligible FROM worker_jobs WHERE job_id=?1 AND status IN ('succeeded','partial','blocked','permanent') AND json_extract(checkpoint_json,'$.creation_reservation') IS NOT NULL",
            vec![BindValue::Text(job_id.as_str().to_owned()), BindValue::Text(self.now_rfc3339())],
        )?.first::<TerminalCreation>(None).await.map_err(worker_error)?;
        Ok(row.map(|row| (row.checkpoint_json, row.eligible != 0)))
    }

    pub(crate) async fn clear_terminal_creation_checkpoint(&self, job_id: &JobId, expected: &str) -> Result<()> {
        self.prepare(
            "UPDATE worker_jobs SET checkpoint_json=NULL WHERE job_id=? AND status IN ('succeeded','partial','blocked','permanent') AND execution_token IS NULL AND checkpoint_json=?",
            vec![BindValue::Text(job_id.as_str().to_owned()), BindValue::Text(expected.to_owned())],
        )?.run().await.map_err(worker_error)?;
        Ok(())
    }

    pub(crate) async fn pending_creation_releases(&self, cursor: Option<&str>, limit: usize) -> Result<(Vec<JobId>, Option<String>)> {
        let limit = limit.clamp(1, 100);
        let rows = self.prepare(
            "SELECT job_id FROM worker_jobs INDEXED BY worker_jobs_terminal_checkpoint
             WHERE job_id>? AND status IN ('succeeded','partial','blocked','permanent') AND checkpoint_json IS NOT NULL
             AND (execution_token IS NULL OR lease_until<=?) AND json_extract(checkpoint_json,'$.creation_reservation') IS NOT NULL
             ORDER BY job_id LIMIT ?",
            vec![BindValue::Text(cursor.unwrap_or("").to_owned()), BindValue::Text(self.now_rfc3339()), BindValue::Int(limit as i64)],
        )?.all().await.map_err(worker_error)?.results::<JobIdRow>().map_err(worker_error)?;
        let next = if rows.len() == limit { rows.last().map(|row| row.job_id.clone()) } else { None };
        Ok((rows.into_iter().map(|row| JobId(row.job_id)).collect(), next))
    }

    fn claimed_from_row(row: &JobRow, execution_token: String) -> Result<JobClaim> {
        Ok(JobClaim::Claimed {
            execution_token,
            checkpoint: Self::checkpoint_from_row(row)?,
        })
    }



    /// Durably record an envelope that could not be mapped to a job
    /// (malformed payload, unsupported version, unknown job id) as `blocked`.
    /// Idempotent per message id (`INSERT OR IGNORE`), so redeliveries of a
    /// poison payload settle on one row and are acked.
    pub async fn record_rejected(&self, job_id: &str, reason: &str) -> Result<()> {
        let now = self.now_rfc3339();
        let statement = self.prepare(
            "INSERT OR IGNORE INTO worker_jobs (job_id, kind, target, options, status, dedupe_key, attempts, last_error, created_at, updated_at)
             VALUES (?, 'unknown', '*', '[]', 'blocked', ?, 0, ?, ?, ?)",
            vec![
                BindValue::Text(job_id.to_string()),
                BindValue::Text(format!("rejected:{job_id}")),
                BindValue::Text(reason.to_string()),
                BindValue::Text(now.clone()),
                BindValue::Text(now),
            ],
        )?;
        let result = statement.run().await.map_err(worker_error)?;
        if !result.success() {
            return Err(NarouError::Platform(
                result
                    .error()
                    .unwrap_or_else(|| "D1 rejected-job recording failed".to_string()),
            ));
        }
        Ok(())
    }

    /// `GET /api/jobs/:id` 用の読み取り (`lib.rs::api_job`)。
    ///
    /// [`JobQueue::get`] (実行経路) は計画が必須なので未知の `kind` を拒否
    /// するが、HTTP の閲覧では `record_rejected` が書く `kind='unknown'` の
    /// poison 行も閲覧できなければならない — 行は存在するので 404 も 500 も
    /// なく、生の kind 文字列のまま [`JobView`] で返す。
    pub async fn get_view(&self, job_id: &JobId) -> Result<Option<JobView>> {
        let Some(row) = self.select_row(job_id.as_str()).await? else {
            return Ok(None);
        };
        let mut view = row.into_view()?;
        view.acquisition_lane = self.assignment(job_id).await?.map(|assignment| assignment.lane);
        Ok(Some(view))
    }

    // ------------------------------------------------------------------
    // Web UI queue mutations (token-blind operator actions)
    // ------------------------------------------------------------------
    //
    // These back `webui/queue_actions.rs`. The worker has no `cancelled`
    // ledger status and the Cloudflare Queue keeps already-sent envelopes,
    // so removing a job cannot be a row deletion: a delivered envelope for
    // a deleted row is durably re-ledgered as a phantom `blocked` row by
    // `record_rejected`, and `JobLedgerStatus::parse` rejects any
    // non-canonical status (a custom tombstone would retry-storm the
    // consumer). The only consistent "this job never runs" state is a
    // terminal row, written unconditionally — these are operator actions,
    // not executor outcomes. Pending work loses its token; cancelled running
    // work retains a draining lease until its invocation stops. Every later
    // delivery sees `AlreadyTerminal` and acks. `queue/status` counts it under `failed`
    // (the only terminal bucket the Web UI has for non-success rows) —
    // documented in `webui/queue_actions.rs`.

    /// Mark every pending / retryable row terminal (`permanent` + `reason`).
    /// Returns the number of tombstoned rows. Running rows are untouched —
    /// native `clear_non_running` parity.
    pub async fn cancel_all_pending(&self, reason: &str) -> Result<usize> {
        let statement = self.prepare(
            "UPDATE worker_jobs
             SET status = ?, last_error = ?, updated_at = ?,
                 lease_until = NULL, execution_token = NULL,
                 checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END, admission_waiting = 0
             WHERE status IN ('pending', 'retryable')",
            vec![
                BindValue::Text(status_str(JobLedgerStatus::Permanent).to_string()),
                BindValue::Text(reason.to_string()),
                BindValue::Text(self.now_rfc3339()),
            ],
        )?;
        // D1 meta.changes includes the counter triggers. SQLite changes()
        // counts only the ledger rows; read it in the same atomic batch.
        #[derive(Deserialize)]
        struct Count { n: usize }
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::release_pending(None))?,
            statement,
            self.db.prepare("SELECT changes() AS n"),
        ])
            .await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        results.get(2).ok_or_else(|| worker_error("missing cancellation count"))?
            .results::<Count>().map_err(worker_error)?
            .into_iter().next().map(|row| row.n)
            .ok_or_else(|| worker_error("missing cancellation count"))
    }

    /// Tombstone one pending / retryable row; `false` when no such row
    /// exists (native `remove_pending` parity: running, terminal, and
    /// unknown ids are not removable).
    pub async fn cancel_pending_job(&self, job_id: &str, reason: &str) -> Result<bool> {
        let statement = self.prepare(
            "UPDATE worker_jobs
             SET status = ?, last_error = ?, updated_at = ?,
                 lease_until = NULL, execution_token = NULL,
                 checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END, admission_waiting = 0
             WHERE job_id = ? AND status IN ('pending', 'retryable')",
            vec![
                BindValue::Text(status_str(JobLedgerStatus::Permanent).to_string()),
                BindValue::Text(reason.to_string()),
                BindValue::Text(self.now_rfc3339()),
                BindValue::Text(job_id.to_string()),
            ],
        )?;
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::release_pending(Some(job_id)))?,
            statement,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        Ok(changed_rows(results.get(1).ok_or_else(|| worker_error("missing cancellation result"))?)? > 0)
    }

    /// Settle a just-enqueued plan as skipped (`partial` + reason) when the
    /// planning boundary decides the job must not run (frozen target). Same
    /// token-blind tombstone shape as [`cancel_pending_job`] — the row drops
    /// out of the active set, any later delivery claims it `AlreadyTerminal`
    /// and acks, and `partial` is the same terminal bucket the native web
    /// worker reports for a single-target frozen skip (mistook=1 → partial).
    /// `false` when the row is not pending/retryable (a dedupe hit on a
    /// running job leaves it running).
    pub async fn settle_skipped(&self, job_id: &JobId, reason: &str) -> Result<bool> {
        let statement = self.prepare(
            SETTLE_SKIPPED_SQL,
            vec![
                BindValue::Text(status_str(JobLedgerStatus::Partial).to_string()),
                BindValue::Text(reason.to_string()),
                BindValue::Text(self.now_rfc3339()),
                BindValue::Text(job_id.as_str().to_string()),
            ],
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    /// Cancel logically without releasing physical execution ownership. Wasm
    /// keeps running until its next outcome boundary; successors must wait.
    pub async fn cancel_running_job(&self, job_id: &str, reason: &str) -> Result<bool> {
        let statement = self.prepare(
            "UPDATE worker_jobs
             SET status = ?, last_error = ?, updated_at = ?,
                 checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END
             WHERE job_id = ? AND status = 'running'",
            vec![
                BindValue::Text(status_str(JobLedgerStatus::Permanent).to_string()),
                BindValue::Text(reason.to_string()),
                BindValue::Text(self.now_rfc3339()),
                BindValue::Text(job_id.to_string()),
            ],
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    pub async fn finish_cancelled(&self, job_id: &JobId, execution_token: &str) -> Result<bool> {
        let statement = self.prepare(
            "UPDATE worker_jobs SET lease_until = NULL, execution_token = NULL
             WHERE job_id = ? AND status = 'permanent' AND last_error = ? AND (execution_token = ? OR execution_token IS NULL)",
            vec![BindValue::Text(job_id.as_str().to_string()), BindValue::Text(crate::consumer::USER_CANCEL_REASON.to_owned()), BindValue::Text(execution_token.to_string())],
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    /// A user cancellation retains the token until physical execution stops,
    /// so both status and token must still match before starting more work.
    pub(crate) async fn ensure_execution_active(&self, job_id: &JobId, execution_token: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct ActiveExecution { active: u32 }
        let row = self.prepare(
            "SELECT EXISTS(SELECT 1 FROM worker_jobs WHERE job_id = ? AND status = 'running' AND execution_token = ?) AS active",
            vec![BindValue::Text(job_id.as_str().into()), BindValue::Text(execution_token.into())],
        )?.first::<ActiveExecution>(None).await.map_err(worker_error)?;
        if row.is_some_and(|row| row.active != 0) {
            Ok(())
        } else {
            Err(NarouError::SuspendDownload("job execution was cancelled or superseded".into()))
        }
    }

    /// Bounded cancellation scan; a request fixes `before` and advances `after`.
    pub async fn running_job_ids(&self, after: &str, before: &str) -> Result<Vec<String>> {
        let statement = self.prepare_core(narou_rs::application::worker_ledger::select_running(
            after, before,
        ))?;
        let rows = statement
            .all()
            .await
            .map_err(worker_error)?
            .results::<JobIdRow>()
            .map_err(worker_error)?;
        Ok(rows.into_iter().map(|row| row.job_id).collect())
    }

    pub async fn running_job_count(&self) -> Result<i64> {
        Ok(self.db.prepare("SELECT COUNT(*) AS n FROM worker_jobs WHERE status = 'running'")
            .first::<i64>(Some("n")).await.map_err(worker_error)?.unwrap_or(0))
    }

    /// Number of active rows (`pending` / `retryable` / `running`) in one
    /// snapshot query. The `webui.table.reload-timing = queue` gate treats
    /// 0 as "queue drained" — native `queue.active_pending_count() == 0 &&
    /// running_jobs.is_empty()` over the same active set. A `retryable`
    /// row whose backoff hold elapsed still counts: it is still queued.
    pub async fn active_job_count(&self) -> Result<usize> {
        let statement = self.db.prepare(
            "SELECT COUNT(*) AS n FROM worker_jobs
             WHERE status IN ('pending', 'retryable', 'running')",
        );
        let count = statement
            .first::<i64>(Some("n"))
            .await
            .map_err(worker_error)?;
        Ok(usize::try_from(count.unwrap_or(0)).unwrap_or(0))
    }

    /// Expired executions eligible for manual recovery, with their queue lane.
    pub async fn stale_running_jobs(&self, after: &str, before: &str) -> Result<Vec<QueuedJobRoute>> {
        let statement = self.prepare_core(narou_rs::application::worker_ledger::select_stale_running(
            after, before,
        ))?;
        let rows = statement
            .all()
            .await
            .map_err(worker_error)?
            .results::<QueuedJobRoute>()
            .map_err(worker_error)?;
        Ok(rows)
    }

    /// Capacity deferral owns no execution/site lease and spends no attempt.
    /// Expired running rows remain visible to the crash reaper, which accounts
    /// for their lost execution rather than laundering it into admission work.
    pub async fn park_for_capacity(&self, job_id: &JobId) -> Result<()> {
        self.prepare_core(narou_rs::application::worker_ledger::park_capacity(
            &self.now_rfc3339(), job_id.as_str(),
        ))?.run().await.map_err(worker_error)?;
        Ok(())
    }

    pub async fn park_for_admission(&self, job_id: &JobId, normalized_target: &str, site_key: Option<&str>) -> Result<()> {
        let statement = self.prepare_core(narou_rs::application::worker_ledger::park_admission(
            &self.now_rfc3339(), job_id.as_str(), normalized_target, site_key,
        ))?;
        statement.run().await.map_err(worker_error)?;
        Ok(())
    }

    pub async fn waiting_jobs(&self) -> Result<Vec<QueuedJobRoute>> {
        let statement = self.prepare_core(narou_rs::application::worker_ledger::select_waiting_converts(
            &self.now_rfc3339(), 8,
        ))?;
        statement.all().await.map_err(worker_error)?.results().map_err(worker_error)
    }

    pub async fn mark_waiting_dispatched(&self, job_id: &str) -> Result<bool> {
        let statement = self.prepare_core(narou_rs::application::worker_ledger::mark_waiting_dispatched(
            &self.now_rfc3339(), job_id,
        ))?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    /// Active rows whose scheduled progress point passed `stuck_before`
    /// (canonical RFC3339). See
    /// [`narou_rs::application::worker_ledger::select_stuck`]; `limit` caps
    /// how many rows one call returns (one cron page).
    pub async fn stuck_jobs(&self, stuck_before: &str, limit: usize) -> Result<Vec<StuckJob>> {
        let mut statement = narou_rs::application::worker_ledger::select_stuck(
            stuck_before, limit.saturating_add(usize::from(acquisition_lanes::LANE_COUNT)),
        );
        statement.sql = format!(
            "SELECT stuck.* FROM ({}) AS stuck WHERE NOT EXISTS \
             (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = stuck.job_id) LIMIT {limit}",
            statement.sql,
        );
        let statement = self.prepare(
            &statement.sql,
            statement.binds.into_iter().map(BindValue::Text).collect(),
        )?;
        let rows = statement
            .all()
            .await
            .map_err(worker_error)?
            .results::<StuckJob>()
            .map_err(worker_error)?;
        Ok(rows)
    }

    /// Throttle-mark one stuck row before re-sending its envelope
    /// (`worker_ledger::mark_reenqueue`). Returns `true` when the row was
    /// still active and still stuck — only then may the caller send a fresh
    /// envelope. `false` means a live delivery or a concurrent reaper tick
    /// already moved the row, and no duplicate must be produced.
    pub async fn touch_for_reenqueue(&self, job_id: &str, stuck_before: &str) -> Result<bool> {
        let mut statement = narou_rs::application::worker_ledger::mark_reenqueue(
            &self.now_rfc3339(),
            job_id,
            stuck_before,
        );
        statement.sql.push_str(" AND NOT EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = worker_jobs.job_id)");
        let statement = self.prepare(
            &statement.sql,
            statement.binds.into_iter().map(BindValue::Text).collect(),
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    /// Durably close one stuck `retryable` row whose retry budget is spent
    /// (`worker_ledger::finalize_stuck`). Returns `true` when the row was
    /// tombstoned; `false` when it moved on (a live delivery claimed it or
    /// it already settled).
    pub async fn finalize_stuck(
        &self,
        job_id: &str,
        stuck_before: &str,
        min_attempts: u32,
        reason: &str,
    ) -> Result<bool> {
        let mut statement = narou_rs::application::worker_ledger::finalize_stuck(
            reason,
            &self.now_rfc3339(),
            job_id,
            stuck_before,
            min_attempts,
        );
        statement.sql.push_str(" AND NOT EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = worker_jobs.job_id)");
        let statement = self.prepare(
            &statement.sql,
            statement.binds.into_iter().map(BindValue::Text).collect(),
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }
}

const EXTERNAL_JOB_STATUS_SQL: &str = r#"
SELECT job_id,kind,target,status,attempts+attempt_started AS attempts,last_error,created_at,updated_at,
       progress_done,progress_total,no_acquisition_reason,
       CASE WHEN json_valid(checkpoint_json)
         THEN CASE WHEN json_type(checkpoint_json,'$.next_section_index')='integer'
           AND json_extract(checkpoint_json,'$.next_section_index')>=0
         THEN json_extract(checkpoint_json,'$.next_section_index') END
       END AS checkpoint_done
FROM worker_jobs WHERE job_id=?
"#;

const EXTERNAL_OUTCOMES_SQL: &str = r#"
SELECT novel_id,title,status,total_sections,
       MAX(updated_count,COALESCE((
         SELECT SUM(save_count) FROM worker_job_section_outcomes AS section
         WHERE section.job_id=outcome.job_id AND section.novel_id=outcome.novel_id
       ),0)) AS updated_count
FROM worker_job_outcomes AS outcome WHERE job_id=? ORDER BY novel_id
"#;

const EXTERNAL_SECTIONS_SQL: &str = r#"
SELECT novel_id,section_index,subtitle FROM worker_job_section_outcomes
WHERE job_id=? AND new_arrival=1 ORDER BY novel_id,section_position,rowid
"#;

const UPSERT_DOWNLOAD_OUTCOME_SQL: &str = r#"
INSERT INTO worker_job_outcomes(job_id,novel_id,title,status,total_sections,updated_count)
SELECT job_id,?1,?2,?3,?4,?5 FROM worker_jobs
WHERE job_id=?6 AND status='running' AND execution_token=?7
ON CONFLICT(job_id,novel_id) DO UPDATE SET
  title=CASE WHEN excluded.title='' THEN worker_job_outcomes.title ELSE excluded.title END,
  status=excluded.status,total_sections=excluded.total_sections,
  updated_count=MAX(worker_job_outcomes.updated_count,excluded.updated_count)
"#;

const UPSERT_SECTION_OUTCOME_SQL: &str = r#"
INSERT INTO worker_job_section_outcomes(
  job_id,novel_id,section_index,subtitle,section_position,new_arrival,save_count,last_execution_token)
SELECT job_id,?1,?2,?3,?4,?5,1,?6 FROM worker_jobs
WHERE job_id=?7 AND status='running' AND execution_token=?6
ON CONFLICT(job_id,novel_id,section_index) DO UPDATE SET
  subtitle=excluded.subtitle,
  new_arrival=MAX(worker_job_section_outcomes.new_arrival,excluded.new_arrival),
  save_count=worker_job_section_outcomes.save_count+
    CASE WHEN worker_job_section_outcomes.last_execution_token IS NOT excluded.last_execution_token
    THEN 1 ELSE 0 END,
  last_execution_token=excluded.last_execution_token
"#;

const SAVE_DOWNLOAD_PROGRESS_SQL: &str = r#"
UPDATE worker_jobs SET progress_done=?1,progress_total=?2
WHERE job_id=?3 AND status='running' AND execution_token=?4
"#;

const TOUCH_DOWNLOAD_OUTCOME_SQL: &str = r#"
UPDATE worker_jobs SET updated_at=?
WHERE job_id=? AND status='running' AND execution_token=?
"#;

const RECORD_NO_ACQUISITION_SQL: &str = r#"
UPDATE worker_jobs SET no_acquisition_reason=?1,updated_at=?2
WHERE job_id=?3 AND status='running' AND execution_token=?4
"#;

/// One observed completed section, buffered only until the next bounded batch.
pub(crate) struct SectionOutcome {
    pub index: String,
    pub subtitle: String,
    pub position: u64,
    pub new_arrival: bool,
}


pub(crate) struct DownloadProgress {
    pub report: JobOutcomeReport,
    pub done: u64,
}

#[derive(Deserialize)]
struct ExternalJobRow {
    job_id: String,
    kind: String,
    target: String,
    status: String,
    attempts: u32,
    last_error: Option<String>,
    created_at: String,
    updated_at: String,
    progress_done: Option<u64>,
    progress_total: Option<u64>,
    checkpoint_done: Option<u64>,
    no_acquisition_reason: Option<String>,
}

#[derive(Deserialize)]
struct ExternalSectionRow {
    novel_id: i64,
    section_index: String,
    subtitle: String,
}

impl D1JobLedger {
    /// Read state and outcomes in one primary snapshot, never the UI replica.
    /// This intentionally does not change the legacy JobQueue / JobView shape.
    pub async fn external_job_status(&self, id: &JobId) -> Result<Option<JobStatusResponse>> {
        let db = self.db.primary_view();
        let bind_id = |sql: &str| bind_statement(
            db.prepare(sql),
            vec![BindValue::Text(id.as_str().to_owned())],
        );
        let results = db.batch(vec![
            bind_id(EXTERNAL_JOB_STATUS_SQL)?,
            bind_id(EXTERNAL_OUTCOMES_SQL)?,
            bind_id(EXTERNAL_SECTIONS_SQL)?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        let mut rows = results.first().ok_or_else(|| worker_error("missing external job row"))?
            .results::<ExternalJobRow>().map_err(worker_error)?;
        let Some(row) = rows.pop() else { return Ok(None) };
        let mut outcomes = results.get(1).ok_or_else(|| worker_error("missing external outcomes"))?
            .results::<JobOutcomeReport>().map_err(worker_error)?;
        let sections = results.get(2).ok_or_else(|| worker_error("missing external sections"))?
            .results::<ExternalSectionRow>().map_err(worker_error)?;
        let positions: HashMap<i64, usize> = outcomes.iter().enumerate()
            .map(|(index, outcome)| (outcome.novel_id, index)).collect();
        for section in sections {
            let index = positions.get(&section.novel_id)
                .ok_or_else(|| worker_error("section outcome has no novel outcome"))?;
            outcomes[*index].new_sections.push(JobNewSection {
                index: section.section_index,
                subtitle: section.subtitle,
            });
        }
        narou_rs::application::job_status::normalize_outcomes(&mut outcomes);
        let progress = match (row.progress_done, row.checkpoint_done) {
            (Some(done), cursor) => Some(JobProgressView::new(
                done.max(cursor.unwrap_or(0)), row.progress_total,
            )),
            (None, Some(done)) => Some(JobProgressView::new(done, None)),
            (None, None) => None,
        };
        let ledger_status = JobLedgerStatus::parse(&row.status)?;
        // Legacy virtual updates are successful no-ops, not acquisitions. Keep
        // the old ledger output while making that limitation explicit in v2.
        let no_acquisition = ledger_status == JobLedgerStatus::Succeeded
            && row.kind == "update" && row.no_acquisition_reason.is_some();
        let status = if no_acquisition {
            UnifiedJobStatus::Blocked
        } else {
            unified_from_ledger_status(ledger_status)
        };
        let error = if no_acquisition { row.no_acquisition_reason } else { row.last_error };
        Ok(Some(JobStatusResponse {
            job_id: row.job_id,
            kind: row.kind,
            target: row.target,
            status,
            raw_status: row.status,
            progress,
            results: outcomes,
            error,
            attempts: row.attempts,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
        }))
    }

    pub(crate) async fn record_no_acquisition(
        &self,
        job_id: &JobId,
        execution_token: &str,
        reason: &str,
    ) -> Result<()> {
        let statement = self.prepare(RECORD_NO_ACQUISITION_SQL, vec![
            BindValue::Text(reason.into()), BindValue::Text(self.now_rfc3339()),
            BindValue::Text(job_id.as_str().into()), BindValue::Text(execution_token.into()),
        ])?;
        if changed_rows(&statement.run().await.map_err(worker_error)?)? == 0 {
            return Err(worker_error(format!("no-acquisition outcome ownership for job {job_id} is no longer valid")));
        }
        Ok(())
    }

    /// Every statement rechecks the current token. Checkpoints may be cleared
    /// on terminal exit, but these observations survive retries and restarts.
    async fn save_download_state(
        &self,
        job_id: &JobId,
        execution_token: &str,
        report: &JobOutcomeReport,
        progress: Option<(u64, u64)>,
        sections: &[SectionOutcome],
        checkpoint: Option<&WorkerExecutionCheckpoint>,
    ) -> Result<()> {
        if sections.len() > ENQUEUE_CHUNK {
            return Err(worker_error("download outcome batch exceeds its bounded page"));
        }
        let mut statements = Vec::with_capacity(sections.len() + 3);
        statements.push(self.prepare(
            UPSERT_DOWNLOAD_OUTCOME_SQL,
            vec![
                BindValue::Int(report.novel_id),
                BindValue::Text(report.title.clone()),
                BindValue::Text(report.status.clone()),
                BindValue::Int(i64::try_from(report.total_sections).map_err(worker_error)?),
                BindValue::Int(i64::try_from(report.updated_count).map_err(worker_error)?),
                BindValue::Text(job_id.as_str().into()),
                BindValue::Text(execution_token.into()),
            ],
        )?);
        for section in sections {
            statements.push(self.prepare(
                UPSERT_SECTION_OUTCOME_SQL,
                vec![
                    BindValue::Int(report.novel_id),
                    BindValue::Text(section.index.to_owned()),
                    BindValue::Text(section.subtitle.to_owned()),
                    BindValue::Int(i64::try_from(section.position).map_err(worker_error)?),
                    BindValue::Int(i64::from(section.new_arrival)),
                    BindValue::Text(execution_token.into()),
                    BindValue::Text(job_id.as_str().into()),
                ],
            )?);
        }
        if let Some((done, total)) = progress {
            statements.push(self.prepare(
                SAVE_DOWNLOAD_PROGRESS_SQL,
                vec![
                    BindValue::Int(i64::try_from(done).map_err(worker_error)?),
                    BindValue::Int(i64::try_from(total).map_err(worker_error)?),
                    BindValue::Text(job_id.as_str().into()),
                    BindValue::Text(execution_token.into()),
                ],
            )?);
        }
        let now = self.now_rfc3339();
        statements.push(match checkpoint {
            Some(checkpoint) => {
                let value = serde_json::to_string(checkpoint).map_err(worker_error)?;
                self.prepare_core(narou_rs::application::worker_ledger::save_checkpoint(
                    &now, job_id.as_str(), execution_token, &value,
                ))?
            }
            None => self.prepare(
                TOUCH_DOWNLOAD_OUTCOME_SQL,
                vec![
                    BindValue::Text(now),
                    BindValue::Text(job_id.as_str().into()),
                    BindValue::Text(execution_token.into()),
                ],
            )?,
        });
        let results = self.db.batch(statements).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        if changed_rows(results.last().ok_or_else(|| worker_error("missing outcome ownership result"))?)? == 0 {
            return Err(worker_error(format!("download outcome ownership for job {job_id} is no longer valid")));
        }
        Ok(())
    }

    pub(crate) async fn save_download_progress(
        &self,
        job_id: &JobId,
        execution_token: &str,
        progress: &DownloadProgress,
        sections: &[SectionOutcome],
        checkpoint: &WorkerExecutionCheckpoint,
    ) -> Result<()> {
        self.save_download_state(
            job_id, execution_token, &progress.report,
            Some((progress.done, progress.report.total_sections)),
            sections, Some(checkpoint),
        ).await
    }

    /// Capture the actual scalar result before follow-up bookkeeping can fail.
    /// Completed-section receipts already contain the exact new-section list,
    /// including every earlier continuation; never replay that unbounded list.
    pub(crate) async fn record_download_result(
        &self,
        job_id: &JobId,
        execution_token: &str,
        result: &narou_rs::downloader::DownloadResult,
    ) -> Result<()> {
        let report = JobOutcomeReport {
            novel_id: result.id,
            title: result.title.clone(),
            status: update_status_str(&result.status).into(),
            new_sections: Vec::new(),
            total_sections: result.total_count as u64,
            updated_count: result.updated_count as u64,
        };
        let progress = matches!(result.status,
            narou_rs::downloader::UpdateStatus::Ok | narou_rs::downloader::UpdateStatus::None,
        ).then_some((report.total_sections, report.total_sections));
        self.save_download_state(job_id, execution_token, &report, progress, &[], None).await
    }
}

impl D1JobLedger {
    pub async fn set_acquisition_identity(&self, job_id: &JobId, normalized_target: &str, site_key: &str) -> Result<()> {
        if normalized_target.is_empty() || site_key.is_empty() {
            return Err(NarouError::Platform("acquisition identity must not be empty".into()));
        }
        self.prepare_core(acquisition_lanes::set_identity(
            &self.now_rfc3339(), job_id.as_str(), normalized_target, site_key,
        ))?.run().await.map_err(worker_error)?;
        Ok(())
    }

    pub async fn reclassify_acquisition(&self, envelope: &AcquisitionEnvelope, normalized_target: &str, site_key: &str) -> Result<()> {
        if normalized_target.is_empty() || site_key.is_empty() {
            return Err(NarouError::Platform("acquisition identity must not be empty".into()));
        }
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::reclassify(&self.now_rfc3339(), envelope, normalized_target, site_key))?,
            self.prepare_core(acquisition_lanes::release(envelope))?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)
    }

    pub async fn unresolved_acquisitions(&self, limit: usize) -> Result<Vec<QueuedJob>> {
        let statement = self.prepare(
            &format!("SELECT job_id,kind,target,options,status,attempts,last_error,created_at,updated_at,checkpoint_json,site_key,normalized_target,wait_reason \
                FROM worker_jobs WHERE kind IN ('download','update','author_check') \
                  AND status IN ('pending','retryable') AND (site_key IS NULL OR normalized_target IS NULL) \
                  AND NOT EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = worker_jobs.job_id) \
                ORDER BY created_at,job_id LIMIT {}", limit.min(ENQUEUE_CHUNK)),
            Vec::new(),
        )?;
        let rows: Vec<JobRow> = statement.all().await.map_err(worker_error)?.results().map_err(worker_error)?;
        rows.into_iter().map(|row| {
            let view = row.into_view()?.try_into_typed()?;
            Ok(QueuedJob { job_id: view.job_id, job: view.job })
        }).collect()
    }

    pub async fn settle_acquisition_resolution_error(&self, job_id: &JobId, status: JobLedgerStatus, reason: &str) -> Result<()> {
        if !matches!(status, JobLedgerStatus::Blocked | JobLedgerStatus::Permanent) {
            return Err(NarouError::Platform("invalid acquisition resolution outcome".into()));
        }
        self.prepare(
            "UPDATE worker_jobs SET status = ?1,last_error = ?2,updated_at = ?3,execution_token = NULL, \
             lease_until = NULL,checkpoint_json = NULL,admission_waiting = 0,wait_reason = NULL \
             WHERE job_id = ?4 AND status IN ('pending','retryable') \
               AND NOT EXISTS (SELECT 1 FROM worker_acquisition_lanes WHERE job_id = ?4)",
            vec![BindValue::Text(status_str(status).into()), BindValue::Text(reason.into()),
                BindValue::Text(self.now_rfc3339()), BindValue::Text(job_id.as_str().into())],
        )?.run().await.map_err(worker_error)?;
        Ok(())
    }

    pub async fn reserve_acquisition_lane(&self) -> Result<Option<LaneAssignment>> {
        let now = self.now_rfc3339();
        let token = Self::new_execution_token();
        let reserve = self.prepare_core(acquisition_lanes::reserve(&now, &self.lease_until_rfc3339(), &token))?;
        let mark = self.prepare_core(acquisition_lanes::mark_reserved(&now, &token))?;
        let select = self.prepare(
            "SELECT lane,job_id,site_key,dispatch_token,lease_until FROM worker_acquisition_lanes WHERE dispatch_token = ?",
            vec![BindValue::Text(token)],
        )?;
        let results = self.db.batch(vec![reserve, mark, select]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        results.get(2).ok_or_else(|| worker_error("missing lane reservation result"))?
            .results::<LaneAssignment>().map_err(worker_error).map(|rows| rows.into_iter().next())
    }

    pub async fn assignment(&self, job_id: &JobId) -> Result<Option<LaneAssignment>> {
        self.prepare(
            "SELECT lane,job_id,site_key,dispatch_token,lease_until FROM worker_acquisition_lanes WHERE job_id = ?",
            vec![BindValue::Text(job_id.as_str().into())],
        )?.first(None).await.map_err(worker_error)
    }

    pub async fn claim_acquisition(&self, envelope: &AcquisitionEnvelope) -> Result<JobClaim> {
        if !envelope.is_valid() { return Ok(JobClaim::AlreadyTerminal); }
        let Some(row) = self.select_row(envelope.job_id.as_str()).await? else {
            return Ok(JobClaim::Unknown);
        };
        if JobLedgerStatus::parse(&row.status)?.is_terminal() {
            return Ok(JobClaim::AlreadyTerminal);
        }
        let Some(assignment) = self.assignment(&envelope.job_id).await? else {
            return Ok(JobClaim::AlreadyTerminal);
        };
        let now = self.now_rfc3339();
        if assignment.lane != envelope.lane || assignment.dispatch_token != envelope.dispatch_token
            || assignment.lease_until.as_str() <= now.as_str()
        {
            return Ok(JobClaim::AlreadyTerminal);
        }
        if row.status == "running" { return Ok(JobClaim::AlreadyTerminal); }
        let target = row.normalized_target.as_deref().ok_or_else(|| worker_error("assigned acquisition has no target identity"))?;
        let site = row.site_key.as_deref().ok_or_else(|| worker_error("assigned acquisition has no site identity"))?;
        let lease = self.lease_until_rfc3339();
        let claim = self.prepare_core(acquisition_lanes::claim(&now, &lease, envelope, target, site))?;
        let renew = self.prepare_core(acquisition_lanes::renew_claim(&lease, envelope))?;
        let results = self.db.batch(vec![claim, renew]).await.map_err(worker_error)?;
        ensure_batch_success(&results)?;
        if changed_rows(results.first().ok_or_else(|| worker_error("missing assigned claim result"))?)? == 0 {
            return Ok(JobClaim::Busy);
        }
        let row = self.select_row(envelope.job_id.as_str()).await?
            .ok_or_else(|| worker_error("claimed acquisition disappeared"))?;
        Self::claimed_from_row(&row, envelope.dispatch_token.clone())
    }

    pub async fn release_acquisition_lane(&self, envelope: &AcquisitionEnvelope) -> Result<()> {
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::finish_job(&self.now_rfc3339(), envelope))?,
            self.prepare_core(acquisition_lanes::release(envelope))?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)
    }

    pub async fn recover_acquisition_lanes(&self) -> Result<()> {
        let now = self.now_rfc3339();
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::recover_jobs(&now))?,
            self.prepare_core(acquisition_lanes::recover_lanes(&now))?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)
    }

    pub async fn park_acquisition_capacity(&self, envelope: &AcquisitionEnvelope) -> Result<()> {
        let now = self.clock.now_utc();
        let retry_at = (now + TimeDelta::seconds(5)).to_rfc3339_opts(SecondsFormat::Nanos, true);
        let results = self.db.batch(vec![
            self.prepare_core(acquisition_lanes::park_capacity(
                &now.to_rfc3339_opts(SecondsFormat::Nanos, true), &retry_at, envelope,
            ))?,
            self.prepare_core(acquisition_lanes::release(envelope))?,
        ]).await.map_err(worker_error)?;
        ensure_batch_success(&results)
    }
}

impl JobQueue for D1JobLedger {
    fn enqueue<'a>(&'a self, job: JobPlan) -> PlatformFuture<'a, Result<QueuedJob>> {
        Box::pin(async move {
            // Shared with the batch path: dedupe lookup + bounded insert
            // retries. A single action never needs more than one outcome.
            self.enqueue_batch(std::slice::from_ref(&job))
                .await
                .map(|mut jobs| jobs.remove(0).queued)
        })
    }

    fn get<'a>(&'a self, job_id: &'a JobId) -> PlatformFuture<'a, Result<Option<QueuedJobView>>> {
        Box::pin(async move {
            let Some(row) = self.select_row(job_id.as_str()).await? else {
                return Ok(None);
            };
            // 実行経路は計画が必須: 未知の kind は従来どおりエラー
            // (閲覧専用の生 kind 表現は `get_view` を参照)。
            row.into_view()?.try_into_typed().map(Some)
        })
    }

    fn claim<'a>(&'a self, job_id: &'a JobId, normalized_target: &'a str, site_key: Option<&'a str>) -> PlatformFuture<'a, Result<JobClaim>> {
        Box::pin(async move {
            // Preserve the stored target for display, dedupe and checkpoint
            // identity. Only admission uses the YAML-resolved target.
            let Some(row) = self.select_row(job_id.as_str()).await? else {
                self.record_rejected(job_id.as_str(), "job id not found in ledger")
                    .await?;
                return Ok(JobClaim::Unknown);
            };
            let status = JobLedgerStatus::parse(&row.status)?;
            if status.is_terminal() {
                return Ok(JobClaim::AlreadyTerminal);
            }

            let now = self.now_rfc3339();
            if status == JobLedgerStatus::Running
                && self.finalize_stuck(job_id.as_str(), &now, u32::MAX, "execution recovery exhausted without checkpoint progress").await?
            {
                return Ok(JobClaim::AlreadyTerminal);
            }
            let execution_token = Self::new_execution_token();

            // Fresh claim: pending, or retryable whose backoff hold elapsed.
            // The same statement carries the per-novel exclusion, so two
            // envelopes targeting the same novel can never both flip to
            // `running` (native `job_conflicts_with_running` parity — here
            // lane-blind because every consumer runs jobs concurrently).
            if status != JobLedgerStatus::Running {
                let statement = self.prepare_core(acquisition_lanes::guard_reservations(narou_rs::application::worker_ledger::claim_fresh(
                    &now,
                    &self.lease_until_rfc3339(),
                    &execution_token,
                    job_id.as_str(),
                    normalized_target,
                    site_key,
                ), job_id.as_str(), normalized_target))?;
                if changed_rows(&statement.run().await.map_err(worker_error)?)? > 0 {
                    let row = self.select_row(job_id.as_str()).await?.ok_or_else(|| {
                        NarouError::Platform(format!("claimed job {job_id} disappeared"))
                    })?;
                    return Self::claimed_from_row(&row, execution_token);
                }
                return Ok(JobClaim::Busy);
            }

            // Reclaim: the row is running but its lease expired (crashed or
            // lost invocation). The same exclusion applies so a stale
            // redelivery cannot resurrect a novel that another executor is
            // actively working on.
            let statement = self.prepare_core(acquisition_lanes::guard_reservations(narou_rs::application::worker_ledger::claim_reclaim(
                &now,
                &self.lease_until_rfc3339(),
                &execution_token,
                job_id.as_str(),
                normalized_target,
                site_key,
            ), job_id.as_str(), normalized_target))?;
            if changed_rows(&statement.run().await.map_err(worker_error)?)? > 0 {
                let row = self.select_row(job_id.as_str()).await?.ok_or_else(|| {
                    NarouError::Platform(format!("reclaimed job {job_id} disappeared"))
                })?;
                Self::claimed_from_row(&row, execution_token)
            } else {
                Ok(JobClaim::Busy)
            }
        })
    }

    fn yield_for_continuation<'a>(
        &'a self,
        job_id: &'a JobId,
        execution_token: &'a str,
        checkpoint: &'a narou_rs::application::WorkerExecutionCheckpoint,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            let value = serde_json::to_string(checkpoint).map_err(|error| {
                NarouError::Platform(format!("execution checkpoint serialization: {error}"))
            })?;
            let statement = self.prepare_core(narou_rs::application::worker_ledger::yield_execution(
                &self.now_rfc3339(), job_id.as_str(), execution_token, &value,
            ))?;
            if changed_rows(&statement.run().await.map_err(worker_error)?)? == 0 {
                return Err(NarouError::Platform(format!(
                    "execution claim for job {job_id} is no longer valid"
                )));
            }
            Ok(())
        })
    }

    fn save_checkpoint<'a>(
        &'a self,
        job_id: &'a JobId,
        execution_token: &'a str,
        checkpoint: &'a narou_rs::application::WorkerExecutionCheckpoint,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            let value = serde_json::to_string(checkpoint).map_err(|error| {
                NarouError::Platform(format!("execution checkpoint serialization: {error}"))
            })?;
            // Keep the claim/lease and the durable high watermark. Replayed
            // boundaries must neither rewind the resume cursor nor renew retries.
            let statement = self.prepare_core(narou_rs::application::worker_ledger::save_checkpoint(
                &self.now_rfc3339(), job_id.as_str(), execution_token, &value,
            ))?;
            if changed_rows(&statement.run().await.map_err(worker_error)?)? == 0 {
                return Err(NarouError::Platform(format!("execution checkpoint ownership for job {job_id} is no longer valid")));
            }
            Ok(())
        })
    }

    fn record_attempt<'a>(
        &'a self,
        job_id: &'a JobId,
        execution_token: &'a str,
        error: &'a str,
        resume_after: Duration,
    ) -> PlatformFuture<'a, Result<u32>> {
        Box::pin(async move {
            // The attempt's queue backoff becomes the row's lease_until: a
            // `retryable` row stays unclaimable until it elapses, so an early
            // redelivery (same job id, ahead of schedule) must wait instead
            // of short-circuiting the backoff (native retry-count parity).
            // `Duration::ZERO` clears the hold (claimable immediately).
            let hold_until = if resume_after.is_zero() {
                BindValue::Null
            } else {
                BindValue::Text(
                    (self.clock.now_utc() + resume_after)
                        .to_rfc3339_opts(SecondsFormat::Nanos, true),
                )
            };
            let update = self.prepare(
                "UPDATE worker_jobs
                 SET attempts = attempts + 1, status = 'retryable', last_error = ?,
                     attempt_started = 0, updated_at = ?, lease_until = ?
                 WHERE job_id = ? AND status = 'running' AND execution_token = ?",
                vec![
                    BindValue::Text(error.to_string()),
                    BindValue::Text(self.now_rfc3339()),
                    hold_until,
                    BindValue::Text(job_id.as_str().to_string()),
                    BindValue::Text(execution_token.to_string()),
                ],
            )?;
            let select = self.prepare(
                "SELECT attempts FROM worker_jobs WHERE job_id = ?",
                vec![BindValue::Text(job_id.as_str().to_string())],
            )?;
            let results = self.db.batch(vec![update, select]).await.map_err(worker_error)?;
            ensure_batch_success(&results)?;
            if changed_rows(results.first().ok_or_else(|| {
                NarouError::Platform("D1 attempt update returned no result".to_string())
            })?)? == 0 {
                return Err(NarouError::Platform(format!(
                    "execution claim for job {job_id} is no longer valid"
                )));
            }
            let row: AttemptRow = results
                .get(1)
                .ok_or_else(|| NarouError::Platform("D1 attempt read returned no row".to_string()))?
                .results()
                .map_err(worker_error)?
                .into_iter()
                .next()
                .ok_or_else(|| NarouError::Platform("D1 attempt row missing".to_string()))?;
            u32::try_from(row.attempts).map_err(|_| {
                NarouError::Platform("D1 attempt count overflow".to_string())
            })
        })
    }

    fn mark_terminal<'a>(
        &'a self,
        job_id: &'a JobId,
        execution_token: &'a str,
        status: JobLedgerStatus,
        error: Option<&'a str>,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if !status.is_terminal() {
                return Err(NarouError::Platform(format!(
                    "cannot mark job {job_id} terminal with non-terminal status {status:?}"
                )));
            }
            let (sql, values) = match error {
                Some(error) => (
                    "UPDATE worker_jobs
                     SET status = ?, last_error = ?, updated_at = ?,
                         lease_until = NULL, execution_token = NULL,
                         checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END
                     WHERE job_id = ? AND status IN ('running', 'retryable') AND execution_token = ?",
                    vec![
                        BindValue::Text(status_str(status).to_string()),
                        BindValue::Text(error.to_string()),
                        BindValue::Text(self.now_rfc3339()),
                        BindValue::Text(job_id.as_str().to_string()),
                        BindValue::Text(execution_token.to_string()),
                    ],
                ),
                None => (
                    "UPDATE worker_jobs
                     SET status = ?, last_error = NULL, updated_at = ?,
                         lease_until = NULL, execution_token = NULL,
                         checkpoint_json = CASE WHEN json_extract(checkpoint_json, '$.creation_reservation') IS NOT NULL THEN checkpoint_json ELSE NULL END
                     WHERE job_id = ? AND status IN ('running', 'retryable') AND execution_token = ?",
                    vec![
                        BindValue::Text(status_str(status).to_string()),
                        BindValue::Text(self.now_rfc3339()),
                        BindValue::Text(job_id.as_str().to_string()),
                        BindValue::Text(execution_token.to_string()),
                    ],
                ),
            };
            let statement = self.prepare(sql, values)?;
            let result = statement.run().await.map_err(worker_error)?;
            if changed_rows(&result)? == 0 {
                return Err(NarouError::Platform(format!(
                    "execution claim for job {job_id} is no longer valid"
                )));
            }
            Ok(())
        })
    }
}

/// D1-backed auto-update planner checkpoint (`app_state` row).
#[derive(Debug, Clone)]
pub struct D1SchedulerCheckpoint {
    db: DbHandle,
    key: &'static str,
}

impl D1SchedulerCheckpoint {
    const SCOPE: &'static str = "scheduler";
    pub fn new(db: DbHandle) -> Self {
        Self { db, key: "auto_update" }
    }

    pub fn body_repair(db: DbHandle) -> Self {
        Self { db, key: "body_repair" }
    }

    fn prepare(&self, sql: &str, values: Vec<BindValue>) -> Result<D1PreparedStatement> {

        bind_statement(self.db.prepare(sql), values)
    }
    fn generation_bind(generation: u64) -> Result<BindValue> {
        i64::try_from(generation)
            .map(BindValue::Int)
            .map_err(|_| {
                NarouError::Platform(format!(
                    "scheduler generation {generation} exceeds D1 INTEGER range"
                ))
            })
    }

    /// Load the stored checkpoint, or the default when no run ever happened.
    pub async fn load(&self) -> Result<SchedulerCheckpoint> {
        let statement = self.prepare(
            "SELECT value_yaml, value_json FROM app_state WHERE scope = ? AND key = ?",
            vec![
                BindValue::Text(Self::SCOPE.to_string()),
                BindValue::Text(self.key.to_string()),
            ],
        )?;
        let row = statement.first::<CheckpointRow>(None).await.map_err(worker_error)?;
        let Some(row) = row else {
            return Ok(SchedulerCheckpoint::default());
        };
        if let Some(value) = row.value_yaml.as_deref()
            && let Ok(checkpoint) = serde_yaml::from_str(value)
        {
            return Ok(checkpoint);
        }
        if let Some(value) = row.value_json.as_deref() {
            return serde_json::from_str(value).map_err(|error| {
                NarouError::Platform(format!("scheduler checkpoint is corrupt: {error}"))
            });
        }
        Err(NarouError::Platform(
            "scheduler checkpoint has no YAML or JSON value".to_string(),
        ))
    }



    /// Persist a claimed checkpoint only while the planner still owns its
    /// generation and token. A stale cron cannot overwrite a reclaimed run.
    async fn persist_claim(
        &self,
        current: &SchedulerCheckpoint,
        next: &SchedulerCheckpoint,
        now: &str,
        running_claim: bool,
    ) -> Result<bool> {
        let value_json = serde_json::to_string(next).map_err(|error| {
            NarouError::Platform(format!("scheduler checkpoint serialization: {error}"))
        })?;
        let value_yaml = serde_yaml::to_string(next).map_err(|error| {
            NarouError::Platform(format!("scheduler checkpoint YAML serialization: {error}"))
        })?;
        let _next_generation = Self::generation_bind(next.generation)?;
        let condition = if running_claim {
            "AND json_extract(app_state.value_json, '$.state') = 'running'
             AND (json_extract(app_state.value_json, '$.planner_lease_until') IS NULL
                  OR json_extract(app_state.value_json, '$.planner_lease_until') <= ?)"
        } else {
            "AND json_extract(app_state.value_json, '$.state') = 'done'"
        };
        let mut values = vec![
            BindValue::Text(Self::SCOPE.to_string()),
            BindValue::Text(self.key.to_string()),
            BindValue::Text(value_yaml),
            BindValue::Text(value_json),
            Self::generation_bind(current.generation)?,
        ];
        if running_claim {
            values.push(BindValue::Text(now.to_string()));
        }
        let statement = self.prepare(
            &format!(
                "INSERT INTO app_state (scope, key, value_yaml, value_json)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT (scope, key) DO UPDATE SET
                   value_yaml = excluded.value_yaml, value_json = excluded.value_json
                 WHERE CAST(json_extract(app_state.value_json, '$.generation') AS INTEGER) = ?
                   {condition}"
            ),
            values,
        )?;
        Ok(changed_rows(&statement.run().await.map_err(worker_error)?)? > 0)
    }

    fn planner_lease_until(now: &str) -> Result<String> {
        let now = DateTime::parse_from_rfc3339(now).map_err(|error| {
            NarouError::Platform(format!("invalid planner timestamp {now:?}: {error}"))
        })?;
        Ok((now + TimeDelta::minutes(2)).to_rfc3339_opts(SecondsFormat::Nanos, true))
    }

    fn new_planner_token() -> String {
        let now = js_sys::Date::now() as u64;
        let random = (js_sys::Math::random() * 18_446_744_073_709_551_616.0) as u64;
        format!("p{now:016x}{random:016x}")
    }

    /// Claim the existing running generation for this probe, preserving its
    /// cursor. An active lease is a normal skip, not a new generation.
    pub async fn claim_running_probe(&self, now: &str) -> Result<CheckpointClaim> {
        let current = self.load().await?;
        if current.state != narou_rs::application::CheckpointState::Running {
            return Ok(CheckpointClaim::Duplicate);
        }
        let token = Self::new_planner_token();
        let lease_until = Self::planner_lease_until(now)?;
        let next = match current.begin_with_lease(
            current.generation,
            now,
            token,
            lease_until,
        ) {
            CheckpointClaim::Busy => return Ok(CheckpointClaim::Busy),
            CheckpointClaim::Duplicate => return Ok(CheckpointClaim::Duplicate),
            CheckpointClaim::Claimed(next) => next,
        };
        if self.persist_claim(&current, &next, now, true).await? {
            Ok(CheckpointClaim::Claimed(next))
        } else {
            Ok(CheckpointClaim::Busy)
        }
    }

    /// Atomically start one new logical generation from a completed
    /// checkpoint. `expected_generation` is bound as an integer in D1.
    pub async fn claim_new_generation(
        &self,
        expected_generation: u64,
        generation: u64,
        now: &str,
    ) -> Result<CheckpointClaim> {
        let current = self.load().await?;
        if current.state != narou_rs::application::CheckpointState::Done
            || current.generation != expected_generation
        {
            return Ok(CheckpointClaim::Busy);
        }
        let next = match current.begin_with_lease(
            generation,
            now,
            Self::new_planner_token(),
            Self::planner_lease_until(now)?,
        ) {
            CheckpointClaim::Busy => return Ok(CheckpointClaim::Busy),
            CheckpointClaim::Duplicate => return Ok(CheckpointClaim::Duplicate),
            CheckpointClaim::Claimed(next) => next,
        };
        if self.persist_claim(&current, &next, now, false).await? {
            Ok(CheckpointClaim::Claimed(next))
        } else {
            Ok(CheckpointClaim::Busy)
        }
    }

    /// Save a page transition or finish only while `planner_token` still owns
    /// the generation. This is the write-side half of the planner lease.
    pub async fn save_owned(
        &self,
        checkpoint: &SchedulerCheckpoint,
        planner_token: &str,
    ) -> Result<()> {
        let value_json = serde_json::to_string(checkpoint).map_err(|error| {
            NarouError::Platform(format!("scheduler checkpoint JSON serialization: {error}"))
        })?;
        let value_yaml = serde_yaml::to_string(checkpoint).map_err(|error| {
            NarouError::Platform(format!("scheduler checkpoint YAML serialization: {error}"))
        })?;
        let generation = Self::generation_bind(checkpoint.generation)?;
        let statement = self.prepare(
            "UPDATE app_state SET value_yaml = ?, value_json = ?
             WHERE scope = ? AND key = ?
               AND CAST(json_extract(value_json, '$.generation') AS INTEGER) = ?
               AND json_extract(value_json, '$.planner_token') = ?",
            vec![
                BindValue::Text(value_yaml),
                BindValue::Text(value_json),
                BindValue::Text(Self::SCOPE.to_string()),
                BindValue::Text(self.key.to_string()),
                generation,
                BindValue::Text(planner_token.to_string()),
            ],
        )?;
        if changed_rows(&statement.run().await.map_err(worker_error)?)? == 0 {
            return Err(NarouError::Platform(
                "scheduler planner lease is no longer valid".to_string(),
            ));
        }
        Ok(())
    }

}

// Row types and helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct JobRow {
    job_id: String,
    kind: String,
    target: String,
    options: String,
    status: String,
    attempts: i64,
    last_error: Option<String>,
    created_at: String,
    updated_at: String,
    checkpoint_json: Option<String>,
    /// Only the batch dedupe lookup selects this column; per-id reads leave
    /// it unset.
    #[serde(default)]
    dedupe_key: Option<String>,
    #[serde(default)]
    site_key: Option<String>,
    #[serde(default)]
    normalized_target: Option<String>,
    #[serde(default)]
    wait_reason: Option<String>,
}

impl JobRow {
    /// Row → [`JobView`]. Everything except `kind` must parse (a corrupt
    /// target / options / status / timestamp is still an error), but an
    /// unparsable `kind` is carried through as the raw string: rows written
    /// by [`D1JobLedger::record_rejected`] use `kind='unknown'`, which has
    /// no [`JobKind`] counterpart.
    fn into_view(self) -> Result<JobView> {
        let kind = match JobKind::parse(&self.kind) {
            Some(kind) => JobKindView::Known(kind),
            None => JobKindView::Unparsed(self.kind),
        };
        let target = JobTarget::parse(&self.target).ok_or_else(|| {
            NarouError::Platform(format!("unknown job target in ledger: {:?}", self.target))
        })?;
        let options: Vec<String> = serde_json::from_str(&self.options).map_err(|error| {
            NarouError::Platform(format!("job options in ledger are corrupt: {error}"))
        })?;
        let status = JobLedgerStatus::parse(&self.status)?;
        let attempts = u32::try_from(self.attempts).map_err(|_| {
            NarouError::Platform("job attempt count overflow".to_string())
        })?;
        let created_at = parse_rfc3339(&self.created_at)?;
        let updated_at = parse_rfc3339(&self.updated_at)?;
        Ok(JobView {
            job_id: JobId(self.job_id),
            job: JobPlanView {
                kind,
                target,
                options,
            },
            status,
            attempts,
            last_error: self.last_error,
            created_at,
            updated_at,
            site_key: self.site_key,
            normalized_target: self.normalized_target,
            waiting_reason: self.wait_reason,
            acquisition_lane: None,
        })
    }
}

/// One ledger row as `GET /api/jobs/:id` renders it.
///
/// The JSON is field-for-field identical to [`QueuedJobView`]; the only
/// difference is `job.kind`, which keeps the raw ledger string when the row
/// carries a kind [`JobKind::parse`] rejects (e.g. the `kind='unknown'`
/// poison rows written by [`D1JobLedger::record_rejected`]) — the row stays
/// viewable (status / attempts / last_error) instead of failing the read.
#[derive(Debug, Clone, serde::Serialize)]
pub struct JobView {
    pub job_id: JobId,
    pub job: JobPlanView,
    pub status: JobLedgerStatus,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquisition_lane: Option<u8>,
}

/// [`JobPlan`] with the raw-kind escape hatch (see [`JobView`]).
#[derive(Debug, Clone, serde::Serialize)]
pub struct JobPlanView {
    pub kind: JobKindView,
    pub target: JobTarget,
    pub options: Vec<String>,
}

/// A row's kind: parsed for canonical ledger values, the raw string for
/// values that have no [`JobKind`] (`kind='unknown'` poison rows).
#[derive(Debug, Clone)]
pub enum JobKindView {
    Known(JobKind),
    Unparsed(String),
}

impl serde::Serialize for JobKindView {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Known(kind) => kind.serialize(serializer),
            Self::Unparsed(raw) => serializer.serialize_str(raw),
        }
    }
}

impl JobView {
    /// The typed view [`JobQueue::get`] hands to execution planning: an
    /// unknown kind can never be planned, so it keeps the original error
    /// (only the HTTP read path in [`D1JobLedger::get_view`] shows it).
    fn try_into_typed(self) -> Result<QueuedJobView> {
        let kind = match self.job.kind {
            JobKindView::Known(kind) => kind,
            JobKindView::Unparsed(raw) => {
                return Err(NarouError::Platform(format!(
                    "unknown job kind in ledger: {raw:?}"
                )));
            }
        };
        Ok(QueuedJobView {
            job_id: self.job_id,
            job: JobPlan {
                kind,
                target: self.job.target,
                options: self.job.options,
            },
            status: self.status,
            attempts: self.attempts,
            last_error: self.last_error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

#[derive(Debug, Deserialize)]
struct AttemptRow {
    attempts: i64,
}

#[derive(Debug, Deserialize)]
struct JobIdRow {
    job_id: String,
}

#[derive(Debug, Deserialize)]
pub struct QueuedJobRoute {
    pub job_id: String,
    pub kind: String,
}

/// One stuck active row selected by
/// [`narou_rs::application::worker_ledger::select_stuck`] for the cron
/// reaper. `attempts` is the ledger attempt counter (a `retryable` row
/// with `attempts > max_retries` has spent its retry budget).
#[derive(Debug, Deserialize)]
pub struct StuckJob {
    pub job_id: String,
    pub recovery_attempts: i64,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CheckpointRow {
    value_yaml: Option<String>,
    value_json: Option<String>,
}

fn parse_rfc3339(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| NarouError::Platform(format!("invalid timestamp in ledger: {error}")))
}

fn status_str(status: JobLedgerStatus) -> &'static str {
    match status {
        JobLedgerStatus::Pending => "pending",
        JobLedgerStatus::Running => "running",
        JobLedgerStatus::Succeeded => "succeeded",
        JobLedgerStatus::Partial => "partial",
        JobLedgerStatus::Retryable => "retryable",
        JobLedgerStatus::Blocked => "blocked",
        JobLedgerStatus::Permanent => "permanent",
    }
}

#[derive(Debug, Clone)]
enum BindValue {
    Text(String),
    Int(i64),
    Null,
}

fn bind_statement(
    statement: D1PreparedStatement,
    values: Vec<BindValue>,
) -> Result<D1PreparedStatement> {
    let values: Vec<JsValue> = values
        .into_iter()
        .map(|value| match value {
            BindValue::Text(value) => JsValue::from_str(&value),
            BindValue::Int(value) => JsValue::from_f64(value as f64),
            BindValue::Null => JsValue::NULL,
        })
        .collect();
    statement.bind(&values).map_err(worker_error)
}

fn worker_error(error: impl std::fmt::Display) -> NarouError {
    NarouError::Platform(format!("Worker storage error: {error}"))
}

/// Number of rows changed by a `run()`; `None` means "no meta" (treat as 0).
fn changed_rows(result: &D1Result) -> Result<usize> {
    if !result.success() {
        return Err(NarouError::Platform(
            result
                .error()
                .unwrap_or_else(|| "D1 statement failed".to_string()),
        ));
    }
    Ok(result
        .meta()
        .map_err(worker_error)?
        .and_then(|meta| meta.changes)
        .unwrap_or(0))
}

fn ensure_batch_success(results: &[D1Result]) -> Result<()> {
    for result in results {
        if !result.success() {
            return Err(NarouError::Platform(
                result.error().unwrap_or_else(|| "D1 batch statement failed".to_string()),
            ));
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::{D1JobLedger, JobRow};
    use narou_rs::application::{
        ExecutionPhase, JobId, WorkerExecutionCheckpoint,
    };
    use narou_rs::platform::NovelId;

    #[test]
    fn job_row_checkpoint_round_trips_from_d1_shape() {
        let checkpoint = WorkerExecutionCheckpoint::planned(
            JobId("job-1".into()),
            Some(NovelId(42)),
        )
        .advance(ExecutionPhase::Fetching, Some(3));
        let row_json = serde_json::json!({
            "job_id": "job-1",
            "kind": "update",
            "target": "42",
            "options": "[]",
            "status": "pending",
            "attempts": 0,
            "last_error": null,
            "created_at": "2026-08-10T00:00:00Z",
            "updated_at": "2026-08-10T00:00:00Z",
            "lease_until": null,
            "execution_token": null,
            "checkpoint_json": serde_json::to_string(&checkpoint).unwrap(),
        });
        let row: JobRow = serde_json::from_value(row_json).unwrap();
        assert_eq!(
            D1JobLedger::checkpoint_from_row(&row).unwrap(),
            Some(checkpoint)
        );
    }
}
