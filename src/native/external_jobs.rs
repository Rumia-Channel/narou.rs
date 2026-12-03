//! Native adapter for the v2 external job API (`application::ExternalJobService`).
//!
//! The same logic backs `POST /api/v2/jobs` / `GET /api/v2/jobs/{id}` and the
//! MCP `create_job` / `get_job_status` tools, so all surfaces answer
//! identically. Two kinds of instances exist:
//!
//! - **Owner instances** (the web server): read the in-process queue state.
//!   Reloading from disk would be wrong here — it could drop in-memory
//!   mutations whose save has not completed yet.
//! - **Observer instances** (the stdio MCP server): a separate process that
//!   only watches the queue file/rows. These reload the persisted snapshot
//!   before every read/write decision, otherwise they would keep reporting
//!   the state the queue had when the process started.

use std::sync::Arc;

use crate::application::error::ApplicationError;
use crate::application::job_status::{
    JobOutcomeCapture, JobOutcomeReport, JobProgressCapture, JobStatusResponse, JobsCreateEntry,
    JobsCreateRequest, JobsCreateResponse, UnifiedJobStatus, merge_outcome, normalize_outcomes,
    unified_from_native_queue_state,
};
use crate::application::library::LibraryService;
use crate::platform::PlatformFuture;
use crate::queue::{self, PersistentQueue, QueueJobView};

/// Native implementation of the external job service over `PersistentQueue`.
pub struct NativeExternalJobService {
    queue: Arc<PersistentQueue>,
    job_outcomes: JobOutcomeCapture,
    job_progress: JobProgressCapture,
    library: Arc<LibraryService>,
    /// True for observer processes (stdio MCP): reload the persisted queue
    /// before reading. False for the owner process (the web server).
    reload_on_read: bool,
}

impl NativeExternalJobService {
    pub fn new(
        queue: Arc<PersistentQueue>,
        job_outcomes: JobOutcomeCapture,
        job_progress: JobProgressCapture,
        library: Arc<LibraryService>,
        reload_on_read: bool,
    ) -> Self {
        Self { queue, job_outcomes, job_progress, library, reload_on_read }
    }

    /// An observer instance for a process that does not own the queue worker
    /// (the stdio MCP server). Live progress capture is local to the web
    /// server, so the observer reports what the persisted snapshot carries.
    pub fn observer(queue: Arc<PersistentQueue>, library: Arc<LibraryService>) -> Self {
        Self::new(
            queue,
            Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
            Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
            library,
            true,
        )
    }

    /// Observer instances re-read the persisted snapshot so jobs enqueued /
    /// transitioned by other processes become visible. Owner instances skip
    /// the reload: the in-memory state is authoritative there.
    fn refresh_if_observer(&self) -> Result<(), ApplicationError> {
        if self.reload_on_read {
            self.queue.reload_from_disk().map_err(ApplicationError::platform)?;
        }
        Ok(())
    }

    fn create_jobs_sync(
        &self,
        request: JobsCreateRequest,
    ) -> Result<JobsCreateResponse, ApplicationError> {
        // 外部プロセスが走らせたジョブは投入済みかもしれない。重複判定の前に
        // 永続化された状態を読み直す (observer のみ)。
        self.refresh_if_observer()?;
        let planned = crate::application::job_status::plan_create_jobs(request)?;
        let mut entries = Vec::with_capacity(planned.plans.len());
        for plan in planned.plans {
            let target = plan.target.as_str();
            let (job_type, legacy_cmd) = match plan.kind {
                crate::application::JobKind::Download => (queue::JobType::Download, "download"),
                crate::application::JobKind::Update => (queue::JobType::Update, "update"),
                _ => unreachable!("shared planner only produces download/update"),
            };
            let legacy_args = plan.options.into_iter().chain(std::iter::once(target.clone()))
                .map(serde_yaml::Value::String).collect();
            let mut meta = serde_yaml::Mapping::new();
            meta.insert(serde_yaml::Value::String("external_api_v2".into()), serde_yaml::Value::Bool(true));
            match self.queue.push_with_legacy_ex(job_type, &target, legacy_cmd, legacy_args, meta) {
                Ok(push) => entries.push(JobsCreateEntry {
                    target,
                    status: if push.created { "queued".into() } else { "already_active".into() },
                    job_id: Some(push.job_id),
                    reason: None,
                }),
                Err(error) => {
                    return Err(ApplicationError::platform(format_args!("ジョブの投入に失敗しました: {error}")));
                }
            }
        }
        Ok(JobsCreateResponse {
            jobs: entries,
            invalid: planned.invalid,
            duplicates: planned.duplicates,
        })
    }

    /// キュー状態の読み出し (同期部分)。バーチャル小説の判定だけは
    /// ライブラリの非同期アクセスが要るので `job_status` (trait) 側で行う。
    fn job_status_sync(&self, job_id: &str) -> Result<(QueueJobView, JobStatusResponse), ApplicationError> {
        self.refresh_if_observer()?;
        let Some(view) = self.queue.job_view(job_id) else {
            return Err(ApplicationError::NotFound("ジョブが見つかりません".into()));
        };
        let status = self.status_view(&view)?;
        Ok((view, status))
    }

