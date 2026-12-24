use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;
use std::process::{ChildStderr, ChildStdout, Stdio};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone, Utc};
use serde_yaml::{Number, Value};
use tokio::task::JoinHandle;
use crate::application::messages::jobs as job_msgs;
use crate::application::scheduler::{
    CatchUp, DstGap, WallClockZone, parse_auto_update_schedule,
};
use crate::application::{JobKind, JobRequest, JobService, SchedulerService};
use crate::compat::{
    configure_web_subprocess_command, load_local_setting_bool, load_local_setting_string,
    load_local_setting_value, record_is_frozen,
};
use crate::db;
use crate::db::inventory::{Inventory, InventoryScope};
use crate::progress::{WEB_PROGRESS_SCOPE_ENV, WS_LINE_PREFIX};
use crate::queue::{JobType, PersistentQueue, QueueJob};

use super::push::PushServer;
use super::sort_state::{current_sort_from_server_setting, normalize_sort_key, sort_column_key};

const AUTO_UPDATE_LAST_RUN_KEY: &str = "update.auto-schedule.last-run";

/// native は DST ギャップを +1 分ずつ繰り上げる (共有既定の `Skip` は使わない)。
const DST_GAP: DstGap = DstGap::RollForwardMinutes(1);

/// Start one resumable queueing pass per repair generation, including when
/// scheduled ordinary updates are disabled. Never fetch from the web startup.
pub fn start_body_repair_scheduler(
    queue: Arc<PersistentQueue>,
    library: Arc<crate::application::LibraryService>,
    push_server: Arc<PushServer>,
) -> JoinHandle<()> {
    use crate::downloader::site_setting::{site_repair_generation, effective_site_settings_shared, needs_automatic_site_repair};
    use crate::native::novel_repository::NativeNovelRepository;
    use crate::platform::{NovelFilter, NovelId, NovelRepository};

    #[derive(Default, serde::Deserialize, serde::Serialize)]
    #[serde(default)]
    struct RepairScan {
        generation: u64,
        cursor: Option<i64>,
        done: bool,
    }

    tokio::spawn(async move {
        const KEY: &str = "body_repair_scan";
        const PAGE_SIZE: usize = 16;
        let plan = async {
            let inventory = Inventory::with_default_root().map_err(|error| error.to_string())?;
            let mut scan: RepairScan = inventory.load(KEY, InventoryScope::Local).map_err(|error| error.to_string())?;
            let sites = effective_site_settings_shared();
            let generation = site_repair_generation(&sites);
            if generation == 0 || scan.generation > generation || (scan.generation == generation && scan.done) {
                return Ok::<(), String>(());
            }
            if scan.generation < generation {
                scan = RepairScan { generation, ..RepairScan::default() };
            }
            let repository = NativeNovelRepository::new();
            loop {
                if queue.pending_count() >= PAGE_SIZE * 2 {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    continue;
                }
                let ids = repository.scan_ids(&NovelFilter::all(), scan.cursor.map(NovelId), PAGE_SIZE)
                    .await.map_err(|error| error.to_string())?;
                let ids_raw: Vec<_> = ids.iter().map(|id| id.0).collect();
                let records = library.records_by_ids(&ids_raw).await.map_err(|error| error.to_string())?;
                let frozen = library.frozen_ids().await.map_err(|error| error.to_string())?;
                let jobs: Vec<_> = records.iter()
                    .filter(|record| !record_is_frozen(record, &frozen) && needs_automatic_site_repair(&sites, record))
                    .map(|record| (JobType::Update, record.id.to_string()))
                    .collect();
                if !jobs.is_empty() {
                    queue.push_batch(&jobs).map_err(|error| error.to_string())?;
                    push_server.broadcast_echo(&format!("既存作品の本文・挿絵の修復ジョブを {} 件登録しました。", jobs.len()), "stdout");
                    push_server.broadcast_event("notification.queue", "");
                }
                scan.cursor = ids.last().map(|id| id.0);
                scan.done = ids.len() < PAGE_SIZE;
                inventory.save(KEY, InventoryScope::Local, &scan).map_err(|error| error.to_string())?;
                if scan.done {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        };
        if let Err(error) = plan.await {
            tracing::warn!("本文・挿絵の修復ジョブを登録できませんでした: {error}");
        }
    })
}

pub fn start_auto_update_scheduler(
    scheduler: Arc<SchedulerService>,
    queue: Arc<PersistentQueue>,
    running_jobs: Arc<parking_lot::Mutex<Vec<QueueJob>>>,
    push_server: Arc<PushServer>,
) -> Option<JoinHandle<()>> {
    let enabled = load_local_setting_bool("update.auto-schedule.enable");
    let schedule_string = load_local_setting_string("update.auto-schedule")?;
    let schedule = match parse_auto_update_schedule(enabled, &schedule_string) {
        Ok(Some(schedule)) => schedule,
        Ok(None) => return None,
        Err(message) => {
            // eprintln 経由でも同じ文言を出す (headless 実行時に stderr へ残す)。
            eprintln!("{message}");
            push_server.broadcast_echo(&message, "stdout");
            return None;
        }
    };

    let zone = match load_schedule_timezone(&push_server) {
        Some(timezone) => WallClockZone::Iana(timezone),
        None => WallClockZone::Local,
    };
    // native の判断材料だけをここに残す: last-run は epoch 秒、DST ギャップは
    // +1 分丸め、last-run 未記録は catch-up しない (モードで共有層へ渡す)。
    let policy = scheduler.policy(enabled, schedule, Vec::new());
    let decision = scheduler.decide_with_modes(
        &policy,
        load_last_auto_update_run(),
        zone,
        DST_GAP,
        CatchUp::SingleMissed,
    );
    let catch_up_run = decision
        .missed_run
        .map(|missed| missed.with_timezone(&Local));
    Some(tokio::spawn(async move {
        if let Some(missed_run) = catch_up_run {
            run_scheduled_auto_update(
                queue.as_ref(),
                &running_jobs,
                push_server.as_ref(),
                missed_run,
                true,
            );
        }

        loop {
            let Some(next_run) = scheduler
                .next_run(&policy, zone, DST_GAP)
                .map(|next| next.with_timezone(&Local))
            else {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                continue;
            };

            sleep_until(next_run).await;
            run_scheduled_auto_update(
                queue.as_ref(),
                &running_jobs,
                push_server.as_ref(),
                next_run,
                false,
            );
        }
    }))
}

/// `update.auto-schedule.timezone` を IANA 名で解決する。
/// 未設定・空・不正値はローカルタイムゾーン (`None`) にフォールバックする。
fn load_schedule_timezone(push_server: &PushServer) -> Option<chrono_tz::Tz> {
    let name = load_local_setting_string("update.auto-schedule.timezone")?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    match name.parse::<chrono_tz::Tz>() {
        Ok(timezone) => Some(timezone),
        Err(_) => {
            let message =
                crate::application::messages::jobs::auto_update_timezone_invalid(name);
            eprintln!("{message}");
            push_server.broadcast_echo(&message, "stdout");
            None
        }
    }
}

pub fn start_or_restart_auto_update_scheduler(
    scheduler: Arc<SchedulerService>,
    queue: Arc<PersistentQueue>,
    running_jobs: Arc<parking_lot::Mutex<Vec<QueueJob>>>,
    push_server: Arc<PushServer>,
    scheduler_task: &parking_lot::Mutex<Option<JoinHandle<()>>>,
) -> bool {
    if let Some(task) = scheduler_task.lock().take() {
        task.abort();
    }

    let task = start_auto_update_scheduler(scheduler, queue, running_jobs, push_server);
    let started = task.is_some();
    *scheduler_task.lock() = task;
    started
}

fn run_scheduled_auto_update(
    queue: &PersistentQueue,
    running_jobs: &parking_lot::Mutex<Vec<QueueJob>>,
    push_server: &PushServer,
    scheduled_time: chrono::DateTime<Local>,
    catch_up: bool,
) {
    let now = Local::now();
    if let Err(message) = persist_last_auto_update_run(now) {
        push_server.broadcast_echo(
            &job_msgs::auto_update_last_run_save_failed(message),
            "stdout",
        );
    }

    let scheduled_at = scheduled_time.format("%Y/%m/%d %H:%M:%S");
    let heading = if catch_up {
        job_msgs::auto_update_catch_up(scheduled_at)
    } else {
        job_msgs::auto_update_scheduled(scheduled_at)
    };
    push_server.broadcast_echo(&heading, "stdout");

    match queue_auto_update_job_if_needed(queue, running_jobs) {
        Ok((job_id, true)) => {
            push_server.broadcast_echo(&job_msgs::auto_update_queued(job_id), "stdout");
            push_server.broadcast_event("notification.queue", "");
        }
        Ok((_, false)) => {
            push_server.broadcast_echo(job_msgs::auto_update_already_queued(), "stdout");
        }
        Err(message) => {
            push_server.broadcast_echo(
                &job_msgs::auto_update_enqueue_failed(message),
                "stdout",
            );
        }
    }
}

pub fn stop_auto_update_scheduler(scheduler_task: &parking_lot::Mutex<Option<JoinHandle<()>>>) {
    if let Some(task) = scheduler_task.lock().take() {
        task.abort();
    }
}

fn load_last_auto_update_run() -> Option<DateTime<Utc>> {
    let timestamp = match load_local_setting_value(AUTO_UPDATE_LAST_RUN_KEY)? {
        Value::Number(value) => value.as_i64()?,
        Value::String(text) => text.parse::<i64>().ok()?,
        _ => return None,
    };
    Utc.timestamp_opt(timestamp, 0).single()
}

fn persist_last_auto_update_run(timestamp: DateTime<Local>) -> Result<(), String> {
    crate::db::settings::update(crate::setting_core::SettingScope::Local, |settings| {
        settings.insert(
            AUTO_UPDATE_LAST_RUN_KEY.to_string(),
            Value::Number(Number::from(timestamp.timestamp())),
        );
        Ok(())
    })
    .map_err(|e| e.to_string())
}

async fn sleep_until(target_time: chrono::DateTime<Local>) {
    loop {
        let now = Local::now();
        if now >= target_time {
            break;
        }

        let remaining = (target_time - now).num_seconds().max(1) as u64;
        tokio::time::sleep(Duration::from_secs(remaining.min(60))).await;
    }
}

pub fn execute_auto_update(
    root_dir: &Path,
    push_server: Arc<PushServer>,
    job_id: &str,
    running_pids: Arc<parking_lot::Mutex<HashMap<String, u32>>>,
    library: &crate::application::LibraryService,
    site_updates: &dyn crate::application::SiteUpdateCapabilityProvider,
) -> bool {
    auto_update_echo(
        push_server.as_ref(),
        &job_msgs::auto_update_running(Local::now().format("%Y/%m/%d %H:%M:%S")),
    );

    let sort_args = build_auto_update_sort_args(push_server.as_ref());
    if !run_update_phase(
        root_dir,
        &["--gl", "narou"],
        "なろうAPIによる更新確認",
        &push_server,
        job_id,
        &running_pids,
    ) {
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_failed("なろうAPI更新確認"),
        );
        return false;
    }

    let (modified_ids, other_ids) = collect_auto_update_target_ids(library, site_updates);
    if modified_ids.is_empty() {
        auto_update_echo(push_server.as_ref(), job_msgs::auto_update_no_modified());
    } else {
        auto_update_echo(push_server.as_ref(), &job_msgs::auto_update_modified_note());
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_modified(modified_ids.len()),
        );
        let mut args = sort_args.clone();
        args.extend(modified_ids.iter().map(String::as_str));
        if !run_update_phase(
            root_dir,
            &args,
            "modified タグ更新",
            &push_server,
            job_id,
            &running_pids,
        ) {
            auto_update_echo(
                push_server.as_ref(),
                &job_msgs::auto_update_failed("modified タグ更新"),
            );
            return false;
        }
    }

    if other_ids.is_empty() {
        auto_update_echo(push_server.as_ref(), job_msgs::auto_update_no_others());
    } else {
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_others(other_ids.len()),
        );
        let mut args = sort_args;
        args.extend(other_ids.iter().map(String::as_str));
        if !run_update_phase(
            root_dir,
            &args,
            "その他小説更新",
            &push_server,
            job_id,
            &running_pids,
        ) {
            auto_update_echo(
                push_server.as_ref(),
                &job_msgs::auto_update_failed("その他小説更新"),
            );
            return false;
        }
    }

    auto_update_echo(push_server.as_ref(), job_msgs::auto_update_completed());
    push_server.broadcast_event("table.reload", "");
    push_server.broadcast_event("tag.updateCanvas", "");
    true
}

