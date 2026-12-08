//! Worker adapter for the v2 external job API (`application::ExternalJobService`).
//!
//! The same logic backs `POST /api/v2/jobs` / `GET /api/v2/jobs/{id}` and the
//! MCP `create_job` / `get_job_status` tools, so all surfaces answer
//! identically. Validation is shared with native through
//! `plan_create_jobs`; execution capability, freezing and deduplication go
//! through the existing Worker runtime and the D1 ledger.

use std::sync::Arc;

use narou_rs::application::error::ApplicationError;
use narou_rs::application::job_status::{
    ExternalJobService, JobStatusResponse, JobsCreateEntry, JobsCreateRequest, JobsCreateResponse,
};
use narou_rs::platform::PlatformFuture;
use worker::Env;

/// Worker implementation over the D1 ledger and the queue runtime.
pub struct WorkerExternalJobService {
    env: Env,
}

impl WorkerExternalJobService {
    pub fn new(env: Env) -> Self {
        Self { env }
    }

    async fn create_jobs_async(
        &self,
        request: JobsCreateRequest,
    ) -> Result<JobsCreateResponse, ApplicationError> {
        use narou_rs::application::job_status::plan_create_jobs;
        let planned = plan_create_jobs(request)?;
        if planned.plans.is_empty() {
            return Ok(JobsCreateResponse {
                jobs: Vec::new(),
                invalid: planned.invalid,
                duplicates: planned.duplicates,
            });
        }
        let runtime = crate::composition::WorkerRuntime::build(&self.env)
            .await
            .map_err(|error| {
                worker::console_log!("external jobs: service composition failed: {error}");
                ApplicationError::platform("service composition failed")
            })?;
        let groups = runtime
            .expand_download_plans(planned.plans)
            .await
            .map_err(|error| ApplicationError::platform(format_args!("ジョブの投入に失敗しました: {error}")))?;
        let plans: Vec<_> = groups.into_iter().flatten().collect();
        let outcomes = runtime
            .enqueue_batch(&plans)
            .await
            .map_err(|error| ApplicationError::platform(format_args!("ジョブの投入に失敗しました: {error}")))?;
        let jobs = plans.into_iter().zip(outcomes).map(|(plan, outcome)| {
            JobsCreateEntry {
                target: plan.target.as_str(),
                status: if outcome.blocked.is_some() {
                    "blocked"
                } else if outcome.already_active {
                    "already_active"
                } else {
                    "queued"
                }.to_string(),
                job_id: Some(outcome.job_id),
                reason: outcome.blocked,
            }
        }).collect();
        Ok(JobsCreateResponse {
            jobs,
            invalid: planned.invalid,
            duplicates: planned.duplicates,
        })
    }

    async fn job_status_async(&self, job_id: &str) -> Result<JobStatusResponse, ApplicationError> {
        let db = self.env.d1("DB").map_err(|error| {
            worker::console_log!("external jobs: database unavailable: {error}");
            ApplicationError::platform("database unavailable")
        })?;
        let ledger = crate::ledger::D1JobLedger::new(
            crate::db_handle::DbHandle::primary(Arc::new(db)),
            Arc::new(narou_rs::platform::SystemClock),
        );
        // パスのパーセントデコードは HTTP 層の責務。アダプタは復号済みの
        // ID を受け取る (MCP は JSON 文字列をそのまま渡す)。
        let id = narou_rs::application::JobId(job_id.to_string());
        match ledger.external_job_status(&id).await {
            Ok(Some(status)) => Ok(status),
            Ok(None) => Err(ApplicationError::NotFound("ジョブが見つかりません".into())),
            Err(error) => Err(ApplicationError::platform(error)),
        }
    }
}

impl ExternalJobService for WorkerExternalJobService {
    fn create_jobs(
        &self,
        request: JobsCreateRequest,
    ) -> PlatformFuture<'_, Result<JobsCreateResponse, ApplicationError>> {
        Box::pin(async move { self.create_jobs_async(request).await })
    }

    fn job_status(
        &self,
        job_id: &str,
    ) -> PlatformFuture<'_, Result<JobStatusResponse, ApplicationError>> {
        let job_id = job_id.to_string();
        Box::pin(async move { self.job_status_async(&job_id).await })
    }
}
