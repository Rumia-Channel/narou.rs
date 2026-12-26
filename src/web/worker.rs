use std::collections::{HashMap, HashSet, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use super::push::PushServer;
use super::sort_state::sort_ids_from_records;
use crate::application::LibraryService;
use crate::compat::{
    configure_web_subprocess_command, load_active_locked_ids, load_local_setting_bool,
    load_local_setting_string,
};
use crate::db::with_database_mut;
use crate::progress::{WEB_PROGRESS_SCOPE_ENV, WS_LINE_PREFIX};
use crate::queue::{
    JobType, PersistentQueue, QueueExecutionSpec, QueueJob, QueueLane, WEBUI_MESSAGE_TEXT_META_KEY,
    WEBUI_MESSAGE_TYPE_META_KEY, WEBUI_UPDATE_START_MESSAGE_TYPE, extract_novel_ids,
};
use serde_yaml::Value;
use tokio::task::JoinHandle;

const MAX_FAILURE_DETAIL_LINES: usize = 8;
const MAX_FAILURE_DETAIL_CHARS: usize = 600;
const IDLE_EXTERNAL_QUEUE_POLL_SECS: u64 = 30;
/// 異なるサイトファミリーのダウンロードを同時に走らせる worker 数。
const PARALLEL_DOWNLOAD_WORKERS: usize = 2;
/// Detail substrings that mark a job outcome as a *permanent* failure which
/// must not be retried even when retries remain. Matching is case-insensitive.
const PERMANENT_FAILURE_KEYWORDS: &[&str] = &[
    "not found",
    "invalid argument",
    "invalidargument",
    "no such file",
    "permanent failure",
    "永久失敗",
    "恒久失敗",
];

/// Outcome of a failed-job transition: when `scheduled` is `true`, the worker
/// has already pushed the job back to the active pending queue with an
/// `available_at`; the broadcast step will emit `queue_retry`. Otherwise the
/// job has been moved to the failed history and `queue_failed` is broadcast.
#[derive(Debug, Clone, Default)]
struct RetrySchedule {
    scheduled: bool,
    retry_count: u32,
    max_retries: u32,
    backoff_secs: i64,
    available_at: i64,
}

#[derive(Debug, Clone, Default)]
struct JobRunResult {
    outcome: JobOutcome,
    detail: Option<String>,
    exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum JobOutcome {
    #[default]
    Failed,
    Completed,
    Partial,
    Cancelled,
}

#[derive(Clone, Copy)]
enum WorkerLane {
    All,
    Default,
    Secondary,
}

// 型は application 層が所有する (native の外部ジョブ API アダプタも参照する
// ため)。ここでは既存の参照パス (`web::worker::JobOutcomeCapture`) を保つ。
pub use crate::application::job_status::{JobOutcomeCapture, JobProgressCapture};

#[derive(Clone)]
pub struct QueueWorkerContext {
    pub root_dir: PathBuf,
    pub queue: Arc<PersistentQueue>,
    pub push_server: Arc<PushServer>,
    pub library: Arc<LibraryService>,
    pub site_updates: Arc<dyn crate::application::SiteUpdateCapabilityProvider>,
    pub running_jobs: Arc<parking_lot::Mutex<Vec<QueueJob>>>,
    pub running_child_pids: Arc<parking_lot::Mutex<HashMap<String, u32>>>,
    pub cancelled_job_ids: Arc<parking_lot::Mutex<HashSet<String>>>,
    pub job_outcomes: JobOutcomeCapture,
    pub job_progress: JobProgressCapture,
}

pub fn start_queue_workers(
    workers: QueueWorkerContext,
    concurrency_enabled: bool,
) -> Vec<JoinHandle<()>> {
    let job_transition_lock = Arc::new(parking_lot::Mutex::new(()));
    // Only one idle lane may run SQLite maintenance at a time, and it must
    // stay out of the way while any job (same or another lane) is running:
    // maintenance takes an IMMEDIATE write transaction that child jobs would
    // otherwise wait on behind a busy_timeout.
    let maintenance_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lanes = if concurrency_enabled {
        // 異なるサイトのダウンロードを同時に走らせる。同一サイトファミリーは
        // pop 時の除外で直列化する (running_jobs の family を参照)。
        let mut lanes = Vec::new();
        let download_workers = PARALLEL_DOWNLOAD_WORKERS
            .min(crate::server_profile::effective_download_parallel())
            .max(1);
        for _ in 0..download_workers {
            lanes.push(WorkerLane::Default);
        }
        let convert_workers = crate::server_profile::effective_convert_parallel()
            .clamp(1, 4);
        for _ in 0..convert_workers {
            lanes.push(WorkerLane::Secondary);
        }
        lanes
    } else {
        vec![WorkerLane::All]
    };
    lanes
        .into_iter()
        .map(|lane| {
            start_queue_worker_for_lane(
                workers.clone(),
                Arc::clone(&job_transition_lock),
                Arc::clone(&maintenance_running),
                lane,
            )
        })
        .collect()
}

fn start_queue_worker_for_lane(
    workers: QueueWorkerContext,
    job_transition_lock: Arc<parking_lot::Mutex<()>>,
    maintenance_running: Arc<std::sync::atomic::AtomicBool>,
    lane: WorkerLane,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut recovery = crate::native::application::NativeRecoveryCursor::default();
        loop {
            let job = {
                let _guard = job_transition_lock.lock();
                let job = pop_next_job_concurrent(workers.queue.as_ref(), lane, &workers.running_jobs);
                if let Some(job_ref) = job.as_ref() {
                    register_running_job(&workers.running_jobs, job_ref);
                }
                job
            };

            let Some(job) = job else {
                tokio::select! {
                    _ = workers.queue.wait_for_change() => {}
                    _ = tokio::time::sleep(Duration::from_secs(IDLE_EXTERNAL_QUEUE_POLL_SECS)) => {
                        if !workers.running_jobs.lock().is_empty()
                            || maintenance_running.compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::AcqRel,
                                std::sync::atomic::Ordering::Acquire,
                            ).is_err()
                        {
                            continue;
                        }
                        match tokio::task::spawn_blocking(move || {
                            let result = crate::native::application::recover_maintenance(&mut recovery);
                            (recovery, result)
                        }).await {
                            Ok((cursor, result)) => {
                                recovery = cursor;
                                if let Err(error) = result { eprintln!("Native cleanup deferred: {error}"); }
                            }
                            Err(error) => {
                                recovery = crate::native::application::NativeRecoveryCursor::default();
                                eprintln!("Native cleanup worker failed: {error}");
                            }
                        }
                        maintenance_running.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                continue;
            };
            workers.push_server.broadcast_raw(narou_rs::application::push_events::queue_start(&job.id));
            let workers_for_run = workers.clone();
            let job_for_run = job.clone();
            let mut result =
                tokio::task::spawn_blocking(move || execute_job(&workers_for_run, &job_for_run))
                    .await
                    .unwrap_or_default();

            // Refresh in-memory database from disk (subprocess may have modified it)
            if let Err(e) = with_database_mut(|db| db.refresh()) {
                workers
                    .push_server
                    .broadcast_error(&format!("データベースの更新に失敗しました: {}", e));
            }

            // Save acquisition observations before exposing completion. A retry
            // keeps the same job id and must retain earlier fetched episodes.
            let reports = workers.job_outcomes.lock().remove(&job.id).unwrap_or_default();
            workers.job_progress.lock().remove(&job.id);
            let detail = match result.outcome {
                JobOutcome::Completed => None,
                JobOutcome::Cancelled => Some("cancelled".to_string()),
                _ => Some(result.detail.clone().unwrap_or_else(|| failure_reason(&result))),
            };
            if let Err(error) = workers.queue.record_execution_details(&job.id, reports, detail.as_deref()) {
                workers.push_server.broadcast_error(&format!("ジョブ結果の保存に失敗しました: {error}"));
                result.outcome = JobOutcome::Failed;
                result.detail = Some(format!("ジョブ結果の保存に失敗しました: {error}"));
            }

            let (queue_result, retry_scheduled) = {
                let _guard = job_transition_lock.lock();
                let mut retry_scheduled = RetrySchedule::default();
                let result = match result.outcome {
                    JobOutcome::Completed => workers.queue.complete(&job.id),
                    JobOutcome::Partial => workers.queue.partial(&job.id),
                    JobOutcome::Cancelled => workers.queue.cancel(&job.id),
                    JobOutcome::Failed => {
                        if should_retry_job(&result, &job) {
                            let schedule = load_retry_backoff_schedule();
                            let backoff_secs =
                                compute_retry_backoff_secs(job.retry_count, &schedule);
                            let available_at = chrono::Utc::now().timestamp() + backoff_secs;
                            match workers.queue.requeue(&job.id, Some(available_at)) {
                                Ok(true) => {
                                    retry_scheduled = RetrySchedule {
                                        scheduled: true,
                                        retry_count: job.retry_count + 1,
                                        max_retries: job.max_retries,
                                        backoff_secs,
                                        available_at,
                                    };
                                    Ok(())
                                }
                                Ok(false) => {
                                    // Lost the running slot to a concurrent worker; treat as
                                    // a permanent failure for this attempt.
                                    workers.queue.fail(&job.id)
                                }
                                Err(error) => Err(error),
                            }
                        } else {
                            workers.queue.fail(&job.id)
                        }
                    }
                };
                unregister_running_job(&workers.running_jobs, &job.id);
                (result, retry_scheduled)
            };

            match result.outcome {
                JobOutcome::Completed => {
                    let _ = queue_result;
                    workers
                        .push_server
                        .broadcast_event("queue_complete", &job.id);
                }
                JobOutcome::Partial => {
                    let _ = queue_result;
                    let mut data = serde_json::json!({ "job_id": job.id });
                    if let Some(exit_code) = result.exit_code {
                        data["exit_code"] = serde_json::json!(exit_code);
                    }
                    workers.push_server.broadcast_raw(serde_json::json!({
                        "type": "queue_partial",
                        "data": data,
                    }));
                }
                JobOutcome::Cancelled => {
                    let _ = queue_result;
                    workers.push_server.broadcast_raw(serde_json::json!({
                        "type": "queue_cancelled",
                        "data": { "job_id": job.id },
                    }));
                }
                JobOutcome::Failed => {
                    let _ = queue_result;
                    if retry_scheduled.scheduled {
                        workers.push_server.broadcast_raw(serde_json::json!({
                            "type": "queue_retry",
                            "data": {
                                "job_id": job.id,
                                "retry_count": retry_scheduled.retry_count,
                                "max_retries": retry_scheduled.max_retries,
                                "backoff_secs": retry_scheduled.backoff_secs,
                                "available_at": retry_scheduled.available_at,
                                "reason": failure_reason(&result),
                            },
                        }));
                    } else {
                        let mut data = serde_json::json!({
                            "job_id": job.id,
                            "reason": failure_reason(&result),
                        });
                        if load_local_setting_bool("webui.debug-mode")
                            && let Some(detail) = result.detail.as_deref()
                        {
                            data["detail"] = serde_json::Value::String(detail.to_string());
                        }
                        workers.push_server.broadcast_raw(serde_json::json!({
                            "type": "queue_failed",
                            "data": data,
                        }));
                    }
                }
            }
            clear_progress_for_job(&workers.push_server, &job.id);
            if should_reload_table_after_job(workers.queue.as_ref(), &workers.running_jobs) {
                workers.push_server.broadcast_event("table.reload", "");
                workers.push_server.broadcast_event("tag.updateCanvas", "");
            }
            workers
                .push_server
                .broadcast_event("notification.queue", "");
        }
    })
}

#[cfg(test)]
fn pop_next_job(queue: &PersistentQueue, lane: WorkerLane) -> Option<QueueJob> {
    let busy = load_active_locked_ids(LOCK_MAX_AGE).unwrap_or_default();
    pop_next_job_excluding(queue, lane, &busy, &HashSet::new())
}

/// 同時実行 worker 用。実行中ジョブのサイトファミリーと小説ロックを見て、
/// 異なるファミリーだけを pop する。
fn pop_next_job_concurrent(
    queue: &PersistentQueue,
    lane: WorkerLane,
    running_jobs: &parking_lot::Mutex<Vec<QueueJob>>,
) -> Option<QueueJob> {
    let busy = load_active_locked_ids(LOCK_MAX_AGE).unwrap_or_default();
    let families = running_site_families(running_jobs);
    pop_next_job_excluding(queue, lane, &busy, &families)
}

fn pop_next_job_excluding(
    queue: &PersistentQueue,
    lane: WorkerLane,
    busy: &HashSet<i64>,
    busy_families: &HashSet<String>,
) -> Option<QueueJob> {
    match lane {
        WorkerLane::All => queue.pop(),
        WorkerLane::Default | WorkerLane::Secondary => {
            let target_lane = match lane {
                WorkerLane::Default => QueueLane::Default,
                _ => QueueLane::Secondary,
            };
            // 判定は「対象一覧」ではなく、実行中の子が今まさに触っている小説で行う
            // (`lock.yaml`)。全作品更新の最中でも、別の小説の変換は並行できる。
            queue.pop_for_lane_excluding(target_lane, |candidate| {
                job_conflicts_with_running(candidate, busy)
                    || site_family_conflicts(job_site_family(candidate), busy_families)
            })
        }
    }
}

/// 対象が特定のサイトに紐づかないジョブ (全作品更新など) を表す。
const UNKNOWN_SITE_FAMILY: &str = "__all_sites__";

fn running_site_families(running_jobs: &parking_lot::Mutex<Vec<QueueJob>>) -> HashSet<String> {
    running_jobs
        .lock()
        .iter()
        .map(|job| {
            job_site_family(job).unwrap_or_else(|| UNKNOWN_SITE_FAMILY.to_string())
        })
        .collect()
}

fn site_family_conflicts(candidate: Option<String>, busy: &HashSet<String>) -> bool {
    if busy.is_empty() {
        return false;
    }
    // 対象が不明なジョブは全サイトに触れ得るため、実行中が 1 つでもあれば待つ。
    if busy.contains(UNKNOWN_SITE_FAMILY) {
        return true;
    }
    match candidate {
        Some(family) => busy.contains(&family),
        None => true,
    }
}

fn job_site_family(job: &QueueJob) -> Option<String> {
    let target = job.target.trim();
    if target.contains("://")
        && let Ok(url) = url::Url::parse(target)
        && let Some(host) = url.host_str()
    {
        return Some(site_family_for_domain(host));
    }
    let novels = crate::native::novel_repository::NativeNovelRepository::new();
    for id in extract_novel_ids(target) {
        if let Ok(Some(record)) = novels.get_sync(id.into())
            && let Some(domain) = record.domain.as_deref().filter(|domain| !domain.is_empty())
        {
            return Some(site_family_for_domain(domain));
        }
    }
    None
}

fn site_family_for_domain(domain: &str) -> String {
    let domain = domain.trim().to_ascii_lowercase();
    let settings = narou_rs::downloader::site_setting::effective_site_settings();
    settings
        .iter()
        .find(|setting| setting.domain.eq_ignore_ascii_case(&domain))
        .map(|setting| setting.download_site_family())
        .unwrap_or_else(|| crate::platform::site_family(&domain))
}

/// How long a `lock.yaml` entry is trusted without being refreshed.
const LOCK_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Decide whether `candidate` should be skipped because a running child
/// process holds the same novel.
///
/// Children (`convert`, `download`, `update`) announce the novel they are
/// working on in `.narou/lock.yaml` via [`crate::compat::NovelLockGuard`];
/// `pop_next_job` reads that file through
/// [`crate::compat::load_active_locked_ids`]. Judging by the job's own target
/// list instead made a whole-library update block every conversion until it
/// finished, which is why the exclusion consults the child's lock, not the
/// target list.
///
/// Jobs without a numeric novel ID in their target (e.g. `AutoUpdate`,
/// `Backup`, `--backup-bookmark`, `tag:modified`) never trigger the lock so
/// broadcasts and tag-wide operations can still proceed.
fn job_conflicts_with_running(candidate: &QueueJob, busy_novels: &HashSet<i64>) -> bool {
    let candidate_ids = extract_novel_ids(&candidate.target);
    candidate_ids
        .iter()
        .any(|id| busy_novels.contains(id))
}

fn register_running_job(running_jobs: &parking_lot::Mutex<Vec<QueueJob>>, job: &QueueJob) {
    let mut guard = running_jobs.lock();
    guard.retain(|existing| existing.id != job.id);
    guard.push(job.clone());
}

fn unregister_running_job(running_jobs: &parking_lot::Mutex<Vec<QueueJob>>, job_id: &str) {
    running_jobs.lock().retain(|job| job.id != job_id);
}

fn should_reload_table_after_job(
    queue: &PersistentQueue,
    running_jobs: &parking_lot::Mutex<Vec<QueueJob>>,
) -> bool {
    match load_local_setting_string("webui.table.reload-timing")
        .as_deref()
        .unwrap_or("every")
    {
        "queue" => queue.active_pending_count() == 0 && running_jobs.lock().is_empty(),
        _ => true,
    }
}

fn clear_progress_for_job(push_server: &Arc<PushServer>, job_id: &str) {
    for target_console in ["stdout", "stdout2"] {
        push_server.broadcast_raw(serde_json::json!({
            "type": "progressbar.clear",
            "data": { "scope": job_id },
            "target_console": target_console,
        }));
    }
}
fn execute_job(workers: &QueueWorkerContext, job: &QueueJob) -> JobRunResult {
    // `webui.debug-mode` の詳細ログをこのジョブの間だけ有効にする (子プロセス
    // 側でも `commands::convert` などが自前で有効化する)。
    crate::application::debug::set_enabled(load_local_setting_bool("webui.debug-mode"));
    let QueueWorkerContext {
        root_dir,
        queue,
        push_server,
        library,
        site_updates,
        running_child_pids: running_pids,
        ..
    } = workers;
    if matches!(job.job_type, JobType::AutoUpdate) {
        let success = crate::web::scheduler::execute_auto_update(
            root_dir,
            Arc::clone(push_server),
            &job.id,
            Arc::clone(running_pids),
            library.as_ref(),
            site_updates.as_ref(),
        );
        return JobRunResult {
            outcome: if success {
                JobOutcome::Completed
            } else {
                JobOutcome::Failed
            },
            detail: None,
            exit_code: None,
        };
    }

    let target_console = console_target_for_job(job.job_type);
    let Ok(exe) = std::env::current_exe() else {
        push_server.broadcast_echo("エラー: 実行ファイルパスを取得できません", target_console);
        return JobRunResult {
            outcome: JobOutcome::Failed,
            detail: Some("エラー: 実行ファイルパスを取得できません".to_string()),
            exit_code: None,
        };
    };

    let spec = queue.execution_spec(&job.id);
    if let Some(spec) = spec.as_ref()
        && spec.cmd == "update_general_lastup"
    {
        return execute_update_general_lastup_job(workers, &exe, spec, &job.id, target_console);
    }

    let mut command = new_web_subprocess_command(&exe, root_dir, &job.id);
    if let Some(origin) = spec.as_ref().and_then(|spec| execution_spec_meta_string(spec, "write_origin")) {
        command.env("NAROU_RS_WRITE_ORIGIN", origin);
    }

    if let Some(spec) = spec {
        match spec.cmd.as_str() {
            "download" => {
                command.arg("download");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "download_force" => {
                command.arg("download").arg("--force");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "update" => {
                command.arg("update");
                append_update_args(&mut command, push_server, target_console, &spec);
            }
            "update_by_tag" => {
                command.arg("update");
                append_update_by_tag_args(&mut command, &spec);
            }
            "convert" => {
                let (targets, device) = match convert_targets_and_device(&spec) {
                    Ok(value) => value,
                    Err(message) => {
                        push_server.broadcast_echo(&message, target_console);
                        return JobRunResult {
                            outcome: JobOutcome::Failed,
                            detail: Some(message),
                            exit_code: None,
                        };
                    }
                };
                command.arg("convert").arg("--no-open");
                for target in targets {
                    command.arg(target);
                }
                if let Some(device) = device {
                    command.env("NAROU_RS_WEB_DEVICE", device);
                }
            }
            "send" => {
                command.arg("send");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "backup_bookmark" => {
                command.arg("send").arg("--backup-bookmark");
            }
            "backup" => {
                command.arg("backup");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "mail" => {
                command.arg("mail");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "freeze" => {
                command.arg("freeze");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "remove" => {
                command.arg("remove");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "inspect" => {
                command.arg("inspect");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "diff" => {
                if spec.args.is_empty() {
                    push_server.broadcast_echo("diff task has no arguments", target_console);
                    return JobRunResult {
                        outcome: JobOutcome::Failed,
                        detail: Some("diff task has no arguments".to_string()),
                        exit_code: None,
                    };
                }
                return execute_diff_job(workers, &exe, &spec.args, &job.id, target_console);
            }
            "diff_clean" => {
                command.arg("diff").arg("--clean");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "setting_burn" => {
                command.arg("setting").arg("--burn");
                for arg in spec.args {
                    command.arg(arg);
                }
            }
            "auto_update" => unreachable!(),
            unsupported => {
                push_server.broadcast_echo(
                    &format!("未対応の復元キューコマンドです: {}", unsupported),
                    target_console,
                );
                return JobRunResult {
                    outcome: JobOutcome::Failed,
                    detail: Some(format!("未対応の復元キューコマンドです: {}", unsupported)),
                    exit_code: None,
                };
            }
        }
    } else {
        match job.job_type {
            JobType::Download => {
                command.arg("download");
                for part in job.target.split('\t') {
                    if !part.is_empty() {
                        command.arg(part);
                    }
                }
            }
            JobType::Update => {
                command.arg("update");
                if !job.target.is_empty() {
                    let spec = QueueExecutionSpec {
                        cmd: "update".to_string(),
                        args: job
                            .target
                            .split('\t')
                            .map(|part| part.to_string())
                            .collect(),
                        meta: serde_yaml::Mapping::new(),
                    };
                    append_update_args(&mut command, push_server, target_console, &spec);
                }
            }
            JobType::Convert => {
                let (target, device) = match parse_convert_job_target(&job.target) {
                    Ok(value) => value,
                    Err(message) => {
                        push_server.broadcast_echo(&message, target_console);
                        return JobRunResult {
                            outcome: JobOutcome::Failed,
                            detail: Some(message),
                            exit_code: None,
                        };
                    }
                };
                command.arg("convert").arg("--no-open").arg(target);
                if let Some(device) = device {
                    command.env("NAROU_RS_WEB_DEVICE", device);
                }
            }
            JobType::Send => {
                command.arg("send").arg(&job.target);
            }
            JobType::Backup => {
                command.arg("backup").arg(&job.target);
            }
            JobType::Mail => {
                command.arg("mail");
                for part in job.target.split('\t') {
                    if !part.is_empty() {
                        command.arg(part);
                    }
                }
            }
            JobType::AutoUpdate => unreachable!(),
        }
    }
    spawn_and_stream_command(command, workers, &job.id, target_console)
}

fn new_web_subprocess_command(exe: &Path, root_dir: &Path, job_id: &str) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command
        .current_dir(root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_web_subprocess_command(&mut command);
    command.env(WEB_PROGRESS_SCOPE_ENV, job_id);
    command
}

fn execution_spec_meta_bool(spec: &QueueExecutionSpec, key: &str) -> bool {
    match spec.meta.get(Value::String(key.to_string())) {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => matches!(value.as_str(), "1" | "true" | "yes" | "on"),
        _ => false,
    }
}

fn execution_spec_meta_string(spec: &QueueExecutionSpec, key: &str) -> Option<String> {
    match spec.meta.get(Value::String(key.to_string())) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn execution_spec_update_start_message(spec: &QueueExecutionSpec) -> Option<String> {
    match (
        spec.meta
            .get(Value::String(WEBUI_MESSAGE_TYPE_META_KEY.to_string())),
        spec.meta
            .get(Value::String(WEBUI_MESSAGE_TEXT_META_KEY.to_string())),
    ) {
        (Some(Value::String(message_type)), Some(Value::String(message)))
            if message_type == WEBUI_UPDATE_START_MESSAGE_TYPE && !message.is_empty() =>
        {
            Some(message.clone())
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn execution_spec_meta_strings(spec: &QueueExecutionSpec, key: &str) -> Vec<String> {
    match spec.meta.get(Value::String(key.to_string())) {
        Some(Value::Sequence(values)) => values
            .iter()
            .filter_map(|value| match value {
                Value::String(value) if !value.is_empty() => Some(value.clone()),
                Value::Number(value) => Some(value.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn convert_targets_and_device(
    spec: &QueueExecutionSpec,
) -> Result<(Vec<String>, Option<String>), String> {
    let device = super::normalize_web_device_override(
        execution_spec_meta_string(spec, "device").as_deref(),
    )?;
    if device.is_some() {
        return Ok((spec.args.clone(), device));
    }
    if spec.args.len() > 1
        && let Some(last) = spec.args.last()
        && let Ok(Some(device)) = super::normalize_web_device_override(Some(last.as_str()))
    {
        return Ok((spec.args[..spec.args.len() - 1].to_vec(), Some(device)));
    }
    Ok((spec.args.clone(), None))
}

fn refresh_web_state(push_server: &Arc<PushServer>) {
    if let Err(e) = with_database_mut(|db| db.refresh()) {
        push_server.broadcast_error(&format!("DB更新エラー: {}", e));
    }
    push_server.broadcast_event("table.reload", "");
    push_server.broadcast_event("tag.updateCanvas", "");
}
fn execute_update_general_lastup_job(
    workers: &QueueWorkerContext,
    exe: &Path,
    spec: &QueueExecutionSpec,
    job_id: &str,
    target_console: &str,
) -> JobRunResult {
    let QueueWorkerContext {
        root_dir,
        push_server,
        library,
        ..
    } = workers;
    let mut command = new_web_subprocess_command(exe, root_dir, job_id);
    command.arg("update").arg("--gl");
    append_update_args(&mut command, push_server, target_console, spec);
    let result = spawn_and_stream_command(command, workers, job_id, target_console);
    if !matches!(result.outcome, JobOutcome::Completed | JobOutcome::Partial)
        || !execution_spec_meta_bool(spec, "update_modified")
    {
        return result;
    }

    refresh_web_state(push_server);
    push_server.broadcast_echo(
        "<span style=\"color:#d7ba7d\">modified タグの付いた小説を更新します</span>",
        target_console,
    );
    let modified_ids = current_modified_update_target_ids(library.as_ref());

    if modified_ids.is_empty() {
        push_server.broadcast_echo("modified タグの付いた小説はありません", target_console);
        return result;
    }

    let mut followup = new_web_subprocess_command(exe, root_dir, job_id);
    followup.arg("update");
    for id in modified_ids {
        followup.arg(id);
    }
    spawn_and_stream_command(followup, workers, job_id, target_console)
}

fn update_by_tag_update_args(spec: &QueueExecutionSpec) -> Vec<String> {
    let snapshot_ids = execution_spec_meta_strings(spec, "snapshot_ids");
    if !snapshot_ids.is_empty() {
        return snapshot_ids;
    }

    let mut args = Vec::new();
    if let Some(sort_key) = execution_spec_meta_string(spec, "sort_by") {
        args.push("--sort-by".to_string());
        args.push(sort_key);
    }
    args.extend(spec.args.clone());
    args
}

fn append_update_by_tag_args(command: &mut std::process::Command, spec: &QueueExecutionSpec) {
    for part in update_by_tag_update_args(spec) {
        if !part.is_empty() {
            command.arg(part);
        }
    }
}

fn current_modified_update_target_ids(library: &LibraryService) -> Vec<String> {
    let records = futures::executor::block_on(library.records()).unwrap_or_default();
    let ids = records
        .iter()
        .filter(|record| record.tags.iter().any(|tag| tag == "modified"))
        .map(|record| record.id)
        .collect::<Vec<_>>();
    sort_ids_from_records(&ids, &records, None, None)
        .into_iter()
        .map(|id| id.to_string())
        .collect()
}

fn append_update_args(
    command: &mut std::process::Command,
    push_server: &Arc<PushServer>,
    target_console: &str,
    spec: &QueueExecutionSpec,
) {
    if let Some(message) = execution_spec_update_start_message(spec) {
        push_server.broadcast_echo(
            &crate::application::messages::jobs::console_note(message),
            target_console,
        );
    }
    for part in &spec.args {
        if !part.is_empty() {
            command.arg(part);
        }
    }
}

fn execute_diff_job(
    workers: &QueueWorkerContext,
    exe: &Path,
    args: &[String],
    job_id: &str,
    target_console: &str,
) -> JobRunResult {
    let QueueWorkerContext {
        root_dir,
        push_server,
        ..
    } = workers;
    if args.len() < 2 {
        push_server.broadcast_echo("diff task is missing the diff number", target_console);
        return JobRunResult {
            outcome: JobOutcome::Failed,
            detail: Some("diff task is missing the diff number".to_string()),
            exit_code: None,
        };
    }
    let (ids, number) = args.split_at(args.len() - 1);
    let Some(number) = number.first() else {
        push_server.broadcast_echo("diff task is missing the diff number", target_console);
        return JobRunResult {
            outcome: JobOutcome::Failed,
            detail: Some("diff task is missing the diff number".to_string()),
            exit_code: None,
        };
    };
    let mut saw_failure = false;
    let mut saw_partial = false;
    let mut saw_cancelled = false;
    let mut details = Vec::new();
    for id in ids {
        let mut command = std::process::Command::new(exe);
        command
            .current_dir(root_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .arg("diff")
            .arg("--no-tool")
            .arg(id)
            .arg("--number")
            .arg(number);
        configure_web_subprocess_command(&mut command);
        command.env(WEB_PROGRESS_SCOPE_ENV, job_id);
        let result = spawn_and_stream_command(command, workers, job_id, target_console);
        match result.outcome {
            JobOutcome::Completed => {}
            JobOutcome::Partial => saw_partial = true,
            JobOutcome::Cancelled => saw_cancelled = true,
            JobOutcome::Failed => saw_failure = true,
        }
        if let Some(detail) = result.detail {
            details.push(detail);
        }
    }
    JobRunResult {
        outcome: if saw_cancelled {
            JobOutcome::Cancelled
        } else if saw_failure {
            JobOutcome::Failed
        } else if saw_partial {
            JobOutcome::Partial
        } else {
            JobOutcome::Completed
        },
        detail: summarize_failure_details(&details),
        exit_code: None,
    }
}

fn spawn_and_stream_command(
    mut command: std::process::Command,
    workers: &QueueWorkerContext,
    job_id: &str,
    target_console: &str,
) -> JobRunResult {
    let QueueWorkerContext {
        push_server,
        running_child_pids: running_pids,
        cancelled_job_ids,
        ..
    } = workers;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            push_server.broadcast_echo(&format!("プロセス起動失敗: {}", e), target_console);
            return JobRunResult {
                outcome: JobOutcome::Failed,
                detail: Some(format!("プロセス起動失敗: {}", e)),
                exit_code: None,
            };
        }
    };

    running_pids.lock().insert(job_id.to_string(), child.id());
    let recent_output = Arc::new(parking_lot::Mutex::new(VecDeque::new()));

    let stdout = child.stdout.take();
    let ps_out = Arc::clone(push_server);
    let stdout_target_console = target_console.to_string();
    let stdout_recent = Arc::clone(&recent_output);
    let stdout_outcomes = workers.job_outcomes.clone();
    let stdout_progress = workers.job_progress.clone();
    let stdout_job_id = job_id.to_string();
    let stdout_thread = std::thread::spawn(move || {
        if let Some(out) = stdout {
            let reader = std::io::BufReader::new(out);
            for line in reader.lines() {
                match line {
                    Ok(text) => {
                        if let Some(json_str) = text.strip_prefix(WS_LINE_PREFIX) {
                            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(json_str) {
                                if is_novel_refresh_event(&msg) {
                                    refresh_db_and_broadcast_table_reload(ps_out.as_ref());
                                    continue;
                                }
                                // `job.outcome` はブラウザへ流さず、外部 API
                                // の `results` 元データとしてだけ集約する。
                                capture_job_progress_event(&stdout_progress, &stdout_job_id, &msg);
                                if capture_job_outcome_event(&stdout_outcomes, &stdout_job_id, &msg) {
                                    continue;
                                }
                                let routed =
                                    route_structured_web_message(msg, &stdout_target_console);
                                ps_out.broadcast_raw(routed);
                            }
                        } else {
                            remember_failure_line(stdout_recent.as_ref(), &text);
                            ps_out.broadcast_echo(&text, &stdout_target_console);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });

    let stderr = child.stderr.take();
    let ps_err = Arc::clone(push_server);
    let stderr_target_console = target_console.to_string();
    let stderr_recent = Arc::clone(&recent_output);
    let stderr_thread = std::thread::spawn(move || {
        if let Some(err) = stderr {
            let reader = std::io::BufReader::new(err);
            for line in reader.lines() {
                match line {
                    Ok(text) => {
                        remember_failure_line(stderr_recent.as_ref(), &text);
                        ps_err.broadcast_echo(&text, &stderr_target_console);
                    }
                    Err(_) => break,
                }
            }
        }
    });

    let status = child.wait();
    running_pids.lock().remove(job_id);
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let cancelled = cancelled_job_ids.lock().remove(job_id);
    if cancelled {
        return JobRunResult {
            outcome: JobOutcome::Cancelled,
            detail: None,
            exit_code: status.ok().and_then(|value| value.code()),
        };
    }
    match status {
        Ok(status) => {
            let outcome = classify_job_outcome(&status);
            let exit_code = status.code();
            let detail = matches!(outcome, JobOutcome::Failed | JobOutcome::Partial)
                .then(|| summarize_failure_output(recent_output.as_ref()))
                .flatten();
            JobRunResult {
                outcome,
                detail,
                exit_code,
            }
        }
        Err(error) => JobRunResult {
            outcome: JobOutcome::Failed,
            detail: Some(format!("終了待機失敗: {}", error)),
            exit_code: None,
        },
    }
}

fn classify_job_outcome(status: &std::process::ExitStatus) -> JobOutcome {
    match status.code() {
        Some(0) => JobOutcome::Completed,
        Some(1..=127) => JobOutcome::Partial,
        _ => JobOutcome::Failed,
    }
}

fn remember_failure_line(lines: &parking_lot::Mutex<VecDeque<String>>, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "<hr>" || trimmed.starts_with('\u{2015}') {
        return;
    }

    let mut guard = lines.lock();
    if guard.back().is_some_and(|line| line == trimmed) {
        return;
    }
    guard.push_back(trimmed.to_string());
    if guard.len() > MAX_FAILURE_DETAIL_LINES {
        guard.pop_front();
    }
}

fn summarize_failure_output(lines: &parking_lot::Mutex<VecDeque<String>>) -> Option<String> {
    let entries: Vec<String> = lines.lock().iter().cloned().collect();
    summarize_failure_details(&entries)
}

fn summarize_failure_details(lines: &[String]) -> Option<String> {
    let mut text = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return None;
    }
    if text.chars().count() > MAX_FAILURE_DETAIL_CHARS {
        text = text
            .chars()
            .take(MAX_FAILURE_DETAIL_CHARS)
            .collect::<String>();
        text.push('…');
    }
    Some(text)
}

fn failure_reason(result: &JobRunResult) -> String {
    if let Some(detail) = result.detail.as_deref() {
        let reason = detail
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(detail)
            .trim();
        if !reason.is_empty() {
            return reason.to_string();
        }
    }
    match result.exit_code {
        Some(code) => format!("終了コード {}", code),
        None => "終了コード不明".to_string(),
    }
}

fn should_retry_job(result: &JobRunResult, job: &QueueJob) -> bool {
    is_transient_failure(result) && job.retry_count < job.max_retries
}

fn is_transient_failure(result: &JobRunResult) -> bool {
    if let Some(detail) = result.detail.as_deref() {
        let lower = detail.to_lowercase();
        for keyword in PERMANENT_FAILURE_KEYWORDS {
            if lower.contains(keyword) {
                return false;
            }
        }
    }
    true
}

/// `retry_count` 番目 (0-based) の再キューに使う待機秒数。
/// 共有実装: `crate::application::retry_policy::backoff_secs`。
fn compute_retry_backoff_secs(retry_count: u32, schedule: &[i64]) -> i64 {
    crate::application::retry_policy::backoff_secs(retry_count, schedule)
}

/// `queue.retry-backoff` 設定値の解釈。未設定・有効要素なしは既定スケジュール
/// (`crate::application::retry_policy::backoff_schedule_from_spec`)。
fn load_retry_backoff_schedule() -> Vec<i64> {
    crate::application::retry_policy::backoff_schedule_from_spec(
        crate::compat::load_local_setting_string(
            crate::application::retry_policy::RETRY_BACKOFF_KEY,
        )
        .as_deref(),
    )
}

fn console_target_for_job(job_type: JobType) -> &'static str {
    match job_type {
        JobType::Download | JobType::Update | JobType::AutoUpdate => "stdout",
        JobType::Convert | JobType::Send | JobType::Backup | JobType::Mail => {
            crate::native::non_external_console_target()
        }
    }
}

fn route_structured_web_message(
    mut message: serde_json::Value,
    target_console: &str,
) -> serde_json::Value {
    if target_console != "stdout"
        && message.get("target_console").is_none()
        && let Some(object) = message.as_object_mut()
    {
        object.insert(
            "target_console".to_string(),
            serde_json::Value::String(target_console.to_string()),
        );
    }
    message
}

/// Returns `true` for the per-novel refresh event emitted by child CLI
/// subprocesses (see [`crate::progress::emit_novel_refresh`]). The web server
/// reloads its DB cache and broadcasts a `table.reload` so the UI reflects
/// per-novel state changes (e.g. modified-tag removal) the moment they happen.
pub(crate) fn is_novel_refresh_event(message: &serde_json::Value) -> bool {
    message
        .get("type")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t == "novel.refresh")
}


/// Consume one `job.outcome` structured event into the per-job in-memory
/// capture. Returns `true` when the message was an outcome event (so the
/// caller skips broadcasting it to browsers — it is internal detail for the
/// external API job status endpoint). Duplicate reports for the same novel
/// (retries, `--force` re-downloads in one job) replace the older entry.
fn capture_job_outcome_event(
    outcomes: &JobOutcomeCapture,
    job_id: &str,
    message: &serde_json::Value,
) -> bool {
    let kind = message.get("type").and_then(|value| value.as_str());
    let final_report = kind == Some(crate::application::job_status::JOB_OUTCOME_EVENT);
    if !final_report && kind != Some("job.section") {
        return false;
    }
    let Some(report_value) = message.get("data").and_then(|data| data.get("report")) else {
        return true;
    };
    let Ok(mut report) = serde_json::from_value::<crate::application::job_status::JobOutcomeReport>(
        report_value.clone(),
    ) else {
        return true;
    };
    let mut guard = outcomes.lock();
    let reports = guard.entry(job_id.to_string()).or_default();
    if final_report
        && let Some(observed) = reports.iter().find(|entry| entry.novel_id == report.novel_id)
    {
        // The terminal summary includes sections already observed in this
        // attempt; do not count those saves a second time.
        report.updated_count = report.updated_count.saturating_sub(observed.updated_count);
    }
    crate::application::job_status::merge_outcome(reports, report);
    true
}

/// Acquisition counts are independent of UI bars (which may switch to
/// conversion or use only the subset of episodes requiring a network fetch).
fn capture_job_progress_event(progress: &JobProgressCapture, job_id: &str, message: &serde_json::Value) {
    if message.get("type").and_then(|value| value.as_str()) != Some("job.section") {
        return;
    }
    let Some(data) = message.get("data") else { return; };
    let done = data.get("current").and_then(|value| value.as_u64()).unwrap_or(0);
    let total = data.get("total").and_then(|value| value.as_u64()).filter(|total| *total > 0);
    progress.lock().insert(job_id.to_string(), crate::application::job_status::JobProgressView::new(done, total));
}


pub(crate) fn refresh_db_and_broadcast_table_reload(push_server: &PushServer) {
    let _ = with_database_mut(|db| db.refresh());
    push_server.broadcast_event("table.reload", "");
    push_server.broadcast_event("tag.updateCanvas", "");
}

fn parse_convert_job_target(value: &str) -> Result<(&str, Option<String>), String> {
    let mut parts = value.splitn(2, '\t');
    let target = parts.next().unwrap_or(value);
    let device = super::normalize_web_device_override(parts.next())?;
    Ok((target, device))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;

    use super::{
        JobOutcome, JobRunResult, MAX_FAILURE_DETAIL_CHARS, MAX_FAILURE_DETAIL_LINES, WorkerLane,
        classify_job_outcome, compute_retry_backoff_secs,
        console_target_for_job, convert_targets_and_device, execution_spec_meta_bool,
        execution_spec_meta_string, execution_spec_meta_strings, failure_reason,
        is_transient_failure, job_conflicts_with_running, parse_convert_job_target, pop_next_job,
        remember_failure_line, route_structured_web_message, should_retry_job,
        site_family_conflicts, summarize_failure_details, update_by_tag_update_args,
        UNKNOWN_SITE_FAMILY,
    };
    use crate::application::retry_policy::{parse_backoff_spec, parse_backoff_value};
    use crate::queue::{JobType, PersistentQueue, QueueJob};
    use std::collections::HashSet;

    #[test]
    fn v2_capture_keeps_new_sections_without_double_counting_terminal_summary() {
        let outcomes = super::JobOutcomeCapture::default();
        let report = serde_json::json!({
            "novel_id": 7, "title": "題名", "status": "partial",
            "new_sections": [{"index":"2","subtitle":"第二話"}],
            "total_sections": 2, "updated_count": 1,
        });
        assert!(super::capture_job_outcome_event(&outcomes, "job", &serde_json::json!({
            "type":"job.section", "data":{"report":report},
        })));
        let mut finished = report;
        finished["status"] = serde_json::json!("ok");
        assert!(super::capture_job_outcome_event(&outcomes, "job", &serde_json::json!({
            "type":"job.outcome", "data":{"report":finished},
        })));
        let guard = outcomes.lock();
        let report = &guard["job"][0];
        assert_eq!(report.updated_count, 1);
        assert_eq!(report.status, "ok");
        assert_eq!(report.new_sections[0].index, "2");
    }

    #[test]
    fn v2_progress_keeps_episode_counts_when_conversion_starts_or_bar_clears() {
        let progress = super::JobProgressCapture::default();
        for (kind, topic, current, total) in [
            ("job.section", "update", 3, 5),
            ("progressbar.clear", "update", 0, 0),
            ("progressbar.step", "convert", 1, 100),
        ] {
            super::capture_job_progress_event(&progress, "job", &serde_json::json!({
                "type":kind, "data":{"topic":topic,"scope":"job:novel","current":current,"total":total},
            }));
        }
        let guard = progress.lock();
        assert_eq!(guard["job"].done, 3);
        assert_eq!(guard["job"].total, Some(5));
    }

    #[test]
    fn parse_convert_job_target_splits_device_override() {
        assert_eq!(
            parse_convert_job_target("1\tkindle").unwrap(),
            ("1", Some("kindle".to_string()))
        );
        assert_eq!(parse_convert_job_target("1").unwrap(), ("1", None));
    }

    #[test]
    fn parse_convert_job_target_rejects_invalid_device_override() {
        assert!(parse_convert_job_target("1\tunknown").is_err());
    }

    #[test]
    fn convert_targets_and_device_reads_batched_targets_and_meta_override() {
        let mut meta = serde_yaml::Mapping::new();
        meta.insert(
            serde_yaml::Value::String("device".to_string()),
            serde_yaml::Value::String("kindle".to_string()),
        );
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "convert".to_string(),
            args: vec!["1".to_string(), "2".to_string()],
            meta,
        };
        assert_eq!(
            convert_targets_and_device(&spec).unwrap(),
            (
                vec!["1".to_string(), "2".to_string()],
                Some("kindle".to_string())
            )
        );
    }

    #[test]
    fn convert_targets_and_device_keeps_numeric_last_arg_as_target() {
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "convert".to_string(),
            args: vec!["1".to_string(), "2".to_string()],
            meta: serde_yaml::Mapping::new(),
        };
        assert_eq!(
            convert_targets_and_device(&spec).unwrap(),
            (vec!["1".to_string(), "2".to_string()], None)
        );
    }

    #[test]
    fn convert_targets_and_device_reads_legacy_trailing_device() {
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "convert".to_string(),
            args: vec!["1".to_string(), "kindle".to_string()],
            meta: serde_yaml::Mapping::new(),
        };
        assert_eq!(
            convert_targets_and_device(&spec).unwrap(),
            (vec!["1".to_string()], Some("kindle".to_string()))
        );
    }

    #[test]
    fn console_target_splits_external_site_jobs_from_local_jobs() {
        assert_eq!(console_target_for_job(JobType::Download), "stdout");
        assert_eq!(console_target_for_job(JobType::Update), "stdout");
        assert_eq!(console_target_for_job(JobType::AutoUpdate), "stdout");
        assert_eq!(
            console_target_for_job(JobType::Convert),
            crate::native::non_external_console_target()
        );
        assert_eq!(
            console_target_for_job(JobType::Send),
            crate::native::non_external_console_target()
        );
        assert_eq!(
            console_target_for_job(JobType::Backup),
            crate::native::non_external_console_target()
        );
        assert_eq!(
            console_target_for_job(JobType::Mail),
            crate::native::non_external_console_target()
        );
    }

    #[test]
    fn job_conflict_blocks_only_the_novel_a_running_child_holds() {
        let convert_for_12 = QueueJob {
            id: "convert".to_string(),
            job_type: JobType::Convert,
            target: "12\tkindle".to_string(),
            created_at: 0,
            retry_count: 0,
            max_retries: 3,
            available_at: None,
        };
        let convert_for_13 = QueueJob {
            target: "13".to_string(),
            ..convert_for_12.clone()
        };
        let backup = QueueJob {
            target: "--backup-bookmark".to_string(),
            ..convert_for_12.clone()
        };

        let busy_12: HashSet<i64> = [12].into_iter().collect();
        assert!(job_conflicts_with_running(&convert_for_12, &busy_12));
        assert!(!job_conflicts_with_running(&convert_for_13, &busy_12));
        // 数値 ID を持たないジョブ (バックアップ等) は常に通す。
        assert!(!job_conflicts_with_running(&backup, &busy_12));
        assert!(!job_conflicts_with_running(&convert_for_12, &HashSet::new()));
    }

    /// A running child announces the novel it works on in `.narou/lock.yaml`.
    /// A convert for that novel waits, while a convert for another novel pops
    /// immediately — an `update` covering the whole library no longer blocks
    /// every conversion.
    #[test]
    fn site_family_exclusion_parallelizes_other_sites_and_serializes_same_site() {
        let mut busy = HashSet::new();
        assert!(!site_family_conflicts(Some("kakuyomu.jp".into()), &busy));
        busy.insert("syosetu.com".to_string());
        assert!(site_family_conflicts(Some("syosetu.com".into()), &busy));
        assert!(!site_family_conflicts(Some("kakuyomu.jp".into()), &busy));
        // An all-library job may touch any site, so it waits for everything.
        busy.insert(UNKNOWN_SITE_FAMILY.to_string());
        assert!(site_family_conflicts(Some("kakuyomu.jp".into()), &busy));
        // A job with no resolved site also waits while anything runs.
        let busy = HashSet::from(["kakuyomu.jp".to_string()]);
        assert!(site_family_conflicts(None, &busy));
    }

    #[test]
    fn pop_next_job_defers_only_novels_a_child_holds() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.9f %:z");
        std::fs::write(
            temp.path().join(".narou").join("lock.yaml"),
            format!("12: {now}\n"),
        )
        .unwrap();

        let queue = PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap();
        queue.push(JobType::Convert, "12").unwrap();
        queue.push(JobType::Convert, "99").unwrap();

        let first = pop_next_job(&queue, WorkerLane::Secondary)
            .expect("未ロックの小説 99 の変換は即実行できる");
        assert_eq!(first.target, "99");
        assert!(
            pop_next_job(&queue, WorkerLane::Secondary).is_none(),
            "実行中の子が握っている小説 12 の変換は待つ"
        );
        assert_eq!(queue.active_pending_count(), 1);
    }

    /// A leftover entry from a killed child must not block a novel forever.
    #[test]
    fn pop_next_job_ignores_stale_lock_entries() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let old = (chrono::Local::now() - chrono::Duration::hours(2))
            .format("%Y-%m-%d %H:%M:%S%.9f %:z");
        std::fs::write(
            temp.path().join(".narou").join("lock.yaml"),
            format!("12: {old}\n"),
        )
        .unwrap();

        let queue = PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap();
        queue.push(JobType::Convert, "12").unwrap();

        let popped = pop_next_job(&queue, WorkerLane::Secondary);
        assert!(popped.is_some(), "古いロックは無視する");
        assert_eq!(popped.unwrap().target, "12");
    }

    #[test]
    fn route_structured_web_message_adds_target_console() {
        let message = serde_json::json!({
            "type": "progressbar.init",
            "data": { "topic": "convert" }
        });
        let routed = route_structured_web_message(message, "stdout2");
        assert_eq!(routed["target_console"], "stdout2");
    }

    #[test]
    fn classify_job_outcome_distinguishes_complete_partial_and_failed() {
        assert_eq!(
            classify_job_outcome(&std::process::ExitStatus::from_raw(0)),
            JobOutcome::Completed
        );
        assert_eq!(
            classify_job_outcome(&std::process::ExitStatus::from_raw(exit_status_raw(1))),
            JobOutcome::Partial
        );
        assert_eq!(
            classify_job_outcome(&std::process::ExitStatus::from_raw(exit_status_raw(128))),
            JobOutcome::Failed
        );
    }

    #[cfg(unix)]
    fn exit_status_raw(code: i32) -> i32 {
        code << 8
    }

    #[cfg(windows)]
    fn exit_status_raw(code: u32) -> u32 {
        code
    }

    #[test]
    fn remember_failure_line_deduplicates_and_limits_recent_lines() {
        let lines = parking_lot::Mutex::new(std::collections::VecDeque::new());
        remember_failure_line(&lines, "first");
        remember_failure_line(&lines, "first");
        for index in 0..MAX_FAILURE_DETAIL_LINES {
            remember_failure_line(&lines, &format!("line-{index}"));
        }
        let collected: Vec<String> = lines.lock().iter().cloned().collect();
        assert_eq!(collected.len(), MAX_FAILURE_DETAIL_LINES);
        assert!(!collected.iter().any(|line| line == "first"));
        assert_eq!(collected.last().map(String::as_str), Some("line-7"));
    }

    #[test]
    fn summarize_failure_details_truncates_long_output() {
        let detail = summarize_failure_details(&["x".repeat(MAX_FAILURE_DETAIL_CHARS + 10)])
            .expect("detail");
        assert!(detail.ends_with('…'));
        assert!(detail.chars().count() <= MAX_FAILURE_DETAIL_CHARS + 1);
    }

    #[test]
    fn failure_reason_prefers_detail_then_exit_code() {
        assert_eq!(
            failure_reason(&super::JobRunResult {
                outcome: JobOutcome::Failed,
                detail: Some(" first line \nsecond line".to_string()),
                exit_code: Some(12),
            }),
            "first line"
        );
        assert_eq!(
            failure_reason(&super::JobRunResult {
                outcome: JobOutcome::Failed,
                detail: None,
                exit_code: Some(9),
            }),
            "終了コード 9"
        );
    }

    fn make_failed_result(detail: Option<&str>, exit_code: Option<i32>) -> JobRunResult {
        JobRunResult {
            outcome: JobOutcome::Failed,
            detail: detail.map(|value| value.to_string()),
            exit_code,
        }
    }

    #[test]
    fn is_transient_failure_treats_missing_detail_as_transient() {
        assert!(is_transient_failure(&make_failed_result(None, Some(128))));
        assert!(is_transient_failure(&make_failed_result(Some(""), Some(2))));
    }

    #[test]
    fn is_transient_failure_flags_permanent_keywords() {
        assert!(!is_transient_failure(&make_failed_result(
            Some("HTTP 404 Not Found"),
            None
        )));
        assert!(!is_transient_failure(&make_failed_result(
            Some("error: Invalid argument"),
            None
        )));
        assert!(!is_transient_failure(&make_failed_result(
            Some("恒久失敗: 認証情報が不正です"),
            None
        )));
        // Permanent keywords only match if they appear in the detail; a generic
        // network error must stay transient.
        assert!(is_transient_failure(&make_failed_result(
            Some("connection reset by peer"),
            None
        )));
    }

    #[test]
    fn compute_retry_backoff_secs_indexes_schedule_and_clamps_tail() {
        let schedule = [60, 300, 900];
        assert_eq!(compute_retry_backoff_secs(0, &schedule), 60);
        assert_eq!(compute_retry_backoff_secs(1, &schedule), 300);
        assert_eq!(compute_retry_backoff_secs(2, &schedule), 900);
        // retry_count beyond schedule length uses the last entry.
        assert_eq!(compute_retry_backoff_secs(5, &schedule), 900);
    }

    #[test]
    fn compute_retry_backoff_secs_falls_back_when_schedule_empty() {
        let empty: [i64; 0] = [];
        assert_eq!(compute_retry_backoff_secs(0, &empty), 60);
    }

    #[test]
    fn parse_backoff_value_handles_units() {
        assert_eq!(parse_backoff_value("30"), Some(30));
        assert_eq!(parse_backoff_value("1m"), Some(60));
        assert_eq!(parse_backoff_value("5m"), Some(300));
        assert_eq!(parse_backoff_value("2H"), Some(7_200));
        assert_eq!(parse_backoff_value(" 45s "), Some(45));
        assert_eq!(parse_backoff_value(""), None);
        assert_eq!(parse_backoff_value("-5"), None);
        assert_eq!(parse_backoff_value("abc"), None);
    }

    #[test]
    fn parse_backoff_spec_splits_csv() {
        assert_eq!(parse_backoff_spec("30,1m,2h"), vec![30, 60, 7_200]);
        assert_eq!(parse_backoff_spec("  10s , 5m , 15m  "), vec![10, 300, 900]);
        assert_eq!(parse_backoff_spec(""), Vec::<i64>::new());
    }

    #[test]
    fn should_retry_job_combines_transient_and_retry_budget() {
        let transient = make_failed_result(Some("connection reset"), Some(128));
        let permanent = make_failed_result(Some("HTTP 404 Not Found"), None);

        let mut job = QueueJob {
            id: "j1".to_string(),
            job_type: JobType::Download,
            target: "1".to_string(),
            created_at: 0,
            retry_count: 0,
            max_retries: 3,
            available_at: None,
        };
        assert!(should_retry_job(&transient, &job));
        assert!(!should_retry_job(&permanent, &job));

        job.retry_count = 3;
        assert!(!should_retry_job(&transient, &job));
    }

    #[test]
    fn execution_spec_meta_bool_accepts_boolean_and_string_values() {
        let mut bool_meta = serde_yaml::Mapping::new();
        bool_meta.insert(
            serde_yaml::Value::String("update_modified".to_string()),
            serde_yaml::Value::Bool(true),
        );
        let bool_spec = crate::queue::QueueExecutionSpec {
            cmd: "update_general_lastup".to_string(),
            args: Vec::new(),
            meta: bool_meta,
        };
        assert!(execution_spec_meta_bool(&bool_spec, "update_modified"));

        let mut string_meta = serde_yaml::Mapping::new();
        string_meta.insert(
            serde_yaml::Value::String("update_modified".to_string()),
            serde_yaml::Value::String("true".to_string()),
        );
        let string_spec = crate::queue::QueueExecutionSpec {
            cmd: "update_general_lastup".to_string(),
            args: Vec::new(),
            meta: string_meta,
        };
        assert!(execution_spec_meta_bool(&string_spec, "update_modified"));
        assert!(!execution_spec_meta_bool(&string_spec, "missing"));
        assert_eq!(
            execution_spec_meta_string(&string_spec, "update_modified").as_deref(),
            Some("true")
        );
    }

    #[test]
    fn execution_spec_meta_strings_accepts_string_sequences() {
        let mut meta = serde_yaml::Mapping::new();
        meta.insert(
            serde_yaml::Value::String("snapshot_ids".to_string()),
            serde_yaml::Value::Sequence(vec![
                serde_yaml::Value::String("12".to_string()),
                serde_yaml::Value::Number(serde_yaml::Number::from(34)),
            ]),
        );
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "update_by_tag".to_string(),
            args: Vec::new(),
            meta,
        };

        assert_eq!(
            execution_spec_meta_strings(&spec, "snapshot_ids"),
            vec!["12", "34"]
        );
        assert!(execution_spec_meta_strings(&spec, "missing").is_empty());
    }

    #[test]
    fn update_by_tag_args_use_snapshot_ids_like_selected_update() {
        let mut meta = serde_yaml::Mapping::new();
        meta.insert(
            serde_yaml::Value::String("snapshot_ids".to_string()),
            serde_yaml::Value::Sequence(vec![
                serde_yaml::Value::String("42".to_string()),
                serde_yaml::Value::String("9".to_string()),
            ]),
        );
        meta.insert(
            serde_yaml::Value::String("sort_by".to_string()),
            serde_yaml::Value::String("general_lastup".to_string()),
        );
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "update_by_tag".to_string(),
            args: vec!["tag:modified".to_string()],
            meta,
        };

        assert_eq!(update_by_tag_update_args(&spec), vec!["42", "9"]);
    }

    #[test]
    fn update_by_tag_args_fall_back_to_tag_selector_for_legacy_queue() {
        let mut meta = serde_yaml::Mapping::new();
        meta.insert(
            serde_yaml::Value::String("sort_by".to_string()),
            serde_yaml::Value::String("general_lastup".to_string()),
        );
        let spec = crate::queue::QueueExecutionSpec {
            cmd: "update_by_tag".to_string(),
            args: vec!["tag:modified".to_string()],
            meta,
        };

        assert_eq!(
            update_by_tag_update_args(&spec),
            vec!["--sort-by", "general_lastup", "tag:modified"]
        );
    }
}