fn build_auto_update_sort_args(push_server: &PushServer) -> Vec<&'static str> {
    let Some(sort_key) = read_auto_update_sort_key() else {
        auto_update_echo(push_server, job_msgs::auto_update_default_sort());
        return Vec::new();
    };

    auto_update_echo(
        push_server,
        &job_msgs::auto_update_sort_applied(sort_key),
    );
    vec!["--sort-by", sort_key]
}
fn read_auto_update_sort_key() -> Option<&'static str> {
    let inventory = Inventory::with_default_root().ok()?;
    let server_setting: Value = inventory
        .load("server_setting", InventoryScope::Global)
        .ok()?;
    auto_update_sort_key_from_value(&server_setting)
}

fn auto_update_sort_key_from_value(server_setting: &Value) -> Option<&'static str> {
    let current_sort = current_sort_from_server_setting(server_setting)?;
    let key = sort_column_key(&current_sort)?;
    normalize_sort_key(key)
}

fn collect_auto_update_target_ids(
    library: &crate::application::LibraryService,
    site_updates: &dyn crate::application::SiteUpdateCapabilityProvider,
) -> (Vec<String>, Vec<String>) {
    let records = futures::executor::block_on(library.records()).unwrap_or_default();
    let frozen_ids = futures::executor::block_on(library.frozen_ids()).unwrap_or_default();
    let modified_ids = records
        .iter()
        .filter(|record| record.tags.iter().any(|tag| tag == "modified"))
        .map(|record| record.id)
        .collect::<std::collections::BTreeSet<_>>();
    split_auto_update_target_ids(
        records.iter(),
        &modified_ids,
        &frozen_ids,
        |record| site_updates.supports_narou_api(&record.toc_url),
        |record| site_updates.allows_automatic_update(record),
    )
}

