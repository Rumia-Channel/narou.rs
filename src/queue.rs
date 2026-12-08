use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use tokio::sync::Notify;

use crate::db::inventory::{atomic_write, ensure_yaml_size_limit};
use crate::error::{NarouError, Result};

const MAX_PENDING_JOBS: usize = 10_000;
const MAX_JOB_TARGET_CHARS: usize = 16 * 1024;
pub const WEBUI_MESSAGE_TYPE_META_KEY: &str = "webui_message_type";
pub const WEBUI_MESSAGE_TEXT_META_KEY: &str = "webui_message_text";
pub const WEBUI_UPDATE_START_MESSAGE_TYPE: &str = "update_start";
/// Terminal metadata key holding the JSON array of per-novel completion
/// outcomes (`application::job_status::JobOutcomeReport`). Written by the web
/// queue worker from the child process's `job.outcome` events.
pub const JOB_OUTCOME_META_KEY: &str = "job_outcome_v1";
/// Terminal metadata key holding the failure detail string the queue worker
/// summarized from the child process output.
pub const JOB_ERROR_DETAIL_META_KEY: &str = "job_error_detail";
pub const JOB_UPDATED_AT_META_KEY: &str = "job_updated_at";

/// Status view of one queue entry for the external API job endpoint.
#[derive(Debug, Clone)]
pub struct QueueJobView {
    pub job: QueueJob,
    /// Which bucket the job currently sits in: `pending` / `running` /
    /// `completed` / `partial` / `failed` / `cancelled`.
    pub state: &'static str,
    pub meta: Mapping,
    pub started_at: Option<String>,
}

impl QueueJobView {
    fn from_stored(stored: &StoredQueueJob, state: &'static str) -> Self {
        Self {
            job: stored.job.clone(),
            state,
            meta: stored.legacy.meta.clone(),
            started_at: match stored.legacy.started_at.as_ref() {
                Some(Value::String(value)) => Some(value.clone()),
                _ => None,
            },
        }
    }
}

