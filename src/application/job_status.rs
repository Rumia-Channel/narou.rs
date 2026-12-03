//! Shared job status / outcome contracts for the external API (API v2).
//!
//! The external integration (issue #63) drives downloads and updates through
//! the API instead of spawning the CLI: it enqueues a job, polls its status,
//! and reads the per-novel completion outcome (novel id, newly fetched
//! sections). Both the native web server (child-process queue) and the
//! Worker (D1 ledger) must expose the same shapes, so the wire types and the
//! status normalization live here — one implementation — while each platform
//! only feeds in its own storage surfaces.
//!
//! - [`JobOutcomeReport`]: one novel's completion record. Native child
//!   processes emit it as a `job.outcome` structured web event
//!   ([`JOB_OUTCOME_EVENT`]); the Worker executor records the same shape into
//!   normalized ledger tables.
//! - [`UnifiedJobStatus`]: the platform-independent status vocabulary exposed
//!   to API consumers. Platform-specific raw states (`completed` / `partial`
//!   / `succeeded` / `retryable` / ...) are mapped by
//!   [`unified_from_native_queue_state`] / [`unified_from_ledger_status`];
//!   the raw value is still reported for debugging.
//! - [`JobStatusResponse`] / [`JobsCreateRequest`] / [`JobsCreateResponse`]:
//!   the endpoint bodies shared verbatim by both platforms.
//! - [`ExternalJobService`]: the port every job API surface (the v2 HTTP
//!   endpoints and the MCP tools) goes through, so `POST /api/v2/jobs`,
//!   `GET /api/v2/jobs/{id}` and the MCP `create_job` / `get_job_status`
//!   tools always answer identically on one platform.

use serde::{Deserialize, Serialize};

use super::jobs::JobLedgerStatus;

/// Structured web event type emitted by native child processes when one
/// novel's download/update completes. The parent web worker consumes it (it
/// is not broadcast to browsers) and the native queue persists the payload
/// into the terminal queue entry.
pub const JOB_OUTCOME_EVENT: &str = "job.outcome";

/// `narou update` / `narou download` の 1 件分の完了情報。
///
/// `DownloadResult` から機械可読な形へ落としたもので、native (子プロセス →
/// 親の queue worker → `queue.yaml` の terminal エントリ meta) と Worker
/// (正規化された台帳テーブル) が同じ API 結果を返す。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobOutcomeReport {
    pub novel_id: i64,
    pub title: String,
    /// `ok` / `none` / `canceled` / `failed`。途中の観測は `partial`。
    /// API の `none` は、以前の試行も含めて変更が無いことを表す。
    pub status: String,
    /// 今回の実行で新しく取得した話 (初出順)。差分なしなら空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_sections: Vec<JobNewSection>,
    /// 目次上の全話数。
    pub total_sections: u64,
    /// 今回新規保存または更新された話数。
    pub updated_count: u64,
}

impl JobOutcomeReport {
    /// `DownloadResult` から対応するレポートを組み立てる。
    pub fn from_download_result(result: &crate::downloader::DownloadResult) -> Self {
        Self {
            novel_id: result.id,
            title: result.title.clone(),
            status: update_status_str(&result.status).to_string(),
            new_sections: result
                .new_arrival_subtitles
                .iter()
                .map(|subtitle| JobNewSection {
                    index: subtitle.index.clone(),
                    subtitle: subtitle.subtitle.clone(),
                })
                .collect(),
            total_sections: result.total_count as u64,
            updated_count: result.updated_count as u64,
        }
    }
}

/// Combine repeated reports without losing episodes fetched by an earlier
/// attempt. `updated_count` counts saves, including repeated forced fetches.
pub fn merge_outcome(reports: &mut Vec<JobOutcomeReport>, incoming: JobOutcomeReport) {
    if let Some(report) = reports.iter_mut().find(|report| report.novel_id == incoming.novel_id) {
        report.title = incoming.title;
        report.status = incoming.status;
        report.total_sections = incoming.total_sections;
        report.updated_count = report.updated_count.saturating_add(incoming.updated_count);
        for section in incoming.new_sections {
            if let Some(previous) = report.new_sections.iter_mut().find(|previous| previous.index == section.index) {
                *previous = section;
            } else {
                report.new_sections.push(section);
            }
        }
    } else {
        reports.push(incoming);
    }
}