fn split_auto_update_target_ids<'a, I, F, G>(
    records: I,
    modified_ids: &std::collections::BTreeSet<i64>,
    frozen_ids: &std::collections::HashSet<i64>,
    mut api_supported: F,
    mut automatic_allowed: G,
) -> (Vec<String>, Vec<String>)
where
    I: IntoIterator<Item = &'a crate::db::NovelRecord>,
    F: FnMut(&crate::db::NovelRecord) -> bool,
    G: FnMut(&crate::db::NovelRecord) -> bool,
{
    let mut modified = Vec::new();
    let mut other = Vec::new();
    for record in records {
        if record_is_frozen(record, frozen_ids) || !automatic_allowed(record) {
            continue;
        }
        if modified_ids.contains(&record.id) {
            modified.push(record.id.to_string());
            continue;
        }
        if api_supported(record) {
            continue;
        }
        other.push(record.id.to_string());
    }
    (modified, other)
}

fn queue_auto_update_job_if_needed(
    queue: &PersistentQueue,
    running_jobs: &parking_lot::Mutex<Vec<QueueJob>>,
) -> std::result::Result<(String, bool), String> {
    let plan = JobService.plan(&JobRequest {
        kind: JobKind::AutoUpdate,
        targets: Vec::new(),
        options: Vec::new(),
    });
    if !plan.invalid.is_empty() || plan.plans.len() != 1 {
        return Err("自動アップデートジョブの計画に失敗しました".to_string());
    }

    if let Some(existing_id) = running_jobs
        .lock()
        .iter()
        .find(|job| matches!(job.job_type, JobType::AutoUpdate))
        .map(|job| job.id.clone())
    {
        return Ok((existing_id, false));
    }

    if let Some(existing_id) = queue
        .get_pending_tasks()
        .into_iter()
        .find(|job| matches!(job.job_type, JobType::AutoUpdate))
        .map(|job| job.id)
    {
        return Ok((existing_id, false));
    }

    queue
        .push(JobType::AutoUpdate, "")
        .map(|id| (id, true))
        .map_err(|e| e.to_string())
}