/// Outcome of [`PersistentQueue::push_with_legacy_ex`]: the job id and
/// whether it was freshly enqueued (`true`) or an already-active duplicate
/// was returned (`false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushOutcome {
    pub job_id: String,
    pub created: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueJob {
    pub id: String,
    pub job_type: JobType,
    pub target: String,
    pub created_at: i64,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub max_retries: u32,
    /// Earliest Unix timestamp (seconds) at which the job may be popped.
    /// `None` or a past timestamp means the job is immediately runnable.
    /// Used to implement exponential backoff between retries without sleeping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobType {
    Download,
    Update,
    AutoUpdate,
    Convert,
    Send,
    Backup,
    Mail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueLane {
    Default,
    Secondary,
}

impl JobType {
    pub fn lane(self) -> QueueLane {
        match self {
            JobType::Download | JobType::Update | JobType::AutoUpdate => QueueLane::Default,
            JobType::Convert | JobType::Send | JobType::Backup | JobType::Mail => {
                QueueLane::Secondary
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueueState {
    pub jobs: VecDeque<QueueJob>,
    pub completed: Vec<String>,
    pub partial: Vec<String>,
    pub failed: Vec<String>,
    pub cancelled: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct QueueExecutionSpec {
    pub cmd: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub meta: Mapping,
}

#[derive(Debug, Deserialize)]
struct QueueStateFile {
    #[serde(default)]
    jobs: VecDeque<QueueJob>,
    #[serde(default)]
    completed: Vec<StoredQueueJob>,
    #[serde(default)]
    partial: Vec<StoredQueueJob>,
    #[serde(default)]
    failed: Vec<StoredQueueJob>,
    #[serde(default)]
    cancelled: Vec<StoredQueueJob>,
    #[serde(default, rename = "deferred_pending")]
    deferred_pending_flag: bool,
    #[serde(default)]
    pending: Vec<LegacyQueueTask>,
    #[serde(default)]
    running: Vec<LegacyQueueTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegacyQueueFile {
    pending: Vec<LegacyQueueTask>,
    running: Vec<LegacyQueueTask>,
    completed: Vec<StoredQueueJob>,
    partial: Vec<StoredQueueJob>,
    failed: Vec<StoredQueueJob>,
    cancelled: Vec<StoredQueueJob>,
    #[serde(rename = "deferred_pending")]
    deferred_pending_flag: bool,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegacyQueueTask {
    id: String,
    cmd: String,
    #[serde(default)]
    args: Vec<Value>,
    #[serde(default)]
    meta: Mapping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredQueueJob {
    job: QueueJob,
    legacy: LegacyQueueTask,
}

impl StoredQueueJob {
    fn mark_pending(&mut self) {
        self.legacy.status = Some("pending".to_string());
        self.legacy.started_at = None;
    }

    fn mark_running(&mut self) {
        self.legacy.status = Some("running".to_string());
        if self.legacy.started_at.is_none() {
            self.legacy.started_at = Some(Value::String(now_rfc3339()));
        }
    }

    fn execution_spec(&self) -> QueueExecutionSpec {
        QueueExecutionSpec {
            cmd: self.legacy.cmd.clone(),
            args: flatten_values(&self.legacy.args),
            meta: self.legacy.meta.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PersistentQueueState {
    active_pending: VecDeque<StoredQueueJob>,
    deferred_pending: VecDeque<StoredQueueJob>,
    active_running: Vec<StoredQueueJob>,
    deferred_running: Vec<StoredQueueJob>,
    completed: Vec<StoredQueueJob>,
    partial: Vec<StoredQueueJob>,
    failed: Vec<StoredQueueJob>,
    cancelled: Vec<StoredQueueJob>,
    deferred_pending_flag: bool,
}

#[derive(Debug)]
pub struct PersistentQueue {
    path: PathBuf,
    state: Mutex<PersistentQueueState>,
    // Serialize snapshot publication; status readers must not observe a
    // terminal transition before the corresponding durable save finishes.
    persistence_lock: Mutex<()>,
    change_notify: Notify,
}

impl PersistentQueue {
    pub fn new(path: &Path) -> Result<Self> {
        let mut queue = Self {
            path: path.to_path_buf(),
            state: Mutex::new(PersistentQueueState::default()),
            persistence_lock: Mutex::new(()),
            change_notify: Notify::new(),
        };
        queue.load()?;
        Ok(queue)
    }

    pub fn with_default() -> Result<Self> {
        let path = find_narou_root()?.join(".narou").join("queue.yaml");
        Self::new(&path)
    }


    /// P2: when the queue file lives in the active library root and the
    /// SQLite state backend owns that root, persist the serialized payload
    /// through `app_state('inv','queue')` instead of the file.
    fn sqlite_state(&self) -> Option<crate::native::sqlite::state::StateDb> {
        #[cfg(feature = "native-runtime")]
        {
            if crate::native::sqlite::state::legacy_yaml_active() {
                return None;
            }
            let dir = self.path.parent()?;
            crate::native::sqlite::state::active_for(dir)
        }
        #[cfg(not(feature = "native-runtime"))]
        {
            None
        }
    }

    fn read_payload(&self) -> Result<Option<String>> {
        if let Some(state) = self.sqlite_state() {
            return state.get_raw("inv", "queue");
        }
        if self.path.exists() {
            ensure_yaml_size_limit(&self.path)?;
            Ok(Some(fs::read_to_string(&self.path)?))
        } else {
            Ok(None)
        }
    }

    fn load(&mut self) -> Result<()> {
        if let Some(content) = self.read_payload()? {
            let state = load_queue_state(&content)?;
            validate_queue_state(&state)?;
            *self.state.lock() = state;
        }
        Ok(())
    }

    fn merge_external_pending_jobs(&self) -> Result<()> {
        let Some(content) = self.read_payload()? else {
            return Ok(());
        };
        let disk_state = load_queue_state(&content)?;
        validate_queue_state(&disk_state)?;
        let mut state = self.state.lock();
        for job in disk_state.deferred_pending.into_iter().chain(disk_state.active_pending) {
            if !state_contains_job(&state, &job.job.id) {
                state.active_pending.push_back(job);
            }
        }
        Ok(())
    }

    /// Replace the whole in-memory state with the persisted snapshot.
    ///
    /// Observer processes only: a process that merely watches the queue from
    /// the outside (the stdio MCP server reading another `narou web`
    /// instance's queue) has no in-flight mutations of its own, so reloading
    /// is always safe and is the only way to see transitions performed by
    /// other processes. An owner process (the web server) must never call
    /// this — it can drop in-memory changes whose save has not completed.
    pub fn reload_from_disk(&self) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        let content = self.read_payload()?;
        let mut state = self.state.lock();
        match content {
            Some(content) => {
                let loaded = load_queue_state(&content)?;
                validate_queue_state(&loaded)?;
                *state = loaded;
            }
            None => {
                // ファイル/行が無ければ空の状態とみなす (外部で queue が
                // 消えた場合に古い表示を残さない)。
                *state = PersistentQueueState::default();
            }
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        self.save_locked()
    }

    /// Caller holds `persistence_lock` from mutation through publication.
    fn save_locked(&self) -> Result<()> {
        let content =
            crate::db::inventory::serialize_yaml_content(&queue_state_to_legacy_file(&self.state.lock()))?;
        if (content.len() as u64) > crate::db::inventory::MAX_YAML_SIZE_BYTES {
            return Err(NarouError::Database(format!(
                "queue state exceeds maximum supported size ({} bytes)",
                crate::db::inventory::MAX_YAML_SIZE_BYTES
            )));
        }
        if let Some(state) = self.sqlite_state() {
            state.set_raw("inv", "queue", &content)?;
        } else {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            atomic_write(&self.path, &content)?;
        }
        self.notify_changed();
        Ok(())
    }

    pub async fn wait_for_change(&self) {
        self.change_notify.notified().await;
    }

    fn notify_changed(&self) {
        self.change_notify.notify_waiters();
        self.change_notify.notify_one();
    }

    /// Returns true if at least one active pending job is currently runnable
    /// (its `available_at` is `None` or at or before "now"). `lane` is a
    /// hint used by `pop`; pass `Default` to inspect any lane.
    fn has_runnable_pending(&self, lane: QueueLane) -> bool {
        self.has_runnable_pending_for_lane(lane)
    }

    fn has_runnable_pending_for_lane(&self, lane: QueueLane) -> bool {
        let state = self.state.lock();
        let now = chrono::Utc::now().timestamp();
        state
            .active_pending
            .iter()
            .any(|job| {
                job.job.job_type.lane() == lane
                    && job.job.available_at.is_none_or(|at| at <= now)
            })
    }

    pub fn flush(&self) -> Result<()> {
        self.save()
    }

    pub fn push(&self, job_type: JobType, target: &str) -> Result<String> {
        self.push_internal(job_type, target, None).map(|outcome| outcome.job_id)
    }

    pub fn push_with_legacy(
        &self,
        job_type: JobType,
        target: &str,
        legacy_cmd: &str,
        legacy_args: Vec<Value>,
        meta: Mapping,
    ) -> Result<String> {
        self.push_internal(
            job_type,
            target,
            Some((legacy_cmd.to_string(), legacy_args, meta)),
        ).map(|outcome| outcome.job_id)
    }

    fn push_internal(
        &self,
        job_type: JobType,
        target: &str,
        legacy_override: Option<(String, Vec<Value>, Mapping)>,
    ) -> Result<PushOutcome> {
        validate_job_target(target)?;
        self.merge_external_pending_jobs()?;
        let id = generate_job_id(job_type, target);
        {
            let mut state = self.state.lock();
            if let Some(existing_id) =
                find_active_job_id(&state, job_type, target, legacy_override.as_ref())
            {
                return Ok(PushOutcome { job_id: existing_id, created: false });
            }
            ensure_queue_capacity(total_pending_len(&state), 1)?;
            let created_at = chrono::Utc::now().timestamp();
            state.active_pending.push_back(build_stored_job(
                id.clone(),
                job_type,
                target.to_string(),
                created_at,
                legacy_override,
            ));
        }
        self.clear_backup_completion_sentinel(&id);
        self.save()?;
        Ok(PushOutcome { job_id: id, created: true })
    }

    /// `push_with_legacy` plus duplicate detection: reports whether the job
    /// was freshly enqueued or an identical active job already existed.
    /// Used by the external API v2 job creation endpoint so clients can tell
    /// `queued` apart from `already_active` without a second lookup.
    pub fn push_with_legacy_ex(
        &self,
        job_type: JobType,
        target: &str,
        legacy_cmd: &str,
        legacy_args: Vec<Value>,
        meta: Mapping,
    ) -> Result<PushOutcome> {
        self.push_internal(job_type, target, Some((legacy_cmd.to_string(), legacy_args, meta)))
    }

    pub fn push_batch(&self, jobs: &[(JobType, String)]) -> Result<Vec<String>> {
        for (_, target) in jobs {
            validate_job_target(target)?;
        }
        self.merge_external_pending_jobs()?;
        let mut ids = Vec::new();
        let mut state = self.state.lock();
        ensure_queue_capacity(total_pending_len(&state), jobs.len())?;
        for (job_type, target) in jobs {
            if let Some(existing_id) = find_active_job_id(&state, *job_type, target, None) {
                ids.push(existing_id);
                continue;
            }
            let id = generate_job_id(*job_type, target);
            let created_at = chrono::Utc::now().timestamp();
            state.active_pending.push_back(build_stored_job(
                id.clone(),
                *job_type,
                target.clone(),
                created_at,
                None,
            ));
            ids.push(id);
        }
        drop(state);
        for id in &ids {
            self.clear_backup_completion_sentinel(id);
        }
        self.save()?;
        Ok(ids)
    }

    pub fn pop(&self) -> Option<QueueJob> {
        if !self.has_runnable_pending(QueueLane::Default) {
            let _ = self.merge_external_pending_jobs();
        }
        let job = {
            let mut state = self.state.lock();
            let now = chrono::Utc::now().timestamp();
            let index = state
                .active_pending
                .iter()
                .position(|job| job.job.available_at.is_none_or(|at| at <= now))?;
            let mut stored = state.active_pending.remove(index)?;
            stored.mark_running();
            let job = stored.job.clone();
            state.active_running.retain(|running| running.job.id != job.id);
            state.active_running.push(stored);
            job
        };
        let _ = self.save();
        Some(job)
    }

    pub fn pop_for_lane(&self, lane: QueueLane) -> Option<QueueJob> {
        self.pop_for_lane_excluding(lane, |_| false)
    }

    pub fn pop_for_lane_excluding<F>(&self, lane: QueueLane, is_blocked: F) -> Option<QueueJob>
    where
        F: Fn(&QueueJob) -> bool,
    {
        if !self.has_runnable_pending_for_lane(lane) {
            let _ = self.merge_external_pending_jobs();
        }
        let job = {
            let mut state = self.state.lock();
            let now = chrono::Utc::now().timestamp();
            let index = state
                .active_pending
                .iter()
                .position(|job| {
                    job.job.job_type.lane() == lane
                        && !is_blocked(&job.job)
                        && job.job.available_at.is_none_or(|at| at <= now)
                })?;
            let mut stored = state.active_pending.remove(index)?;
            stored.mark_running();
            let job = stored.job.clone();
            state.active_running.retain(|running| running.job.id != job.id);
            state.active_running.push(stored);
            job
        };
        let _ = self.save();
        Some(job)
    }

    pub fn complete(&self, job_id: &str) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        self.merge_external_pending_jobs()?;
        {
            let mut state = self.state.lock();
            if let Some(job) = take_running_job(&mut state, job_id) {
                self.mark_backup_completion_sentinel(&job)?;
                push_history_entry(&mut state.completed, job);
            }
        }
        self.save_locked()
    }

    pub fn fail(&self, job_id: &str) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        self.merge_external_pending_jobs()?;
        {
            let mut state = self.state.lock();
            if let Some(job) = take_running_job(&mut state, job_id) {
                push_history_entry(&mut state.failed, job);
            }
        }
        self.save_locked()
    }

    pub fn partial(&self, job_id: &str) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        self.merge_external_pending_jobs()?;
        {
            let mut state = self.state.lock();
            if let Some(job) = take_running_job(&mut state, job_id) {
                push_history_entry(&mut state.partial, job);
            }
        }
        self.save_locked()
    }

    pub fn cancel(&self, job_id: &str) -> Result<()> {
        let _publication = self.persistence_lock.lock();
        self.merge_external_pending_jobs()?;
        {
            let mut state = self.state.lock();
            if let Some(job) = take_running_job(&mut state, job_id) {
                push_history_entry(&mut state.cancelled, job);
            }
        }
        self.save_locked()
    }

    pub fn cancel_pending_in_lane(&self, lane: QueueLane) -> Result<Vec<String>> {
        let _publication = self.persistence_lock.lock();
        let cancelled = {
            let mut state = self.state.lock();
            let mut cancelled = Vec::new();
            let mut active_pending = std::mem::take(&mut state.active_pending);
            let mut deferred_pending = std::mem::take(&mut state.deferred_pending);
            cancel_pending_jobs_for_lane(&mut active_pending, lane, &mut state.cancelled, &mut cancelled);
            cancel_pending_jobs_for_lane(
                &mut deferred_pending,
                lane,
                &mut state.cancelled,
                &mut cancelled,
            );
            state.active_pending = active_pending;
            state.deferred_pending = deferred_pending;
            if !has_deferred_jobs(&state) {
                state.deferred_pending_flag = false;
            }
            cancelled
        };
        if !cancelled.is_empty() {
            self.save_locked()?;
        }
        Ok(cancelled)
    }

    pub fn requeue_failed(&self) -> Result<usize> {
        let mut state = self.state.lock();
        ensure_queue_capacity(total_pending_len(&state), state.failed.len())?;
        let failed = std::mem::take(&mut state.failed);
        let count = failed.len();
        for mut job in failed {
            job.mark_pending();
            state.active_pending.push_back(job);
        }
        drop(state);
        self.save()?;
        Ok(count)
    }

    /// Move a currently-running job back to the active pending queue,
    /// incrementing its `retry_count` and recording the earliest timestamp
    /// at which it may be popped again. Returns `true` if the job was
    /// found and requeued, `false` if it was not in the running set.
    ///
    /// `available_at` is a Unix timestamp in seconds. Pass `None` to make
    /// the job immediately runnable; pass a future timestamp to schedule
    /// exponential backoff between retries. Callers are responsible for
    /// checking `job.retry_count < job.max_retries` before invoking.
    pub fn requeue(&self, job_id: &str, available_at: Option<i64>) -> Result<bool> {
        self.merge_external_pending_jobs()?;
        let requeued = {
            let mut state = self.state.lock();
            if let Some(mut job) = take_running_job(&mut state, job_id) {
                ensure_queue_capacity(total_pending_len(&state), 1)?;
                job.job.retry_count = job.job.retry_count.saturating_add(1);
                job.job.available_at = available_at;
                job.mark_pending();
                state.active_pending.push_back(job);
                true
            } else {
                false
            }
        };
        if requeued {
            self.save()?;
        }
        Ok(requeued)
    }

    pub fn len(&self) -> usize {
        self.pending_count()
    }

    pub fn is_empty(&self) -> bool {
        self.pending_count() == 0
    }

    pub fn pending_count(&self) -> usize {
        let state = self.state.lock();
        total_pending_len(&state)
    }

    pub fn active_pending_count(&self) -> usize {
        self.state.lock().active_pending.len()
    }

    pub fn pending_count_for_lane(&self, lane: QueueLane) -> usize {
        let state = self.state.lock();
        state
            .deferred_pending
            .iter()
            .chain(state.active_pending.iter())
            .filter(|job| job.job.job_type.lane() == lane)
            .count()
    }

    pub fn running_count(&self) -> usize {
        let state = self.state.lock();
        state.active_running.len() + state.deferred_running.len()
    }

    pub fn running_count_for_lane(&self, lane: QueueLane) -> usize {
        let state = self.state.lock();
        state
            .deferred_running
            .iter()
            .chain(state.active_running.iter())
            .filter(|job| job.job.job_type.lane() == lane)
            .count()
    }

    pub fn completed_count(&self) -> usize {
        self.state.lock().completed.len()
    }

    pub fn failed_count(&self) -> usize {
        self.state.lock().failed.len()
    }

    pub fn partial_count(&self) -> usize {
        self.state.lock().partial.len()
    }

    pub fn cancelled_count(&self) -> usize {
        self.state.lock().cancelled.len()
    }

    pub fn snapshot(&self) -> QueueState {
        let state = self.state.lock();
        QueueState {
            jobs: state
                .deferred_pending
                .iter()
                .chain(state.active_pending.iter())
                .map(|job| job.job.clone())
                .collect(),
            completed: state
                .completed
                .iter()
                .map(|job| job.job.id.clone())
                .collect(),
            partial: state.partial.iter().map(|job| job.job.id.clone()).collect(),
            failed: state.failed.iter().map(|job| job.job.id.clone()).collect(),
            cancelled: state.cancelled.iter().map(|job| job.job.id.clone()).collect(),
        }
    }

    pub fn get_pending_tasks(&self) -> Vec<QueueJob> {
        let state = self.state.lock();
        state
            .deferred_pending
            .iter()
            .chain(state.active_pending.iter())
            .map(|job| job.job.clone())
            .collect()
    }

    pub fn get_running_tasks(&self) -> Vec<QueueJob> {
        let state = self.state.lock();
        state
            .deferred_running
            .iter()
            .chain(state.active_running.iter())
            .map(|job| job.job.clone())
            .collect()
    }

    /// The full view of one job for status reporting: its state bucket,
    /// execution spec (when the entry carries one), metadata, and lifecycle
    /// timestamps. Returns `None` for unknown ids.
    ///
    /// Attempt outcomes live in metadata under [`JOB_OUTCOME_META_KEY`].
    /// [`Self::record_execution_details`] saves them before terminal transitions
    /// and retries so API polling never sees completion without its results.
    pub fn job_view(&self, job_id: &str) -> Option<QueueJobView> {
        let _publication = self.persistence_lock.lock();
        let state = self.state.lock();
        let lookup = |jobs: &VecDeque<StoredQueueJob>, state_name: &'static str| {
            jobs.iter()
                .find(|job| job.job.id == job_id)
                .map(|job| QueueJobView::from_stored(job, state_name))
        };
        if let Some(view) = lookup(&state.active_pending, "pending") {
            return Some(view);
        }
        if let Some(view) = lookup(&state.deferred_pending, "pending") {
            return Some(view);
        }
        for (jobs, state_name) in [
            (&state.active_running, "running"),
            (&state.deferred_running, "running"),
            (&state.completed, "completed"),
            (&state.partial, "partial"),
            (&state.failed, "failed"),
            (&state.cancelled, "cancelled"),
        ] {
            if let Some(view) = jobs
                .iter()
                .find(|job| job.job.id == job_id)
                .map(|job| QueueJobView::from_stored(job, state_name))
            {
                return Some(view);
            }
        }
        None
    }

    /// Persist attempt details while the job is still running, before exposing
    /// a terminal state or scheduling a retry. Earlier fetched episodes survive
    /// retries and process restarts.
    pub fn record_execution_details(
        &self,
        job_id: &str,
        reports: Vec<crate::application::job_status::JobOutcomeReport>,
        detail: Option<&str>,
    ) -> Result<bool> {
        let _publication = self.persistence_lock.lock();
        // The download/update child may already have persisted a follow-up
        // conversion. Merge it before publishing the parent's snapshot, as
        // in complete/fail, so a later transition can still see it.
        self.merge_external_pending_jobs()?;
        {
            let mut guard = self.state.lock();
            let state = &mut *guard;
            let Some(job) = state.active_running.iter_mut().chain(state.deferred_running.iter_mut())
                .find(|job| job.job.id == job_id) else { return Ok(false); };
            let key = Value::String(JOB_OUTCOME_META_KEY.to_string());
            let mut combined = match job.legacy.meta.get(&key).and_then(Value::as_str) {
                Some(json) => serde_json::from_str(json).map_err(|error| NarouError::Database(format!("invalid job outcome: {error}")))?,
                None => Vec::new(),
            };
            for report in reports { crate::application::job_status::merge_outcome(&mut combined, report); }
            let json = serde_json::to_string(&combined).map_err(|error| NarouError::Database(error.to_string()))?;
            job.legacy.meta.insert(key, Value::String(json));
            let error_key = Value::String(JOB_ERROR_DETAIL_META_KEY.to_string());
            if let Some(detail) = detail {
                job.legacy.meta.insert(error_key, Value::String(detail.to_string()));
            } else {
                job.legacy.meta.remove(&error_key);
            }
            job.legacy.meta.insert(Value::String(JOB_UPDATED_AT_META_KEY.to_string()), Value::String(now_rfc3339()));
        }
        self.save_locked()?;
        Ok(true)
    }

    /// Collect the set of novel IDs currently held by running jobs across both
    /// the active and deferred running queues. Used by the web worker to apply
    /// per-novel exclusion so that, for example, a `convert` job for novel X
    /// does not start while an `update` for X is still running on the Default
    /// lane. Non-numeric tokens in a target string (e.g. `--force` or
    /// `tag:modified`) are ignored.
    pub fn running_novel_ids(&self) -> HashSet<i64> {
        let state = self.state.lock();
        state
            .deferred_running
            .iter()
            .chain(state.active_running.iter())
            .flat_map(|stored| extract_novel_ids(&stored.job.target).into_iter())
            .collect()
    }

    /// Collect running novel IDs grouped by lane. Lets the web worker apply
    /// per-novel exclusion with lane awareness: a candidate on lane L should
    /// only be blocked by running jobs on the *other* lane, so concurrent
    /// updates on the Default lane for different novels do not stall each
    /// other. See [`PersistentQueue::running_novel_ids`] for the lane-blind
    /// variant.
    pub fn running_novel_ids_by_lane(&self) -> std::collections::HashMap<QueueLane, HashSet<i64>> {
        use std::collections::HashMap;
        let mut by_lane: HashMap<QueueLane, HashSet<i64>> = HashMap::new();
        let state = self.state.lock();
        for stored in state
            .deferred_running
            .iter()
            .chain(state.active_running.iter())
        {
            by_lane
                .entry(stored.job.job_type.lane())
                .or_default()
                .extend(extract_novel_ids(&stored.job.target));
        }
        by_lane
    }

    pub fn has_restorable_tasks(&self) -> bool {
        let state = self.state.lock();
        has_deferred_jobs(&state)
    }

    pub fn restore_prompt_pending(&self) -> bool {
        let state = self.state.lock();
        has_deferred_jobs(&state) && !state.deferred_pending_flag
    }

    pub fn remove_pending(&self, task_id: &str) -> Result<bool> {
        let removed = {
            let mut state = self.state.lock();
            let removed = remove_pending_job(&mut state.active_pending, task_id)
                || remove_pending_job(&mut state.deferred_pending, task_id);
            if !has_deferred_jobs(&state) {
                state.deferred_pending_flag = false;
            }
            removed
        };
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn reorder_pending(&self, task_ids: &[String]) -> Result<bool> {
        let reordered = {
            let mut state = self.state.lock();
            let total_len = total_pending_len(&state);
            if task_ids.len() != total_len {
                return Ok(false);
            }

            let current_ids: Vec<String> = state
                .deferred_pending
                .iter()
                .chain(state.active_pending.iter())
                .map(|job| job.job.id.clone())
                .collect();
            let mut expected = current_ids.clone();
            expected.sort();
            let mut requested = task_ids.to_vec();
            requested.sort();
            if requested != expected {
                return Ok(false);
            }

            let active_ids: std::collections::HashSet<String> = state
                .active_pending
                .iter()
                .map(|job| job.job.id.clone())
                .collect();
            let deferred_jobs: Vec<_> = state.deferred_pending.drain(..).collect();
            let active_jobs: Vec<_> = state.active_pending.drain(..).collect();
            let mut all_jobs = deferred_jobs
                .into_iter()
                .chain(active_jobs)
                .map(|job| (job.job.id.clone(), job))
                .collect::<std::collections::HashMap<_, _>>();

            let mut deferred = VecDeque::new();
            let mut active = VecDeque::new();
            for task_id in task_ids {
                if let Some(job) = all_jobs.remove(task_id) {
                    if active_ids.contains(task_id) {
                        active.push_back(job);
                    } else {
                        deferred.push_back(job);
                    }
                }
            }
            state.deferred_pending = deferred;
            state.active_pending = active;
            true
        };
        if reordered {
            self.save()?;
        }
        Ok(reordered)
    }

    pub fn clear_pending(&self) -> Result<()> {
        {
            let mut state = self.state.lock();
            state.active_pending.clear();
            state.deferred_pending.clear();
            normalize_deferred_pending_flag(&mut state);
        }
        self.save()
    }

    pub fn clear(&self) -> Result<()> {
        {
            let mut state = self.state.lock();
            state.active_pending.clear();
            state.deferred_pending.clear();
            state.active_running.clear();
            state.deferred_running.clear();
            state.cancelled.clear();
            normalize_deferred_pending_flag(&mut state);
        }
        self.save()
    }

    pub fn clear_non_running(&self) -> Result<()> {
        {
            let mut state = self.state.lock();
            state.active_pending.clear();
            state.deferred_pending.clear();
            state.cancelled.clear();
            normalize_deferred_pending_flag(&mut state);
        }
        self.save()
    }

    pub fn activate_restorable_tasks(&self) -> Result<usize> {
        let count = {
            let mut state = self.state.lock();
            let deferred_running = std::mem::take(&mut state.deferred_running);
            let deferred_pending = std::mem::take(&mut state.deferred_pending);
            let mut count = 0usize;
            for mut job in deferred_running.into_iter().chain(deferred_pending) {
                if self.consume_backup_completion_sentinel(&job)? {
                    push_history_entry(&mut state.completed, job);
                    continue;
                }
                job.mark_pending();
                state.active_pending.push_back(job);
                count += 1;
            }
            state.deferred_pending_flag = false;
            count
        };
        self.save()?;
        Ok(count)
    }

    pub fn defer_restorable_tasks(&self) -> Result<usize> {
        let count = {
            let mut state = self.state.lock();
            let deferred_running = std::mem::take(&mut state.deferred_running);
            let count = deferred_running.len();
            for mut job in deferred_running {
                job.mark_pending();
                state.deferred_pending.push_back(job);
            }
            state.deferred_pending_flag = has_deferred_jobs(&state);
            count
        };
        self.save()?;
        Ok(count)
    }

    pub(crate) fn execution_spec(&self, job_id: &str) -> Option<QueueExecutionSpec> {
        let state = self.state.lock();
        state
            .active_running
            .iter()
            .chain(state.deferred_running.iter())
            .chain(state.active_pending.iter())
            .chain(state.deferred_pending.iter())
            .find(|job| job.job.id == job_id)
            .map(StoredQueueJob::execution_spec)
    }

    fn backup_completion_sentinel_path(&self, job_id: &str) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("backup-bookmark-{}.done", job_id))
    }

    fn clear_backup_completion_sentinel(&self, job_id: &str) {
        let path = self.backup_completion_sentinel_path(job_id);
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {}
        }
    }

    fn mark_backup_completion_sentinel(&self, job: &StoredQueueJob) -> Result<()> {
        if !job_needs_backup_completion_sentinel(job) {
            return Ok(());
        }
        let path = self.backup_completion_sentinel_path(&job.job.id);
        fs::write(path, unix_to_rfc3339(job.job.created_at))?;
        Ok(())
    }

    fn consume_backup_completion_sentinel(&self, job: &StoredQueueJob) -> Result<bool> {
        if !job_needs_backup_completion_sentinel(job) {
            return Ok(false);
        }
        let path = self.backup_completion_sentinel_path(&job.job.id);
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }
}

fn remove_running_job(jobs: &mut Vec<StoredQueueJob>, job_id: &str) -> Option<StoredQueueJob> {
    let index = jobs.iter().position(|job| job.job.id == job_id)?;
    Some(jobs.remove(index))
}

fn take_running_job(state: &mut PersistentQueueState, job_id: &str) -> Option<StoredQueueJob> {
    remove_running_job(&mut state.active_running, job_id)
        .or_else(|| remove_running_job(&mut state.deferred_running, job_id))
}

fn remove_pending_job(jobs: &mut VecDeque<StoredQueueJob>, job_id: &str) -> bool {
    let before = jobs.len();
    jobs.retain(|job| job.job.id != job_id);
    jobs.len() < before
}

fn find_active_job_id(
    state: &PersistentQueueState,
    job_type: JobType,
    target: &str,
    legacy_override: Option<&(String, Vec<Value>, Mapping)>,
) -> Option<String> {
    state
        .active_pending
        .iter()
        .chain(state.deferred_pending.iter())
        .chain(state.active_running.iter())
        .chain(state.deferred_running.iter())
        .find(|job| {
            job.job.job_type == job_type
                && job.job.target == target
                && legacy_override.is_none_or(|(cmd, args, meta)| {
                    job.legacy.cmd == *cmd && job.legacy.args == *args && job.legacy.meta == *meta
                })
        })
        .map(|job| job.job.id.clone())
}

fn state_contains_job(state: &PersistentQueueState, job_id: &str) -> bool {
    state
        .active_pending
        .iter()
        .chain(state.deferred_pending.iter())
        .chain(state.active_running.iter())
        .chain(state.deferred_running.iter())
        .chain(state.completed.iter())
        .chain(state.partial.iter())
        .chain(state.failed.iter())
        .chain(state.cancelled.iter())
        .any(|job| job.job.id == job_id)
}

fn cancel_pending_jobs_for_lane(
    queue: &mut VecDeque<StoredQueueJob>,
    lane: QueueLane,
    cancelled_history: &mut Vec<StoredQueueJob>,
    cancelled_ids: &mut Vec<String>,
) {
    let mut retained = VecDeque::with_capacity(queue.len());
    while let Some(job) = queue.pop_front() {
        if job.job.job_type.lane() == lane {
            cancelled_ids.push(job.job.id.clone());
            push_history_entry(cancelled_history, job);
        } else {
            retained.push_back(job);
        }
    }
    *queue = retained;
}

fn job_needs_backup_completion_sentinel(job: &StoredQueueJob) -> bool {
    matches!(job.job.job_type, JobType::Backup) || job.legacy.cmd == "backup_bookmark"
}

fn total_pending_len(state: &PersistentQueueState) -> usize {
    state.active_pending.len() + state.deferred_pending.len()
}

fn has_deferred_jobs(state: &PersistentQueueState) -> bool {
    !state.deferred_pending.is_empty() || !state.deferred_running.is_empty()
}

fn normalize_deferred_pending_flag(state: &mut PersistentQueueState) {
    if !has_deferred_jobs(state) {
        state.deferred_pending_flag = false;
    }
}

fn push_history_entry(history: &mut Vec<StoredQueueJob>, job: StoredQueueJob) {
    if history.iter().any(|entry| entry.job.id == job.job.id) {
        return;
    }
    history.push(job);
    if history.len() > 1000 {
        let drain_count = history.len() - 500;
        history.drain(..drain_count);
    }
}

fn validate_job_target(target: &str) -> Result<()> {
    if target.chars().count() > MAX_JOB_TARGET_CHARS {
        return Err(NarouError::Database(format!(
            "queue target exceeds {} characters",
            MAX_JOB_TARGET_CHARS
        )));
    }
    Ok(())
}

fn ensure_queue_capacity(current_len: usize, incoming: usize) -> Result<()> {
    if incoming == 0 {
        return Ok(());
    }
    let remaining = MAX_PENDING_JOBS.saturating_sub(current_len);
    if incoming > remaining {
        return Err(NarouError::Database(format!(
            "queue exceeds maximum of {} pending jobs",
            MAX_PENDING_JOBS
        )));
    }
    Ok(())
}

fn validate_queue_state(state: &PersistentQueueState) -> Result<()> {
    let pending_len = total_pending_len(state);
    if pending_len > MAX_PENDING_JOBS {
        return Err(NarouError::Database(format!(
            "queue.yaml contains {} pending jobs, exceeding limit {}",
            pending_len, MAX_PENDING_JOBS
        )));
    }
    for job in state
        .deferred_pending
        .iter()
        .chain(state.active_pending.iter())
        .chain(state.deferred_running.iter())
        .chain(state.active_running.iter())
        .chain(state.completed.iter())
        .chain(state.partial.iter())
        .chain(state.failed.iter())
        .chain(state.cancelled.iter())
    {
        validate_job_target(&job.job.target)?;
    }
    Ok(())
}

fn load_queue_state(content: &str) -> Result<PersistentQueueState> {
    let file: QueueStateFile = serde_yaml::from_str(content)?;
    let deferred_pending_jobs = file
        .jobs
        .into_iter()
        .map(stored_job_from_queue_job)
        .collect::<VecDeque<_>>();
    let mut deferred_pending = deferred_pending_jobs;
    deferred_pending.extend(
        file.pending
            .into_iter()
            .filter_map(|task| legacy_task_to_stored_job(task, false)),
    );
    let deferred_running = file
        .running
        .into_iter()
        .filter_map(|task| legacy_task_to_stored_job(task, true))
        .collect();
    Ok(PersistentQueueState {
        active_pending: VecDeque::new(),
        deferred_pending,
        active_running: Vec::new(),
        deferred_running,
        completed: file.completed,
        partial: file.partial,
        failed: file.failed,
        cancelled: file.cancelled,
        deferred_pending_flag: file.deferred_pending_flag,
    })
}

fn queue_state_to_legacy_file(state: &PersistentQueueState) -> LegacyQueueFile {
    let pending = state
        .deferred_pending
        .iter()
        .chain(state.active_pending.iter())
        .map(stored_job_to_pending_legacy_task)
        .collect();
    let running = state
        .deferred_running
        .iter()
        .chain(state.active_running.iter())
        .map(stored_job_to_running_legacy_task)
        .collect();
    LegacyQueueFile {
        pending,
        running,
        completed: state.completed.clone(),
        partial: state.partial.clone(),
        failed: state.failed.clone(),
        cancelled: state.cancelled.clone(),
        deferred_pending_flag: has_deferred_jobs(state) && state.deferred_pending_flag,
        updated_at: now_rfc3339(),
    }
}

fn stored_job_from_queue_job(job: QueueJob) -> StoredQueueJob {
    let legacy = build_legacy_task(
        job.id.clone(),
        job.job_type,
        job.target.clone(),
        job.created_at,
        None,
    );
    let mut stored = StoredQueueJob { job, legacy };
    stored.mark_pending();
    stored
}

fn legacy_task_to_stored_job(task: LegacyQueueTask, running: bool) -> Option<StoredQueueJob> {
    let task = normalize_legacy_update_task(task);
    let (job_type, target) = legacy_cmd_to_job_type_and_target(&task.cmd, &task.args)?;
    let created_at = legacy_timestamp_to_unix(task.created_at.clone());
    let job = QueueJob {
        id: task.id.clone(),
        job_type,
        target,
        created_at,
        retry_count: 0,
        max_retries: configured_max_retries(),
        available_at: None,
    };
    let mut stored = StoredQueueJob { job, legacy: task };
    if running {
        stored.mark_running();
    } else {
        stored.mark_pending();
    }
    Some(stored)
}

fn normalize_legacy_update_task(mut task: LegacyQueueTask) -> LegacyQueueTask {
    let Some(first) = task.args.first().and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        _ => None,
    }) else {
        return task;
    };
    if !matches!(task.cmd.as_str(), "update" | "update_by_tag") {
        return task;
    }
    let Some(message) = first.strip_prefix("__webui_update_start__=") else {
        return task;
    };
    task.args.remove(0);
    task.meta.insert(
        Value::String(WEBUI_MESSAGE_TYPE_META_KEY.to_string()),
        Value::String(WEBUI_UPDATE_START_MESSAGE_TYPE.to_string()),
    );
    task.meta.insert(
        Value::String(WEBUI_MESSAGE_TEXT_META_KEY.to_string()),
        Value::String(message.to_string()),
    );
    task
}

fn stored_job_to_pending_legacy_task(job: &StoredQueueJob) -> LegacyQueueTask {
    let mut legacy = job.legacy.clone();
    legacy.status = Some("pending".to_string());
    legacy.started_at = None;
    legacy
}

fn stored_job_to_running_legacy_task(job: &StoredQueueJob) -> LegacyQueueTask {
    let mut legacy = job.legacy.clone();
    legacy.status = Some("running".to_string());
    if legacy.started_at.is_none() {
        legacy.started_at = Some(Value::String(now_rfc3339()));
    }
    legacy
}

fn build_stored_job(
    id: String,
    job_type: JobType,
    target: String,
    created_at: i64,
    legacy_override: Option<(String, Vec<Value>, Mapping)>,
) -> StoredQueueJob {
    let job = QueueJob {
        id: id.clone(),
        job_type,
        target: target.clone(),
        created_at,
        retry_count: 0,
        max_retries: configured_max_retries(),
        available_at: None,
    };
    let mut stored = StoredQueueJob {
        job,
        legacy: build_legacy_task(id, job_type, target, created_at, legacy_override),
    };
    stored.mark_pending();
    stored
}

fn configured_max_retries() -> u32 {
    crate::application::retry_policy::max_retries(
        crate::compat::load_local_setting_value("queue.max-retries").as_ref(),
    )
}

fn build_legacy_task(
    id: String,
    job_type: JobType,
    target: String,
    created_at: i64,
    legacy_override: Option<(String, Vec<Value>, Mapping)>,
) -> LegacyQueueTask {
    let (cmd, args, meta) = match legacy_override {
        Some((cmd, args, meta)) => (cmd, args, meta),
        None => queue_job_to_legacy_parts(job_type, &target),
    };
    LegacyQueueTask {
        id,
        cmd,
        args,
        meta,
        status: Some("pending".to_string()),
        created_at: Some(Value::String(unix_to_rfc3339(created_at))),
        started_at: None,
    }
}

fn legacy_cmd_to_job_type_and_target(cmd: &str, args: &[Value]) -> Option<(JobType, String)> {
    let flattened = flatten_values(args);
    let target = flattened.join("\t");
    let job_type = match cmd {
        "download" | "download_force" => JobType::Download,
        "update"
        | "update_by_tag"
        | "update_general_lastup"
        | "freeze"
        | "remove"
        | "inspect"
        | "diff"
        | "diff_clean"
        | "setting_burn" => JobType::Update,
        "convert" => JobType::Convert,
        "send" | "backup_bookmark" | "eject" => JobType::Send,
        "backup" => JobType::Backup,
        "mail" => JobType::Mail,
        "auto_update" => JobType::AutoUpdate,
        other => {
            eprintln!(
                "Warning: preserving but not executing unknown legacy queue task '{}'",
                other
            );
            JobType::Update
        }
    };
    Some((job_type, target))
}

fn queue_job_to_legacy_parts(job_type: JobType, target: &str) -> (String, Vec<Value>, Mapping) {
    let parts = split_job_target(target);
    let (cmd, args) = match job_type {
        JobType::Download => {
            if parts.first() == Some(&"--force") && !parts.contains(&"--mail") {
                (
                    "download_force".to_string(),
                    parts[1..]
                        .iter()
                        .map(|part| Value::String((*part).to_string()))
                        .collect(),
                )
            } else {
                (
                    "download".to_string(),
                    parts.into_iter()
                        .map(|part| Value::String(part.to_string()))
                        .collect(),
                )
            }
        }
        JobType::Update => (
            "update".to_string(),
            parts.into_iter()
                .map(|part| Value::String(part.to_string()))
                .collect(),
        ),
        JobType::Convert => (
            "convert".to_string(),
            parts.into_iter()
                .map(|part| Value::String(part.to_string()))
                .collect(),
        ),
        JobType::Send => {
            if target == "--backup-bookmark" {
                ("backup_bookmark".to_string(), Vec::new())
            } else {
                (
                    "send".to_string(),
                    parts.into_iter()
                        .map(|part| Value::String(part.to_string()))
                        .collect(),
                )
            }
        }
        JobType::Backup => (
            "backup".to_string(),
            parts.into_iter()
                .map(|part| Value::String(part.to_string()))
                .collect(),
        ),
        JobType::Mail => (
            "mail".to_string(),
            parts.into_iter()
                .map(|part| Value::String(part.to_string()))
                .collect(),
        ),
        JobType::AutoUpdate => ("auto_update".to_string(), Vec::new()),
    };
    (cmd, args, Mapping::new())
}

fn split_job_target(target: &str) -> Vec<&str> {
    target.split('\t').filter(|part| !part.is_empty()).collect()
}

/// Extract the set of numeric novel IDs from a queue job target string.
///
/// Targets are tab-separated lists of arguments (see `split_job_target`)
/// and may include non-numeric tokens such as `--force` or `tag:modified`.
/// Only tokens that parse as `i64` are returned, so callers can use the
/// resulting set to compare novel identities without worrying about flag
/// or tag prefixes. An empty result means the job is not tied to any
/// specific novel ID (e.g. `AutoUpdate` jobs that broadcast to the queue).
pub fn extract_novel_ids(target: &str) -> HashSet<i64> {
    // Shared implementation lives with the job contract
    // (`crate::application::jobs::extract_novel_ids`) so the Worker ledger
    // applies the identical per-novel exclusion rule.
    crate::application::jobs::extract_novel_ids(target)
}

fn flatten_values(values: &[Value]) -> Vec<String> {
    let mut flattened = Vec::new();
    for value in values {
        flatten_value_into(value, &mut flattened);
    }
    flattened
}

fn flatten_value_into(value: &Value, flattened: &mut Vec<String>) {
    match value {
        Value::String(s) if !s.is_empty() => flattened.push(s.clone()),
        Value::Number(n) => flattened.push(n.to_string()),
        Value::Bool(b) => flattened.push(b.to_string()),
        Value::Sequence(items) => {
            for item in items {
                flatten_value_into(item, flattened);
            }
        }
        Value::Null => {}
        other => {
            let text = serde_yaml::to_string(other).unwrap_or_default();
            let text = text.trim();
            if !text.is_empty() {
                flattened.push(text.to_string());
            }
        }
    }
}

fn legacy_timestamp_to_unix(value: Option<Value>) -> i64 {
    match value {
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(&s)
            .map(|dt| dt.timestamp())
            .unwrap_or_else(|_| chrono::Utc::now().timestamp()),
        Some(Value::Number(n)) => n
            .as_i64()
            .unwrap_or_else(|| chrono::Utc::now().timestamp()),
        _ => chrono::Utc::now().timestamp(),
    }
}

fn unix_to_rfc3339(timestamp: i64) -> String {
    use chrono::{SecondsFormat, TimeZone};

    chrono::Utc
        .timestamp_opt(timestamp, 0)
        .single()
        .unwrap_or_else(chrono::Utc::now)
        .with_timezone(&chrono::Local)
        .to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn generate_job_id(job_type: JobType, target: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_ok() {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        return format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15]
        );
    }

    let mut hasher = DefaultHasher::new();
    match job_type {
        JobType::Download => "dl".hash(&mut hasher),
        JobType::Update => "up".hash(&mut hasher),
        JobType::AutoUpdate => "au".hash(&mut hasher),
        JobType::Convert => "cv".hash(&mut hasher),
        JobType::Send => "sd".hash(&mut hasher),
        JobType::Backup => "bk".hash(&mut hasher),
        JobType::Mail => "ml".hash(&mut hasher),
    }
    target.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default().hash(&mut hasher);
    format!("narou-rs-{:016x}", hasher.finish())
}

fn find_narou_root() -> Result<PathBuf> {
    let mut current = std::env::current_dir()?;
    loop {
        if current.join(".narou").exists() {
            return Ok(current);
        }
        if !current.pop() {
            return Err(NarouError::Database(
                ".narou directory not found".to_string(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use serde_yaml::{Mapping, Value};

    use super::{JobType, PersistentQueue, QueueJob, QueueLane, stored_job_from_queue_job};
    use crate::db::inventory::MAX_YAML_SIZE_BYTES;

    #[test]
    fn recording_acquisition_details_keeps_subprocess_auto_convert_jobs() {
        use crate::application::job_status::JobOutcomeReport;

        for acquisition in [JobType::Download, JobType::Update] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("queue.yaml");
            let web = PersistentQueue::new(&path).unwrap();
            let acquisition_id = web.push(acquisition, "7").unwrap();
            assert_eq!(web.pop().unwrap().id, acquisition_id);

            // The child opens its own queue instance, just as web-mode
            // download/update do when concurrency is enabled.
            let subprocess = PersistentQueue::new(&path).unwrap();
            let mut meta = Mapping::new();
            meta.insert(Value::String("write_origin".into()), Value::String("fixture".into()));
            let convert_id = subprocess.push_with_legacy(
                JobType::Convert, "7", "convert", vec![Value::String("7".into())], meta,
            ).unwrap();
            assert!(web.job_view(&convert_id).is_none());

            let report = JobOutcomeReport {
                novel_id: 7, title: "fixture".into(), status: "ok".into(),
                new_sections: Vec::new(), total_sections: 2, updated_count: 1,
            };
            assert!(web.record_execution_details(&acquisition_id, vec![report], None).unwrap());
            // Both writes must survive a new process reading the snapshot.
            let saved = PersistentQueue::new(&path).unwrap();
            assert_eq!(saved.job_view(&convert_id).unwrap().state, "pending");
            assert!(saved.job_view(&acquisition_id).unwrap().meta
                .contains_key(Value::String(super::JOB_OUTCOME_META_KEY.into())));

            web.complete(&acquisition_id).unwrap();
            let convert = web.pop_for_lane(QueueLane::Secondary).unwrap();
            assert_eq!(convert.id, convert_id);
            assert_eq!(web.execution_spec(&convert_id).unwrap().meta
                .get(Value::String("write_origin".into())), Some(&Value::String("fixture".into())));
            web.complete(&convert_id).unwrap();
            assert!(web.pop_for_lane(QueueLane::Secondary).is_none());
        }
    }

    #[test]
    fn clear_saves_without_relocking_deadlock() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        queue.push(JobType::Download, "1").unwrap();
        let completed_job = queue.pop().unwrap();
        queue.complete(&completed_job.id).unwrap();
        queue.push(JobType::Update, "2").unwrap();
        let failed_job = queue.pop().unwrap();
        queue.fail(&failed_job.id).unwrap();

        queue.clear().unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.pending_count(), 0);
        assert_eq!(reloaded.running_count(), 0);
        assert_eq!(reloaded.completed_count(), 1);
        assert_eq!(reloaded.failed_count(), 1);
    }

    #[test]
    fn clear_non_running_preserves_active_running_tasks() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        queue.push(JobType::Download, "1").unwrap();
        queue.push(JobType::Backup, "2").unwrap();
        let failed = queue.pop().unwrap();
        queue.fail(&failed.id).unwrap();
        queue.push(JobType::Convert, "4").unwrap();
        let cancelled = queue.pop().unwrap();
        queue.cancel(&cancelled.id).unwrap();
        queue.push(JobType::Update, "3").unwrap();
        let running = queue.pop().unwrap();

        queue.clear_non_running().unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.pending_count(), 0);
        assert_eq!(reloaded.running_count(), 1);
        assert_eq!(reloaded.get_running_tasks()[0].id, running.id);
        assert_eq!(reloaded.completed_count(), 0);
        assert_eq!(reloaded.failed_count(), 1);
        assert_eq!(reloaded.cancelled_count(), 0);
    }

    #[test]
    fn pop_for_lane_removes_first_matching_lane_job() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        queue.push(JobType::Download, "1").unwrap();
        queue.push(JobType::Backup, "2").unwrap();
        queue.push(JobType::Update, "3").unwrap();

        let popped = queue.pop_for_lane(QueueLane::Secondary).unwrap();
        assert!(matches!(popped.job_type, JobType::Backup));
        assert_eq!(queue.pending_count_for_lane(QueueLane::Secondary), 0);
        assert_eq!(queue.running_count_for_lane(QueueLane::Secondary), 1);

        let remaining = queue.get_pending_tasks();
        assert_eq!(remaining.len(), 2);
        assert!(matches!(remaining[0].job_type, JobType::Download));
        assert!(matches!(remaining[1].job_type, JobType::Update));
    }

    #[test]
    fn pop_for_lane_excluding_skips_blocked_candidate() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let blocked = queue.push(JobType::Convert, "1").unwrap();
        let allowed = queue.push(JobType::Backup, "2").unwrap();

        let popped = queue
            .pop_for_lane_excluding(QueueLane::Secondary, |job| job.target == "1")
            .unwrap();

        assert_eq!(popped.id, allowed);
        let remaining = queue.get_pending_tasks();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, blocked);
    }

    #[test]
    fn push_uses_queue_max_retries_local_setting() {
    let _legacy = crate::test_support::legacy_yaml_guard();
        let temp = tempfile::tempdir().unwrap();
        let narou_dir = temp.path().join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();
        std::fs::write(narou_dir.join("local_setting.yaml"), "queue.max-retries: 0\n").unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        *crate::db::DATABASE.lock() = None;
        crate::db::init_database().unwrap();

        let queue = PersistentQueue::new(&narou_dir.join("queue.yaml")).unwrap();
        let id = queue.push(JobType::Download, "1").unwrap();
        let pending = queue.get_pending_tasks();

        assert_eq!(pending[0].id, id);
        assert_eq!(pending[0].max_retries, 0);

        *crate::db::DATABASE.lock() = None;
    }

    #[test]
    fn save_omits_yaml_document_start_header_like_inventory_files() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        queue.push(JobType::Download, "1").unwrap();
        let saved = std::fs::read_to_string(&queue_path).unwrap();

        assert!(!saved.starts_with("---"), "{saved}");
        assert!(saved.starts_with("pending:"), "{saved}");
        assert!(
            regex::Regex::new(
                r"(?m)^- id: [0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
            )
            .unwrap()
            .is_match(&saved),
            "{saved}"
        );
        assert!(
            !regex::Regex::new(r"T\d{2}:\d{2}:\d{2}\.\d")
                .unwrap()
                .is_match(&saved),
            "{saved}"
        );
    }

    #[test]
    fn push_rejects_oversized_targets() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        let err = queue
            .push(JobType::Download, &"a".repeat(16 * 1024 + 1))
            .unwrap_err();

        assert!(err.to_string().contains("queue target exceeds"));
        assert_eq!(queue.pending_count(), 0);
    }

    #[test]
    fn load_rejects_tampered_queue_with_too_many_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let mut jobs = Vec::new();
        for index in 0..10_001 {
            jobs.push(format!(
                "- id: job-{index}\n  job_type: download\n  target: target-{index}\n  created_at: 0\n  retry_count: 0\n  max_retries: 3"
            ));
        }
        let yaml = format!(
            "jobs:\n{}\ncompleted: []\nfailed: []\n",
            jobs.join("\n")
        );
        std::fs::write(&queue_path, yaml).unwrap();

        let err = PersistentQueue::new(&queue_path).unwrap_err();

        assert!(err.to_string().contains("exceeding limit"));
    }

    #[test]
    fn load_rejects_queue_yaml_larger_than_size_limit() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let file = std::fs::File::create(&queue_path).unwrap();
        file.set_len(MAX_YAML_SIZE_BYTES + 1).unwrap();

        let err = PersistentQueue::new(&queue_path).unwrap_err();

        assert!(err.to_string().contains("maximum supported YAML size"));
    }

    #[test]
    fn startup_tasks_stay_deferred_until_explicit_restore() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        std::fs::write(
            &queue_path,
            "---\npending:\n  - id: task-1\n    cmd: download_force\n    args:\n      - n0001\n    meta: {}\n    status: pending\n    created_at: '2026-04-19T15:13:58+09:00'\nrunning:\n  - id: task-2\n    cmd: auto_update\n    args: []\n    meta: {}\n    status: running\n    created_at: '2026-04-19T15:14:58+09:00'\n    started_at: '2026-04-19T15:15:58+09:00'\nupdated_at: '2026-04-19T15:16:58+09:00'\n",
        )
        .unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        assert!(queue.has_restorable_tasks());
        assert_eq!(queue.pending_count(), 1);
        assert_eq!(queue.running_count(), 1);
        assert!(queue.pop().is_none());

        let activated = queue.activate_restorable_tasks().unwrap();
        assert_eq!(activated, 2);
        assert!(!queue.has_restorable_tasks());
        assert_eq!(queue.pending_count(), 2);
        assert_eq!(queue.running_count(), 0);

        let first = queue.pop().unwrap();
        assert_eq!(first.id, "task-2");
        let second = queue.pop().unwrap();
        assert_eq!(second.id, "task-1");
    }

    #[test]
    fn defer_restorable_tasks_requeues_running_on_disk() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        std::fs::write(
            &queue_path,
            "---\npending:\n  - id: pending-1\n    cmd: update_by_tag\n    args:\n      - tag:modified\n    meta: {source: web}\n    status: pending\n    created_at: '2026-04-19T15:13:58+09:00'\nrunning:\n  - id: running-1\n    cmd: freeze\n    args:\n      - --on\n      - - '12'\n        - '34'\n    meta: {source: restore}\n    status: running\n    created_at: '2026-04-19T15:14:58+09:00'\n    started_at: '2026-04-19T15:15:58+09:00'\nupdated_at: '2026-04-19T15:16:58+09:00'\n",
        )
        .unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(queue.defer_restorable_tasks().unwrap(), 1);
        assert!(queue.has_restorable_tasks());
        assert_eq!(queue.pending_count(), 2);
        assert_eq!(queue.running_count(), 0);

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("cmd: update_by_tag"));
        assert!(saved.contains("cmd: freeze"));
        assert!(saved.contains("status: pending"));
        assert!(!saved.contains("started_at:"));
        assert!(saved.contains("source: restore"));
    }

    #[test]
    fn save_preserves_running_section_and_legacy_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let mut meta = Mapping::new();
        meta.insert(
            Value::String("source".to_string()),
            Value::String("ruby".to_string()),
        );
        let id = queue
            .push_with_legacy(
                JobType::Update,
                "tag:modified",
                "update_by_tag",
                vec![Value::String("tag:modified".to_string())],
                meta,
            )
            .unwrap();

        let popped = queue.pop().unwrap();
        assert_eq!(popped.id, id);

        let saved = std::fs::read_to_string(&queue_path).unwrap();

        assert!(saved.contains("pending: []"));
        assert!(saved.contains("running:"));
        assert!(saved.contains("cmd: update_by_tag"));
        assert!(saved.contains("source: ruby"));
        assert!(saved.contains("status: running"));
        assert!(saved.contains("started_at:"));
    }

    #[test]
    fn requeue_failed_restores_original_job_payload() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let mut meta = Mapping::new();
        meta.insert(
            Value::String("source".to_string()),
            Value::String("web".to_string()),
        );
        let id = queue
            .push_with_legacy(
                JobType::Update,
                "tag:modified",
                "update_by_tag",
                vec![Value::String("tag:modified".to_string())],
                meta,
            )
            .unwrap();

        let running = queue.pop().unwrap();
        assert_eq!(running.id, id);
        queue.fail(&running.id).unwrap();

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("failed:"));
        assert!(saved.contains("cmd: update_by_tag"));
        assert!(saved.contains("source: web"));

        assert_eq!(queue.requeue_failed().unwrap(), 1);
        let pending = queue.get_pending_tasks();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, id);
        assert!(matches!(pending[0].job_type, JobType::Update));
        assert_eq!(pending[0].target, "tag:modified");

        let spec = queue.execution_spec(&id).unwrap();
        assert_eq!(spec.cmd, "update_by_tag");
        assert_eq!(spec.args, vec!["tag:modified".to_string()]);
        assert_eq!(
            spec.meta.get(Value::String("source".to_string())),
            Some(&Value::String("web".to_string()))
        );
    }

    #[test]
    fn requeue_increments_retry_count_and_schedules_pending() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let id = queue.push(JobType::Download, "n0001").unwrap();

        let running = queue.pop().unwrap();
        assert_eq!(running.id, id);
        assert_eq!(running.retry_count, 0);

        let available_at = chrono::Utc::now().timestamp() + 60;
        let requeued = queue.requeue(&id, Some(available_at)).unwrap();
        assert!(requeued);

        let pending = queue.get_pending_tasks();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, id);
        assert_eq!(pending[0].retry_count, 1);
        assert_eq!(pending[0].available_at, Some(available_at));
        assert_eq!(queue.running_count(), 0);
    }

    #[test]
    fn requeue_returns_false_for_unknown_job_id() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        assert!(!queue.requeue("does-not-exist", None).unwrap());
    }

    #[test]
    fn requeue_does_not_increment_when_running_slot_missing() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let id = queue.push(JobType::Download, "n0001").unwrap();

        // Job is still pending; requeue should not move it.
        let requeued = queue.requeue(&id, None).unwrap();
        assert!(!requeued);
        let pending = queue.get_pending_tasks();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].retry_count, 0);
        assert_eq!(pending[0].available_at, None);
    }

    #[test]
    fn pop_skips_jobs_with_future_available_at() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let first = queue.push(JobType::Download, "1").unwrap();
        let second = queue.push(JobType::Download, "2").unwrap();

        // Pop the first, fail it, requeue with a far-future timestamp.
        let running = queue.pop().unwrap();
        assert_eq!(running.id, first);
        let future = chrono::Utc::now().timestamp() + 86_400;
        assert!(queue.requeue(&running.id, Some(future)).unwrap());

        // Now the only immediately-runnable pending job is the second one.
        let next = queue.pop().unwrap();
        assert_eq!(next.id, second);
        assert_eq!(queue.get_pending_tasks().len(), 1);
        assert_eq!(queue.get_pending_tasks()[0].id, first);
        assert_eq!(queue.get_pending_tasks()[0].available_at, Some(future));
    }

    #[test]
    fn pop_runs_jobs_with_past_available_at() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let id = queue.push(JobType::Download, "1").unwrap();

        let running = queue.pop().unwrap();
        let past = chrono::Utc::now().timestamp() - 1;
        assert!(queue.requeue(&running.id, Some(past)).unwrap());

        let next = queue.pop().unwrap();
        assert_eq!(next.id, id);
        assert_eq!(next.retry_count, 1);
    }

    #[test]
    fn pop_for_lane_skips_jobs_with_future_available_at() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let blocked = queue.push(JobType::Download, "10").unwrap();
        let ready = queue.push(JobType::Download, "11").unwrap();

        // Run the blocked job, then requeue it with a far-future timestamp.
        let running = queue.pop().unwrap();
        assert_eq!(running.id, blocked);
        let future = chrono::Utc::now().timestamp() + 86_400;
        assert!(queue.requeue(&running.id, Some(future)).unwrap());

        // Lane-aware pop should skip the still-blocked job and pick the ready one.
        let next = queue.pop_for_lane(QueueLane::Default).unwrap();
        assert_eq!(next.id, ready);
        assert_eq!(queue.get_pending_tasks()[0].id, blocked);
    }

    #[test]
    fn queue_yaml_backward_compatible_when_available_at_missing() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let queue_path = temp.path().join("queue.yaml");

        // Hand-written YAML mimicking a queue produced before the retry field
        // existed. No `available_at` key on any job.
        let legacy_yaml = r#"