/// A final no-change retry does not make the job's earlier saves disappear.
/// Both adapters apply this after assembling all persisted observations.
pub fn normalize_outcomes(reports: &mut [JobOutcomeReport]) {
    for report in reports {
        if report.status == "none" && (report.updated_count > 0 || !report.new_sections.is_empty()) {
            report.status = "ok".to_string();
        }
    }
}

/// 新規取得話 1 件。`index` は目次上の話番号 (サイト側の表記を保持するため
/// 文字列)、`subtitle` は話題名。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobNewSection {
    pub index: String,
    pub subtitle: String,
}

/// `UpdateStatus` の wire 表現。`Debug` 文字列をそのまま出さず、API で
/// 安定した小文字に固定する。
pub fn update_status_str(status: &crate::downloader::UpdateStatus) -> &'static str {
    match status {
        crate::downloader::UpdateStatus::Ok => "ok",
        crate::downloader::UpdateStatus::None => "none",
        crate::downloader::UpdateStatus::Canceled => "canceled",
        crate::downloader::UpdateStatus::Failed => "failed",
    }
}

/// API 利用者に見せる統一ステータス。native の queue 状態語彙
/// (`completed` / `partial` / `failed` / `cancelled`) と Worker の台帳語彙
/// (`succeeded` / `partial` / `blocked` / `permanent` / `retryable`) を
/// 一つの語彙へ写す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedJobStatus {
    /// 待機中 (再試行待ちのバックオフ中を含む)。
    Pending,
    /// 実行中。
    Running,
    /// 完了 (対象の取得・更新が終わった)。
    Succeeded,
    /// 一部のみ完了 (中断・スキップを含む)。native の `partial` と
    /// Worker の `partial` の両方がここに写る。
    Partial,
    /// 失敗 (native の `failed`・キャンセル、Worker の `permanent`)。
    /// 理由は `error` フィールドを参照。
    Failed,
    /// 実行できない (操作者の対応が必要。Worker のみ)。
    Blocked,
}

impl UnifiedJobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }
}

/// native キュー (`queue.yaml`) の状態文字列からの写像。
/// 未知の値は `failed` に倒さず `pending` に倒す — 将来の状態追加で
/// 利用者に誤った失敗を見せないため。
pub fn unified_from_native_queue_state(state: &str) -> UnifiedJobStatus {
    match state {
        "running" => UnifiedJobStatus::Running,
        "completed" => UnifiedJobStatus::Succeeded,
        "partial" => UnifiedJobStatus::Partial,
        "failed" | "cancelled" => UnifiedJobStatus::Failed,
        _ => UnifiedJobStatus::Pending,
    }
}

/// Worker 台帳のステータスからの写像。
pub fn unified_from_ledger_status(status: JobLedgerStatus) -> UnifiedJobStatus {
    match status {
        JobLedgerStatus::Pending | JobLedgerStatus::Retryable => UnifiedJobStatus::Pending,
        JobLedgerStatus::Running => UnifiedJobStatus::Running,
        JobLedgerStatus::Succeeded => UnifiedJobStatus::Succeeded,
        JobLedgerStatus::Partial => UnifiedJobStatus::Partial,
        JobLedgerStatus::Permanent => UnifiedJobStatus::Failed,
        JobLedgerStatus::Blocked => UnifiedJobStatus::Blocked,
    }
}

/// 進捗のスナップショット。全話数が未確定なら total / percent は省略する。
/// native の実行中の進捗は再起動で失われうる。完了結果は永続化される。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobProgressView {
    pub done: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
}

impl JobProgressView {
    pub fn new(done: u64, total: Option<u64>) -> Self {
        let percent = total
            .filter(|total| *total > 0)
            .map(|total| done.min(total) as f64 / total as f64 * 100.0);
        Self { done, total, percent }
    }
}