fn run_update_phase(
    root_dir: &Path,
    args: &[&str],
    label: &str,
    push_server: &Arc<PushServer>,
    job_id: &str,
    running_pids: &Arc<parking_lot::Mutex<HashMap<String, u32>>>,
) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_fatal(label, job_msgs::auto_update_fatal_no_exe()),
        );
        return false;
    };

    let mut command = std::process::Command::new(exe);
    command
        .current_dir(root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("update")
        .args(args);
    configure_web_subprocess_command(&mut command);
    command.env(WEB_PROGRESS_SCOPE_ENV, job_id);
    command.env(crate::application::site_definitions::AUTOMATIC_UPDATE_ENV, "1");

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            auto_update_echo(
                push_server.as_ref(),
                &job_msgs::auto_update_fatal(label, job_msgs::auto_update_fatal_spawn(e)),
            );
            return false;
        }
    };

    running_pids.lock().insert(job_id.to_string(), child.id());
    let stdout_thread = relay_child_stdout(child.stdout.take(), Arc::clone(push_server));
    let stderr_thread = relay_child_stderr(child.stderr.take(), Arc::clone(push_server));

    let status = child.wait();
    running_pids.lock().remove(job_id);
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    let Ok(status) = status else {
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_fatal(label, job_msgs::auto_update_fatal_wait()),
        );
        return false;
    };

    let Some(code) = status.code() else {
        auto_update_echo(
            push_server.as_ref(),
            &job_msgs::auto_update_fatal(
                label,
                job_msgs::auto_update_fatal_no_exit_code(),
            ),
        );
        return false;
    };

    match code {
        0 => {
            auto_update_echo(push_server.as_ref(), &job_msgs::auto_update_phase_done(label));
            refresh_database_after_phase(label, push_server.as_ref())
        }
        1..=127 => {
            auto_update_echo(
                push_server.as_ref(),
                &job_msgs::auto_update_phase_done_with_errors(label, code),
            );
            refresh_database_after_phase(label, push_server.as_ref())
        }
        _ => {
            auto_update_echo(
                push_server.as_ref(),
                &job_msgs::auto_update_fatal(label, job_msgs::auto_update_fatal_exit_code(code)),
            );
            false
        }
    }
}