pending:
  - id: legacy-pending
    cmd: download
    args: ["n0099"]
running: []
completed: []
partial: []
failed: []
cancelled: []
deferred_pending: false
updated_at: "2026-05-01T00:00:00Z"
"#;
        std::fs::write(&queue_path, legacy_yaml).unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        // The pre-retry pending jobs are loaded as deferred (so the user can be
        // prompted to restore them); activate them for the test and ensure the
        // missing `available_at` field is back-filled to `None`.
        assert_eq!(queue.activate_restorable_tasks().unwrap(), 1);

        let pending = queue.get_pending_tasks();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "legacy-pending");
        assert_eq!(pending[0].available_at, None);
        assert_eq!(pending[0].retry_count, 0);
        assert_eq!(pending[0].max_retries, 3);

        // The pending job should still be poppable.
        let popped = queue.pop().unwrap();
        assert_eq!(popped.id, "legacy-pending");
        assert_eq!(popped.available_at, None);
    }

    #[test]
    fn requeue_up_to_max_retries_keeps_retrying_then_stops() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let id = queue.push(JobType::Download, "1").unwrap();

        // Manually clamp max_retries to 2 so the test stays short.
        {
            let mut state = queue.state.lock();
            if let Some(job) = state.active_running.iter_mut().find(|job| job.job.id == id) {
                job.job.max_retries = 2;
            }
            if let Some(job) = state
                .active_pending
                .iter_mut()
                .find(|job| job.job.id == id)
            {
                job.job.max_retries = 2;
            }
        }

        // First failure → retry_count 1 (still < max_retries 2)
        let running = queue.pop().unwrap();
        assert!(queue.requeue(&running.id, None).unwrap());
        let pending = queue.get_pending_tasks();
        assert_eq!(pending[0].retry_count, 1);
        assert!(pending[0].retry_count <= pending[0].max_retries);

        // Second failure → retry_count 2 (== max_retries 2; worker would no-op retry)
        let running = queue.pop().unwrap();
        assert!(queue.requeue(&running.id, None).unwrap());
        let pending = queue.get_pending_tasks();
        assert_eq!(pending[0].retry_count, 2);
        assert_eq!(pending[0].retry_count, pending[0].max_retries);
    }

    #[test]
    fn completed_and_failed_history_survive_reload() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        queue.push(JobType::Download, "n0001").unwrap();
        let completed = queue.pop().unwrap();
        queue.complete(&completed.id).unwrap();

        queue.push(JobType::Update, "tag:modified").unwrap();
        let failed = queue.pop().unwrap();
        queue.fail(&failed.id).unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.completed_count(), 1);
        assert_eq!(reloaded.failed_count(), 1);

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("completed:"));
        assert!(saved.contains("failed:"));
        assert!(saved.contains("target: n0001"));
        assert!(saved.contains("target: tag:modified"));
    }

    #[test]
    fn partial_and_cancelled_history_survive_reload() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        queue.push(JobType::Download, "n0002").unwrap();
        let partial = queue.pop().unwrap();
        queue.partial(&partial.id).unwrap();

        queue.push(JobType::Update, "tag:end").unwrap();
        let cancelled = queue.pop().unwrap();
        queue.cancel(&cancelled.id).unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.partial_count(), 1);
        assert_eq!(reloaded.cancelled_count(), 1);

        let snapshot = reloaded.snapshot();
        assert_eq!(snapshot.partial, vec![partial.id]);
        assert_eq!(snapshot.cancelled, vec![cancelled.id]);

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("partial:"));
        assert!(saved.contains("cancelled:"));
    }

    #[test]
    fn push_dedupes_matching_pending_and_running_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        let first = queue.push(JobType::Download, "n0001").unwrap();
        let duplicate_pending = queue.push(JobType::Download, "n0001").unwrap();
        assert_eq!(first, duplicate_pending);
        assert_eq!(queue.pending_count(), 1);

        let running = queue.pop().unwrap();
        assert_eq!(running.id, first);

        let duplicate_running = queue.push(JobType::Download, "n0001").unwrap();
        assert_eq!(first, duplicate_running);
        assert_eq!(queue.pending_count(), 0);
        assert_eq!(queue.running_count(), 1);
    }

    #[tokio::test]
    async fn push_notifies_idle_queue_workers() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();
        let notified = queue.wait_for_change();

        queue.push(JobType::Download, "n0001").unwrap();

        tokio::time::timeout(std::time::Duration::from_millis(100), notified)
            .await
            .unwrap();
    }

    #[test]
    fn cancel_pending_in_lane_moves_matching_jobs_to_cancelled_history() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        let download = queue.push(JobType::Download, "1").unwrap();
        let convert = queue.push(JobType::Convert, "2").unwrap();
        let backup = queue.push(JobType::Backup, "3").unwrap();

        let cancelled = queue.cancel_pending_in_lane(QueueLane::Secondary).unwrap();

        assert_eq!(cancelled, vec![convert.clone(), backup.clone()]);
        assert_eq!(queue.pending_count_for_lane(QueueLane::Default), 1);
        assert_eq!(queue.pending_count_for_lane(QueueLane::Secondary), 0);
        let snapshot = queue.snapshot();
        assert_eq!(snapshot.jobs.len(), 1);
        assert_eq!(snapshot.jobs.front().map(|job| job.id.as_str()), Some(download.as_str()));
        assert_eq!(snapshot.cancelled.len(), 2);
    }

    #[test]
    fn completed_backup_sentinel_skips_restore_rerun() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        let backup_id = queue.push(JobType::Backup, "1").unwrap();
        let backup = queue.pop().unwrap();
        assert_eq!(backup.id, backup_id);
        queue.complete(&backup.id).unwrap();

        let sentinel = temp.path().join(format!("backup-bookmark-{}.done", backup_id));
        assert!(sentinel.exists());

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        {
            let mut state = reloaded.state.lock();
            state.deferred_running.push(stored_job_from_queue_job(QueueJob {
                id: backup_id.clone(),
                job_type: JobType::Backup,
                target: "1".to_string(),
                created_at: chrono::Utc::now().timestamp(),
                retry_count: 0,
                max_retries: 3,
                available_at: None,
            }));
        }
        reloaded.flush().unwrap();

        assert_eq!(reloaded.activate_restorable_tasks().unwrap(), 0);
        assert!(!sentinel.exists());
        assert_eq!(reloaded.pending_count(), 0);
        assert!(reloaded.snapshot().completed.contains(&backup_id));
    }

    #[test]
    fn clear_preserves_non_cancelled_history() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        queue.push(JobType::Download, "n0003").unwrap();
        let completed = queue.pop().unwrap();
        queue.complete(&completed.id).unwrap();

        queue.push(JobType::Backup, "backup-target").unwrap();
        let partial = queue.pop().unwrap();
        queue.partial(&partial.id).unwrap();

        queue.push(JobType::Update, "tag:keep").unwrap();
        let failed = queue.pop().unwrap();
        queue.fail(&failed.id).unwrap();

        queue.push(JobType::Convert, "5").unwrap();
        let cancelled = queue.pop().unwrap();
        queue.cancel(&cancelled.id).unwrap();

        queue.clear().unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.pending_count(), 0);
        assert_eq!(reloaded.running_count(), 0);
        assert_eq!(reloaded.completed_count(), 1);
        assert_eq!(reloaded.partial_count(), 1);
        assert_eq!(reloaded.failed_count(), 1);
        assert_eq!(reloaded.cancelled_count(), 0);
    }

    #[test]
    fn complete_can_drain_deferred_running_entries() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        std::fs::write(
            &queue_path,
            "---\nrunning:\n  - id: running-1\n    cmd: auto_update\n    args: []\n    meta: {}\n    status: running\n    created_at: '2026-04-19T15:14:58+09:00'\n    started_at: '2026-04-19T15:15:58+09:00'\nupdated_at: '2026-04-19T15:16:58+09:00'\n",
        )
        .unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(queue.running_count(), 1);

        queue.complete("running-1").unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.running_count(), 0);
        assert_eq!(reloaded.completed_count(), 1);
    }

    #[test]
    fn complete_preserves_jobs_enqueued_by_external_queue_instance() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let parent = PersistentQueue::new(&queue_path).unwrap();
        parent.push(JobType::Download, "n0001").unwrap();
        let running = parent.pop().unwrap();

        let child = PersistentQueue::new(&queue_path).unwrap();
        let convert_id = child.push(JobType::Convert, "1").unwrap();

        parent.complete(&running.id).unwrap();

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        let pending = reloaded.get_pending_tasks();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, convert_id);
        assert!(matches!(pending[0].job_type, JobType::Convert));
        assert_eq!(reloaded.running_count(), 0);
        assert_eq!(reloaded.completed_count(), 1);
    }

    #[test]
    fn pop_for_lane_can_pick_up_jobs_enqueued_by_external_queue_instance() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let parent = PersistentQueue::new(&queue_path).unwrap();
        parent.push(JobType::Update, "1").unwrap();
        let running = parent.pop_for_lane(QueueLane::Default).unwrap();

        let child = PersistentQueue::new(&queue_path).unwrap();
        let convert_id = child.push(JobType::Convert, "1").unwrap();

        let convert = parent.pop_for_lane(QueueLane::Secondary).unwrap();
        assert_eq!(convert.id, convert_id);
        assert!(matches!(convert.job_type, JobType::Convert));

        parent.complete(&running.id).unwrap();
        parent.complete(&convert.id).unwrap();
        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert_eq!(reloaded.running_count(), 0);
        assert_eq!(reloaded.pending_count(), 0);
        assert_eq!(reloaded.completed_count(), 2);
    }

    #[test]
    fn parallel_enqueue_dedupes_matching_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let queue = Arc::new(PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap());
        let mut handles = Vec::new();
        for _ in 0..32 {
            let queue = Arc::clone(&queue);
            handles.push(std::thread::spawn(move || {
                queue.push(JobType::Update, "tag:modified").unwrap()
            }));
        }

        let ids: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let unique = ids.iter().cloned().collect::<HashSet<_>>();
        assert_eq!(unique.len(), 1);
        assert_eq!(queue.pending_count(), 1);
    }

    #[test]
    fn deferred_restore_prompt_state_persists_across_reload() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        std::fs::write(
            &queue_path,
            "---\npending:\n  - id: pending-1\n    cmd: update\n    args:\n      - '12'\n    meta: {}\n    status: pending\n    created_at: '2026-04-19T15:13:58+09:00'\nrunning:\n  - id: running-1\n    cmd: auto_update\n    args: []\n    meta: {}\n    status: running\n    created_at: '2026-04-19T15:14:58+09:00'\n    started_at: '2026-04-19T15:15:58+09:00'\nupdated_at: '2026-04-19T15:16:58+09:00'\n",
        )
        .unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        assert!(queue.has_restorable_tasks());
        assert!(queue.restore_prompt_pending());

        assert_eq!(queue.defer_restorable_tasks().unwrap(), 1);
        assert!(queue.has_restorable_tasks());
        assert!(!queue.restore_prompt_pending());

        let reloaded = PersistentQueue::new(&queue_path).unwrap();
        assert!(reloaded.has_restorable_tasks());
        assert!(!reloaded.restore_prompt_pending());

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("deferred_pending: true"));
    }

    #[test]
    fn load_preserves_supported_legacy_commands_and_nested_args() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        std::fs::write(
            &queue_path,
            "---\npending:\n  - id: task-freeze\n    cmd: freeze\n    args:\n      - --off\n      - - '12'\n        - '34'\n    meta:\n      source: ruby\n    status: pending\n    created_at: '2026-04-19T15:13:58+09:00'\nrunning:\n  - id: task-burn\n    cmd: setting_burn\n    args:\n      - - '56'\n        - '78'\n    meta:\n      source: ruby\n    status: running\n    created_at: '2026-04-19T15:14:58+09:00'\n    started_at: '2026-04-19T15:15:58+09:00'\nupdated_at: '2026-04-19T15:16:58+09:00'\n",
        )
        .unwrap();

        let queue = PersistentQueue::new(&queue_path).unwrap();
        let pending = queue.get_pending_tasks();
        let running = queue.get_running_tasks();

        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].target, "--off\t12\t34");
        assert!(matches!(pending[0].job_type, JobType::Update));
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].target, "56\t78");

        let saved = std::fs::read_to_string(&queue_path).unwrap();
        assert!(saved.contains("cmd: freeze"));
        assert!(saved.contains("cmd: setting_burn"));
        assert!(saved.contains("source: ruby"));
        assert!(saved.contains("- - '12'"));
        assert!(saved.contains("- - '56'"));
    }

    #[test]
    fn extract_novel_ids_picks_numeric_tokens_only() {
        assert!(super::extract_novel_ids("").is_empty());
        assert!(super::extract_novel_ids("tag:modified").is_empty());
        assert!(super::extract_novel_ids("--backup-bookmark").is_empty());
        assert_eq!(
            super::extract_novel_ids("12"),
            HashSet::from([12i64])
        );
        assert_eq!(
            super::extract_novel_ids("12\tkindle"),
            HashSet::from([12i64])
        );
        assert_eq!(
            super::extract_novel_ids("1\t2\t3"),
            HashSet::from([1i64, 2, 3])
        );
        assert_eq!(
            super::extract_novel_ids("--force\t12\ttag:modified"),
            HashSet::from([12i64])
        );
        // empty tabs and non-numeric tokens are ignored
        assert_eq!(
            super::extract_novel_ids("12\t\t34\tabc\t1.5"),
            HashSet::from([12i64, 34])
        );
        // negative numbers are kept (legacy ids may carry a sign on some sites)
        assert_eq!(
            super::extract_novel_ids("-7"),
            HashSet::from([-7i64])
        );
    }

    #[test]
    fn running_novel_ids_collects_from_active_and_deferred_running() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        // Empty state -> empty set
        assert!(queue.running_novel_ids().is_empty());
        assert!(queue.running_novel_ids_by_lane().is_empty());

        // Pop a Default-lane update for novel 12 to put it in active_running.
        queue.push(JobType::Update, "12").unwrap();
        let running_update = queue.pop_for_lane(QueueLane::Default).unwrap();
        assert_eq!(running_update.target, "12");

        // Pop a Secondary-lane convert for novel 34 to put it in active_running.
        queue.push(JobType::Convert, "34").unwrap();
        let running_convert = queue.pop_for_lane(QueueLane::Secondary).unwrap();
        assert_eq!(running_convert.target, "34");

        // At this point the in-process queue has both 12 (Default) and 34
        // (Secondary) running.
        let active_novel_ids = queue.running_novel_ids();
        assert_eq!(active_novel_ids, HashSet::from([12i64, 34i64]));
        let active_by_lane = queue.running_novel_ids_by_lane();
        assert!(active_by_lane.get(&QueueLane::Default).unwrap().contains(&12i64));
        assert!(active_by_lane.get(&QueueLane::Secondary).unwrap().contains(&34i64));

        // Now seed a YAML file with both lanes running so we can verify the
        // helper also reaches deferred_running.
        std::fs::write(
            &queue_path,
            "---\npending: []\nrunning:\n  - id: deferred-running-default\n    cmd: update\n    args:\n      - '99'\n    meta: {}\n    status: running\n    created_at: '2026-07-07T00:00:00+09:00'\n    started_at: '2026-07-07T00:01:00+09:00'\n  - id: deferred-running-secondary\n    cmd: convert\n    args:\n      - '34'\n    meta: {}\n    status: running\n    created_at: '2026-07-07T00:02:00+09:00'\n    started_at: '2026-07-07T00:03:00+09:00'\ncompleted: []\nfailed: []\ncancelled: []\nupdated_at: '2026-07-07T00:04:00+09:00'\n",
        )
        .unwrap();
        let queue_with_deferred = PersistentQueue::new(&queue_path).unwrap();

        // running_novel_ids picks up novels across both default and secondary
        // lanes after the reload.
        let novel_ids = queue_with_deferred.running_novel_ids();
        assert!(novel_ids.contains(&34i64));
        assert!(novel_ids.contains(&99i64));
        assert!(!novel_ids.contains(&12i64));

        // running_novel_ids_by_lane separates by lane.
        let by_lane = queue_with_deferred.running_novel_ids_by_lane();
        let default_novels = by_lane.get(&QueueLane::Default).cloned().unwrap_or_default();
        let secondary_novels = by_lane.get(&QueueLane::Secondary).cloned().unwrap_or_default();
        assert!(default_novels.contains(&99i64));
        assert!(!default_novels.contains(&34i64));
        assert!(secondary_novels.contains(&34i64));
        assert!(!secondary_novels.contains(&99i64));
    }

    #[test]
    fn running_novel_ids_ignores_non_numeric_target_tokens() {
        let temp = tempfile::tempdir().unwrap();
        let queue_path = temp.path().join("queue.yaml");
        let queue = PersistentQueue::new(&queue_path).unwrap();

        // A target that mixes a numeric ID with a tag and a flag should still
        // surface the numeric ID.
        queue.push(JobType::Update, "42\ttag:modified\t--force").unwrap();
        queue.pop_for_lane(QueueLane::Default).unwrap();

        assert_eq!(queue.running_novel_ids(), HashSet::from([42i64]));
    }
}