/// ジョブ ID → 子プロセスの `job.outcome` イベントから集約した 1 件ごとの
/// 完了情報 (実行中の間のメモリ保持。terminal 遷移時にキューの meta へ
/// 永続化される)。`Vec` の dedupe は novel_id で行う (再試行で同一小説が
/// 再送されても最後の結果だけ残る)。native の queue worker と外部ジョブ
/// API のアダプタが共有する。
pub type JobOutcomeCapture = std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, Vec<JobOutcomeReport>>>>;

/// ジョブ ID → 直近の進捗スナップショット (progressbar イベント由来の
/// 実行中のみのメモリ保持。`done` / `total` は取得時点の値)。
pub type JobProgressCapture = std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, JobProgressView>>>;

/// `GET /api/v2/jobs/{id}` の応答本体。両プラットフォームで同一の形。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobStatusResponse {
    pub job_id: String,
    /// `download` / `update` (native の convert 等の内部ジョブ種もそのまま出る)。
    pub kind: String,
    /// 正規化された対象 (id・ncode・URL)。
    pub target: String,
    pub status: UnifiedJobStatus,
    /// プラットフォーム固有の生ステータス (`completed` / `succeeded` 等)。
    pub raw_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<JobProgressView>,
    /// 小説ごとの取得結果。再試行前に取得した新着話も保持する。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<JobOutcomeReport>,
    /// 失敗・一部失敗の理由 (終端状態で記録されたもの)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// `POST /api/v2/jobs` のリクエスト本体。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobsCreateRequest {
    /// `download` または `update`。
    pub kind: String,
    /// 対象。管理 ID・ncode・HTTP(S) URL。対象ごとに 1 ジョブを投入する。
    pub targets: Vec<String>,
    /// 既存の取得済みデータを無視して全話を取り直す (download) / 凍結を
    /// 無視して更新する (update) 場合に true。
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/v2/jobs` の応答の対象ごとのエントリ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobsCreateEntry {
    /// 正規化された対象。
    pub target: String,
    /// `queued` = 新規投入、`already_active` = 同一ジョブが既に待機/実行中、
    /// `blocked` = 投入時点で実行不可と確定 (例: Worker で未対応の種別)。
    pub status: String,
    /// `queued` / `already_active` のときのジョブ ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// `blocked` の理由。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `POST /api/v2/jobs` の応答本体。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobsCreateResponse {
    pub jobs: Vec<JobsCreateEntry>,
    /// 対象として解釈できなかった値。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid: Vec<String>,
    /// 同一リクエスト内で重複して指定され、投入されなかった対象。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicates: Vec<String>,
}

/// 作成リクエストの `kind` 文字列を検証する。v2 では download / update
/// のみを受け付ける (convert 等は対象外 — 外部 API の用途は取得と更新)。
pub fn parse_create_kind(value: &str) -> Option<super::jobs::JobKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "download" => Some(super::jobs::JobKind::Download),
        "update" => Some(super::jobs::JobKind::Update),
        _ => None,
    }
}

/// Shared validation and normalization for Native and Worker job creation.
pub fn plan_create_jobs(
    request: JobsCreateRequest,
) -> Result<super::jobs::JobPlanResult, super::error::ApplicationError> {
    use super::error::ApplicationError;
    let kind = parse_create_kind(&request.kind).ok_or_else(|| {
        ApplicationError::InvalidRequest("kind は download または update を指定してください".into())
    })?;
    if request.targets.is_empty() || request.targets.len() > 100 {
        return Err(ApplicationError::InvalidRequest("targets は 1〜100 件指定してください".into()));
    }
    let planned = super::jobs::JobService.plan(&super::jobs::JobRequest {
        kind,
        targets: request.targets,
        options: if request.force { vec!["--force".into()] } else { Vec::new() },
    });
    if planned.plans.is_empty() && planned.invalid.is_empty() {
        return Err(ApplicationError::InvalidRequest("targets は空でない対象を指定してください".into()));
    }
    Ok(planned)
}

/// Platform port behind every v2 job surface.
///
/// The HTTP endpoints (`POST /api/v2/jobs`, `GET /api/v2/jobs/{id}`) and the
/// MCP tools (`create_job` / `get_job_status`) share this port, so the same
/// request yields the same response whichever surface it arrives through.
/// Each platform supplies one adapter: native maps the `PersistentQueue`
/// (child-process queue), the Worker maps the D1 ledger.
///
/// Validation ([`plan_create_jobs`]) happens inside the adapters so MCP
/// callers receive exactly the HTTP behavior; implementations return
/// [`super::error::ApplicationError`] and leave HTTP status mapping to the
/// transport layer.
pub trait ExternalJobService: crate::platform::PlatformService {
    /// Validate and enqueue one job per target. Equivalent of
    /// `POST /api/v2/jobs`.
    fn create_jobs(
        &self,
        request: JobsCreateRequest,
    ) -> crate::platform::PlatformFuture<'_, Result<JobsCreateResponse, super::error::ApplicationError>>;

    /// Read one job's status, progress and per-novel outcomes. Equivalent of
    /// `GET /api/v2/jobs/{id}`; unknown ids yield
    /// [`super::error::ApplicationError::NotFound`].
    fn job_status(
        &self,
        job_id: &str,
    ) -> crate::platform::PlatformFuture<'_, Result<JobStatusResponse, super::error::ApplicationError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_queue_states_map_to_unified() {
        assert_eq!(unified_from_native_queue_state("pending"), UnifiedJobStatus::Pending);
        assert_eq!(unified_from_native_queue_state("running"), UnifiedJobStatus::Running);
        assert_eq!(unified_from_native_queue_state("completed"), UnifiedJobStatus::Succeeded);
        assert_eq!(unified_from_native_queue_state("partial"), UnifiedJobStatus::Partial);
        assert_eq!(unified_from_native_queue_state("failed"), UnifiedJobStatus::Failed);
        assert_eq!(unified_from_native_queue_state("cancelled"), UnifiedJobStatus::Failed);
        assert_eq!(unified_from_native_queue_state("unknown-future"), UnifiedJobStatus::Pending);
    }

    #[test]
    fn ledger_states_map_to_unified() {
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Pending), UnifiedJobStatus::Pending);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Retryable), UnifiedJobStatus::Pending);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Running), UnifiedJobStatus::Running);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Succeeded), UnifiedJobStatus::Succeeded);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Partial), UnifiedJobStatus::Partial);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Permanent), UnifiedJobStatus::Failed);
        assert_eq!(unified_from_ledger_status(JobLedgerStatus::Blocked), UnifiedJobStatus::Blocked);
    }

    #[test]
    fn outcome_merge_preserves_earlier_new_sections_on_no_change_retry() {
        let first = JobOutcomeReport {
            novel_id: 3, title: "旧題".into(), status: "partial".into(),
            new_sections: vec![JobNewSection { index: "12".into(), subtitle: "十二話".into() }],
            total_sections: 12, updated_count: 1,
        };
        let mut reports = vec![first];
        merge_outcome(&mut reports, JobOutcomeReport {
            novel_id: 3, title: "題名".into(), status: "none".into(),
            new_sections: Vec::new(), total_sections: 12, updated_count: 0,
        });
        assert_eq!(reports[0].new_sections[0].index, "12");
        assert_eq!(reports[0].new_sections[0].subtitle, "十二話");
        assert_eq!(reports[0].updated_count, 1);
        normalize_outcomes(&mut reports);
        assert_eq!(reports[0].status, "ok");
        assert_eq!(reports[0].title, "題名");
    }

    #[test]
    fn create_kind_accepts_only_download_and_update() {
        assert!(matches!(parse_create_kind("download"), Some(super::super::jobs::JobKind::Download)));
        assert!(matches!(parse_create_kind("UPDATE"), Some(super::super::jobs::JobKind::Update)));
        assert!(parse_create_kind("convert").is_none());
    }

    #[test]
    fn progress_percent_is_none_without_total() {
        let progress = JobProgressView::new(3, None);
        assert!(progress.percent.is_none());
        let progress = JobProgressView::new(3, Some(10));
        assert!((progress.percent.unwrap() - 30.0).abs() < f64::EPSILON);
        // done が total を超える進捗 (再取得で話が減った場合) は 100% に留める。
        let progress = JobProgressView::new(12, Some(10));
        assert!((progress.percent.unwrap() - 100.0).abs() < f64::EPSILON);
    }
}