fn refresh_database_after_phase(label: &str, push_server: &PushServer) -> bool {
    match db::with_database_mut(|db| db.refresh()) {
        Ok(()) => true,
        Err(e) => {
            auto_update_echo(
                push_server,
                &job_msgs::auto_update_db_refresh_failed(label, e),
            );
            false
        }
    }
}

fn relay_child_stdout(
    stdout: Option<ChildStdout>,
    push_server: Arc<PushServer>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(out) = stdout else {
            return;
        };

        let reader = std::io::BufReader::new(out);
        for line in reader.lines() {
            let Ok(text) = line else {
                break;
            };
            relay_stdout_line(push_server.as_ref(), &text);
        }
    })
}

fn relay_child_stderr(
    stderr: Option<ChildStderr>,
    push_server: Arc<PushServer>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(err) = stderr else {
            return;
        };

        let reader = std::io::BufReader::new(err);
        for line in reader.lines() {
            match line {
                Ok(text) => auto_update_echo(push_server.as_ref(), &text),
                Err(_) => break,
            }
        }
    })
}

fn relay_stdout_line(push_server: &PushServer, text: &str) {
    let Some(json_str) = text.strip_prefix(WS_LINE_PREFIX) else {
        auto_update_echo(push_server, text);
        return;
    };

    match serde_json::from_str::<serde_json::Value>(json_str) {
        Ok(message) => {
            if super::worker::is_novel_refresh_event(&message) {
                super::worker::refresh_db_and_broadcast_table_reload(push_server);
                return;
            }
            push_server.broadcast_raw(message)
        }
        Err(_) => auto_update_echo(push_server, text),
    }
}

fn auto_update_echo(push_server: &PushServer, body: &str) {
    push_server.broadcast_echo(body, "stdout");
}