    fn status_view(&self, view: &QueueJobView) -> Result<JobStatusResponse, ApplicationError> {
        let mut unified = unified_from_native_queue_state(view.state);
        let meta_string = |key: &str| {
            view.meta.get(serde_yaml::Value::String(key.to_string()))
                .and_then(|value| value.as_str()).map(str::to_string)
        };
        let mut results: Vec<JobOutcomeReport> = match meta_string(queue::JOB_OUTCOME_META_KEY) {
            Some(json) => serde_json::from_str(&json)
                .map_err(|error| ApplicationError::platform(format_args!("ジョブ結果を読めません: {error}")))?,
            None => Vec::new(),
        };
        if unified == UnifiedJobStatus::Running
            && let Some(reports) = self.job_outcomes.lock().get(&view.job.id)
        {
            for report in reports { merge_outcome(&mut results, report.clone()); }
        }
        normalize_outcomes(&mut results);
        let progress = if unified == UnifiedJobStatus::Running {
            self.job_progress.lock().get(&view.job.id).cloned()
        } else { None };
        if unified == UnifiedJobStatus::Partial && results.is_empty() {
            unified = UnifiedJobStatus::Failed;
        }
        let no_result = unified == UnifiedJobStatus::Succeeded
            && view.meta.get(serde_yaml::Value::String("external_api_v2".into())).and_then(serde_yaml::Value::as_bool) == Some(true)
            && matches!(view.job.job_type, queue::JobType::Download | queue::JobType::Update)
            && results.is_empty();
        if no_result { unified = UnifiedJobStatus::Failed; }
        let error = meta_string(queue::JOB_ERROR_DETAIL_META_KEY).or_else(|| {
            no_result.then(|| "取得・更新の結果がありません。対象が存在しないか処理がスキップされました".to_string())
        }).or_else(|| {
            (view.state == "cancelled").then(|| "cancelled".to_string())
        });
        let created_at = chrono::DateTime::from_timestamp(view.job.created_at, 0)
            .map(|time| time.to_rfc3339());
        Ok(JobStatusResponse {
            job_id: view.job.id.clone(),
            kind: match view.job.job_type {
                queue::JobType::Download => "download",
                queue::JobType::Update => "update",
                queue::JobType::AutoUpdate => "auto_update",
                queue::JobType::Convert => "convert",
                queue::JobType::Send => "send",
                queue::JobType::Backup => "backup",
                queue::JobType::Mail => "mail",
            }.to_string(),
            target: display_target(&view.job.target),
            status: unified, raw_status: view.state.to_string(),
            progress, results, error,
            attempts: view.job.retry_count.saturating_add(u32::from(view.started_at.is_some())),
            created_at,
            updated_at: meta_string(queue::JOB_UPDATED_AT_META_KEY).or_else(|| view.started_at.clone()),
        })
    }
}

impl crate::application::job_status::ExternalJobService for NativeExternalJobService {
    fn create_jobs(
        &self,
        request: JobsCreateRequest,
    ) -> PlatformFuture<'_, Result<JobsCreateResponse, ApplicationError>> {
        Box::pin(std::future::ready(self.create_jobs_sync(request)))
    }

    fn job_status(
        &self,
        job_id: &str,
    ) -> PlatformFuture<'_, Result<JobStatusResponse, ApplicationError>> {
        let job_id = job_id.to_string();
        Box::pin(async move {
            let (view, mut status) = self.job_status_sync(&job_id)?;
            if status.results.is_empty() && status.raw_status == "completed"
                && matches!(view.job.job_type, queue::JobType::Download | queue::JobType::Update)
                && let Ok(id) = view.job.target.parse::<i64>()
            {
                // バーチャル小説は取得・更新の対象外。投入自体は対象解決前に
                // 通るため、結果の無い完了は blocked と理由を付けて返す。
                // library の読み出し自体が失敗した場合はエラーとして伝播する
                // (障害時に虚偽の成功を返さない)。
                if let Some(record) = self.library.get(crate::platform::NovelId(id)).await?
                    && crate::virtual_novel::is_virtual_record(&record)
                {
                    status.status = UnifiedJobStatus::Blocked;
                    status.error = Some("バーチャル小説は取得・更新の対象外です。メンバー作品を指定してください".into());
                }
            }
            Ok(status)
        })
    }
}

/// キューの対象文字列 (タブ区切りトークン列を含む) から表示用の対象を
/// 取り出す。v2 経由で投入されたジョブは最後のトークンが正規化済みの
/// 対象で、それ以外 (オプションフラグ) は除く。
fn display_target(target: &str) -> String {
    let mut fallback = target.trim().to_string();
    for token in target.split('\t') {
        let token = token.trim();
        if token.is_empty() || token.starts_with("--") {
            continue;
        }
        fallback = token.to_string();
    }
    fallback
}