#[cfg(test)]
mod tests {
    use super::{
        auto_update_sort_key_from_value, queue_auto_update_job_if_needed,
        split_auto_update_target_ids,
    };
    use crate::web::sort_state::SORT_COLUMN_KEYS;
    use crate::db::NovelRecord;
    use crate::queue::{JobType, PersistentQueue, QueueJob};
    use chrono::Utc;
    use parking_lot::Mutex;
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    fn sample_record(id: i64, toc_url: &str, tags: &[&str]) -> NovelRecord {
        NovelRecord {
            id,
            author: "author".to_string(),
            title: format!("title-{id}"),
            file_title: format!("{id} title-{id}"),
            toc_url: toc_url.to_string(),
            sitename: "site".to_string(),
            novel_type: 1,
            end: false,
            last_update: Utc::now(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            ncode: None,
            domain: None,
            general_all_no: None,
            length: None,
            suspend: false,
            is_narou: false,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: BTreeMap::new(),
        }
    }

    #[test]
    fn auto_update_sort_key_accepts_all_current_sort_columns() {
        for (index, key) in SORT_COLUMN_KEYS.iter().enumerate() {
            let server_setting: serde_yaml::Value = serde_yaml::from_str(&format!(
                "current_sort:\n  column: \"{}\"\n  dir: asc\n",
                index
            ))
            .unwrap();
            assert_eq!(auto_update_sort_key_from_value(&server_setting), Some(*key));
        }
    }

    #[test]
    fn queue_auto_update_job_reuses_pending_job() {
        let temp = tempfile::tempdir().unwrap();
        let queue = PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap();
        let running_jobs = Mutex::new(Vec::new());

        let (first_id, first_queued) =
            queue_auto_update_job_if_needed(&queue, &running_jobs).unwrap();
        let (second_id, second_queued) =
            queue_auto_update_job_if_needed(&queue, &running_jobs).unwrap();

        assert!(first_queued);
        assert!(!second_queued);
        assert_eq!(first_id, second_id);
        assert_eq!(queue.pending_count(), 1);
    }

    #[test]
    fn queue_auto_update_job_reuses_running_job() {
        let temp = tempfile::tempdir().unwrap();
        let queue = PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap();
        let running_jobs = Mutex::new(vec![QueueJob {
            id: "running-auto".to_string(),
            job_type: JobType::AutoUpdate,
            target: String::new(),
            created_at: 0,
            retry_count: 0,
            max_retries: 3,
            available_at: None,
        }]);

        let (job_id, queued) = queue_auto_update_job_if_needed(&queue, &running_jobs).unwrap();

        assert!(!queued);
        assert_eq!(job_id, "running-auto");
        assert_eq!(queue.pending_count(), 0);
    }

    #[test]
    fn auto_update_target_split_skips_frozen_records() {
        let records = [
            sample_record(1, "https://example.com/1", &[]),
            sample_record(2, "https://example.com/2", &[]),
            // タグだけでは凍結にならない (凍結判定は freeze.yaml のみ)。
            sample_record(3, "https://example.com/3", &["frozen"]),
            sample_record(4, "https://example.com/4", &[]),
            sample_record(5, "https://example.com/5", &[]),
            sample_record(6, "https://example.com/6", &["frozen"]),
        ];
        let modified_ids = BTreeSet::from([1, 3]);
        let frozen_ids = HashSet::from([4]);

        let (modified, other) =
            split_auto_update_target_ids(records.iter(), &modified_ids, &frozen_ids, |record| {
                record.id == 2
            }, |_| true);

        assert_eq!(modified, vec!["1".to_string(), "3".to_string()]);
        assert_eq!(other, vec!["5".to_string(), "6".to_string()]);
    }

    #[test]
    fn automatic_rules_filter_modified_and_normal_targets_before_update() {
        let sites = crate::downloader::site_setting::SiteSetting::load_bundled(&[
            include_str!("../../webnovel/www.pixiv.net.yaml"),
        ]).unwrap();
        let mut records = Vec::new();
        for (id, ncode) in [(1, "a1"), (2, "c2"), (3, "a3"), (4, "n4"), (5, "c5")] {
            let mut record = sample_record(id, "https://www.pixiv.net/ajax/illust/1", &[]);
            record.ncode = Some(ncode.into());
            records.push(record);
        }
        let (modified, other) = split_auto_update_target_ids(
            records.iter(), &BTreeSet::from([1, 2]), &HashSet::from([5]),
            |_| false,
            |record| crate::downloader::site_setting::allows_automatic_update(&sites, record),
        );
        assert_eq!(modified, ["2"]);
        assert_eq!(other, ["4"]);
        let (modified, other) = split_auto_update_target_ids(
            records.iter().filter(|record| record.ncode.as_deref().unwrap().starts_with('a')),
            &BTreeSet::from([1]), &HashSet::new(), |_| false,
            |record| crate::downloader::site_setting::allows_automatic_update(&sites, record),
        );
        assert!(modified.is_empty() && other.is_empty());
    }
}
