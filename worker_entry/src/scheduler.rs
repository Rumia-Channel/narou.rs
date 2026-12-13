//! Scheduled auto-update planner (Phase 8).
//!
//! Cron only plans bounded pages and sends discrete `Update` jobs through the
//! shared Worker dispatcher. The D1 checkpoint is a resumable cursor: the
//! current generation is deduplicated, while a later generation takes over a
//! stale running claim and repairs pending ledger rows from the beginning.

use std::collections::HashSet;

use chrono::{DateTime, SecondsFormat, Utc};
use narou_rs::application::{
    events::FreezeStore, retry_policy, scheduler::parse_auto_update_schedule, CheckpointClaim,
    JobId, JobKind, JobPlan, JobTarget, SchedulerCheckpoint,
};
use narou_rs::error::{NarouError, Result};
use narou_rs::platform::{NovelFilter, NovelId, NovelQuery, NovelSort, NovelSortKey};
use serde_yaml::Value as YamlValue;
use worker::{console_log, console_warn, Env, ScheduledEvent};

use crate::composition::WorkerRuntime;
use crate::consumer::{broadcast_failure, notify_queue_changed, CF_CONSUMER_MAX_RETRIES};
use crate::push_hub::PushHubClient;

/// Bounded D1 scan page for one planner invocation.
pub const AUTO_UPDATE_PAGE_SIZE: usize = 100;

/// Cron is only a probe. The persisted checkpoint owns the logical
/// generation and cursor, so every minute does not reset an in-flight run.
pub async fn run_scheduled_plan(event: ScheduledEvent, env: &Env) -> Result<()> {
    let Some(memory_permit) = crate::memory_budget::try_heavy() else {
        // A later cron tick resumes durable cursors; no work is lost.
        return Ok(());
    };
    let runtime = WorkerRuntime::build(env).await.map_err(|error| {
        NarouError::Platform(format!("Worker runtime error: {error}"))
    })?;
    let removal_error = recover_pending_removals(&runtime).await.err();
    if let Some(error) = &removal_error { console_warn!("ordinary removal recovery failed: {error}"); }
    if let Err(error) = runtime.collect_expired_assets().await {
        console_warn!("asset staging reaper failed: {error}");
    }
    // Expired reader-lease GC: `novel_reader_leases` rows can accumulate on
    // prefixes that are never re-admitted (production: 41k+ rows). Sweep a
    // bounded page per tick; a failure is logged and retried on the next tick.
    if let Err(error) = sweep_expired_reader_leases(&runtime).await {
        console_warn!("reader lease reaper failed: {error}");
    }
    let retirement_error = crate::object_migration::collect_legacy_retirements(env, runtime.write_db(), runtime.subrequests.clone()).await.err();
    if let Some(error) = &retirement_error { console_warn!("legacy object retirement collector failed: {error}"); }
    // Private transfer stage/ref GC (WorkerRepair's `transfer::collect`).
    // The caller already holds the heavy MemoryPermit; the collector itself
    // never runs detached. A failure is reported, not swallowed as success —
    // the next tick retries the same durable cursor.
    let transfer_error = crate::transfer::collect(env).await.err();
    if let Some(error) = &transfer_error { console_warn!("transfer collector failed: {error}"); }
    // DLQ 行きで取り残された行の回収は auto-update の有無と無関係に毎分走らせる。
    // 失敗しても planner は続行する (次の tick で再試行される)。
    let push = PushHubClient::new(env, runtime.subrequests.clone());
    if let Err(error) = reap_stuck_jobs(&runtime, &push).await {
        console_warn!("job reaper failed: {error}");
    }
    let creation_error = recover_creation_reservations(&runtime).await.err();
    if let Some(error) = &creation_error { console_warn!("creation reservation recovery failed: {error}"); }
    // Keep ordinary planning available, but never report a failed collector
    // invocation as successful after logging it.
    let repair = plan_body_repair(&runtime).await;
    let planned = plan_auto_update(&runtime, event.schedule() as u64).await;
    // A delivery while cron owns the permit is ACKed back into durable waiting.
    // Even a failed plan must release capacity before waking those conversions.
    drop(memory_permit);
    let dispatched = runtime.wake_waiting_jobs().await;
    let collector_error = match (transfer_error, retirement_error, removal_error, creation_error) {
        (Some(error), _, _, _) => Some(NarouError::Platform(error.to_string())),
        (None, Some(error), _, _) | (None, None, Some(error), _) | (None, None, None, Some(error)) => Some(error),
        (None, None, None, None) => None,
    };
    match repair.and(planned).and(dispatched) {
        Err(error) => Err(error),
        Ok(()) => match collector_error {
            Some(error) => Err(error),
            None => Ok(()),
        },
    }
}

/// A gate owner is the durable intent; this cursor only rotates bounded work
/// fairly across owners that may still be draining readers or deleting files.
async fn recover_pending_removals(runtime: &WorkerRuntime) -> Result<()> {
    let db = runtime.write_db();
    let previous = db.prepare("SELECT value_json FROM app_state WHERE scope='inv' AND key='ordinary_removal_cursor'")
        .first::<String>(Some("value_json")).await.map_err(removal_recovery_error)?;
    let cursor: Option<String> = match previous.as_deref() {
        Some(value) => serde_json::from_str(value).map_err(removal_recovery_error)?,
        None => None,
    };
    let next = runtime.write_services().novel_actions.recover_removals(cursor.as_deref(), 4, 16)
        .await.map_err(removal_recovery_error)?;
    if cursor == next { return Ok(()); }
    let payload = serde_json::to_string(&next).map_err(removal_recovery_error)?;
    db.prepare("INSERT INTO app_state(scope,key,value_json) VALUES('inv','ordinary_removal_cursor',?1) ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json WHERE app_state.value_json IS ?2")
        .bind(&[payload.into(), previous.map(Into::into).unwrap_or(wasm_bindgen::JsValue::NULL)])
        .map_err(removal_recovery_error)?.run().await.map_err(removal_recovery_error)?;
    Ok(())
}

fn removal_recovery_error(error: impl std::fmt::Display) -> NarouError {
    NarouError::Platform(format!("ordinary removal recovery: {error}"))
}

/// Terminal checkpoints keep their exact numeric/namespace claim until this
/// awaited release succeeds; a crashed cancellation cannot lose that proof.
pub(crate) async fn recover_creation_reservations(runtime: &WorkerRuntime) -> Result<()> {
    let db = runtime.write_db();
    let previous = db.prepare("SELECT value_json FROM app_state WHERE scope='inv' AND key='creation_release_cursor'")
        .first::<String>(Some("value_json")).await.map_err(creation_recovery_error)?;
    let cursor: Option<String> = match previous.as_deref() {
        Some(value) => serde_json::from_str(value).map_err(creation_recovery_error)?,
        None => None,
    };
    let (jobs, next) = runtime.ledger.pending_creation_releases(cursor.as_deref(), 4).await?;
    for job in jobs { crate::consumer::advance_terminal_creation(runtime, &job).await?; }
    if cursor == next { return Ok(()); }
    let payload = serde_json::to_string(&next).map_err(creation_recovery_error)?;
    db.prepare("INSERT INTO app_state(scope,key,value_json) VALUES('inv','creation_release_cursor',?1) ON CONFLICT(scope,key) DO UPDATE SET value_json=excluded.value_json WHERE app_state.value_json IS ?2")
        .bind(&[payload.into(), previous.map(Into::into).unwrap_or(wasm_bindgen::JsValue::NULL)])
        .map_err(creation_recovery_error)?.run().await.map_err(creation_recovery_error)?;
    Ok(())
}

fn creation_recovery_error(error: impl std::fmt::Display) -> NarouError {
    NarouError::Platform(format!("creation reservation recovery: {error}"))
}

/// Bounded per-tick GC for `novel_reader_leases` rows whose `expires_at` has
/// passed. Leases on prefixes that are never re-admitted would otherwise
/// accumulate forever. The tuple-`IN` form keeps the delete bounded without
/// relying on `DELETE ... LIMIT` (which D1's SQLite dialect does not accept).
async fn sweep_expired_reader_leases(runtime: &WorkerRuntime) -> Result<()> {
    runtime.write_db()
        .prepare("DELETE FROM novel_reader_leases WHERE (prefix, reader_id) IN (SELECT prefix, reader_id FROM novel_reader_leases WHERE expires_at <= unixepoch() ORDER BY expires_at LIMIT 500)")
        .run().await.map_err(|error| NarouError::Platform(format!("reader lease reaper: {error}")))?;
    Ok(())
}

/// 1 回の cron で reaper が処理する行数の上限。
/// 滞留がこれを超える場合は次の tick が続きを拾う (重い滞留で planner を
/// 押し出さないための制限)。
const REAPER_PAGE_SIZE: usize = 50;

/// アクティブ行の「予定された進行時点」に対する検出猶予。cron 間隔
/// (1 分) ちょうどでは CF Queue の遅延再配信が到着する前に拾い過ぎるので、
/// 配信・消費の遅れ分として 1 tick 分を上乗せする。重複配信が起きても
/// claim の Busy 分岐が直列化するため安全側に倒す。
const STUCK_GRACE: chrono::TimeDelta = chrono::TimeDelta::minutes(2);

/// Cloudflare Queues の再配信予算 (`max_retries`) を使い切って DLQ に落ちた
/// メッセージは二度と届かず、対応する台帳行は `pending` / `retryable` /
/// `running` (lease 切れ) のまま残る。UI では `pending`/`retryable` が
/// 「待機中」と表示されるため、配信が失われた行は「永遠に待機中」になる。
///
/// この reaper は毎分の cron で、バックオフ予定時刻 (`lease_until`) または
/// 更新時刻から `STUCK_GRACE` 経っても進んでいないアクティブ行を拾い、
///
/// - `attempts > max_retries` の retryable または復旧枠を使い切った行を終端化。
/// - それ以外は再配信待ちに戻す。直列の変換キューは実行中の行か、
///   実行中がないときの配信予定先頭だけが対象。後続の待ち時間は消失ではない。
///
/// 再送前の `touch_for_reenqueue` CAS と finalize の CAS が、生存している
/// 配信 (claim 済み) や並行 cron とのレースを排除する。
pub async fn reap_stuck_jobs(runtime: &WorkerRuntime, push: &PushHubClient) -> Result<()> {
    let stuck_before =
        (runtime.clock.now_utc() - STUCK_GRACE).to_rfc3339_opts(SecondsFormat::Nanos, true);
    let stuck = runtime
        .ledger
        .stuck_jobs(&stuck_before, REAPER_PAGE_SIZE)
        .await?;
    if !stuck.is_empty() {
        let max_retries = effective_max_retries(runtime).await;
        let mut changed = false;
        for job in &stuck {
            match reap_one(runtime, push, job, &stuck_before, max_retries).await {
                Ok(row_changed) => changed |= row_changed,
                Err(error) => {
                    console_warn!("job reaper failed for {}: {error}", job.job_id);
                }
            }
        }
        if changed {
            notify_queue_changed(push).await;
        }
    }
    // 取得行はレーン割り当てを待ち直す。割り当ての回収 (期限切れの予約) と
    // 新しい割り当ての投入はここで行う。
    if let Err(error) = runtime.dispatch_acquisition().await {
        console_warn!("acquisition dispatch failed: {error}");
    }
    Ok(())
}

/// consumer の `settle_retryable` と同じ解釈で `queue.max-retries` を読み、
/// Cloudflare 側の配信上限 (`CF_CONSUMER_MAX_RETRIES`) にクランプする。
async fn effective_max_retries(runtime: &WorkerRuntime) -> u32 {
    let value = runtime
        .write_services
        .settings
        .get(retry_policy::MAX_RETRIES_KEY)
        .await
        .ok()
        .flatten();
    retry_policy::max_retries(value.as_ref()).min(CF_CONSUMER_MAX_RETRIES)
}

async fn reap_one(
    runtime: &WorkerRuntime,
    push: &PushHubClient,
    job: &crate::ledger::StuckJob,
    stuck_before: &str,
    max_retries: u32,
) -> Result<bool> {
    let attempts = u32::try_from(job.attempts).unwrap_or(u32::MAX);
    let recoveries = u32::try_from(job.recovery_attempts).unwrap_or(u32::MAX);
    if (job.status == "retryable" && attempts > max_retries)
        || recoveries >= narou_rs::application::worker_ledger::MAX_RECOVERY_ATTEMPTS
    {
        let reason = format!(
            "recovery exhausted after {attempts} business failures and {recoveries} lost deliveries/executions: {}",
            job.last_error.as_deref().unwrap_or("no durable checkpoint progress")
        );
        if !runtime
            .ledger
            .finalize_stuck(&job.job_id, stuck_before, max_retries, &reason)
            .await?
        {
            // CAS が外れた = 生存している配信が先に claim した。何もしない。
            return Ok(false);
        }
        console_warn!("job {} permanently failed: {reason}", job.job_id);
        broadcast_failure(runtime, push, &JobId(job.job_id.clone()), &reason).await;
        return Ok(true);
    }

    // 生存している配信・並行 cron とのレースを CAS で排除してから送る。
    // `updated_at`/`lease_until` の bump は次の検出を STUCK_GRACE 先送りし、
    // send 失敗時の再送頻度も同じ粒度に揃える。
    if !runtime
        .ledger
        .touch_for_reenqueue(&job.job_id, stuck_before)
        .await?
    {
        return Ok(false);
    }
    // 取得行は台帳に残ったまま、レーン割り当てを待ち直す (割り当てられた
    // 行は reaper の対象外なので、この再投入と二重にはならない)。
    console_log!(
        "job reaper recovered {} for dispatch (status={}, attempts={attempts})",
        job.job_id,
        job.status
    );
    Ok(true)
}

/// Scan one bounded page under its own planner lease, independent of
/// ordinary auto-update. The durable queue owns retries after admission.
pub async fn plan_body_repair(runtime: &WorkerRuntime) -> Result<()> {
    use narou_rs::application::CheckpointState;
    use narou_rs::downloader::site_setting::{site_repair_generation, needs_automatic_site_repair};

    const PAGE_SIZE: usize = 16;
    let sites = runtime.site_settings();
    let generation = site_repair_generation(sites);
    if generation == 0 {
        return Ok(());
    }
    let storage = crate::ledger::D1SchedulerCheckpoint::body_repair(runtime.write_db().clone());
    let current = storage.load().await?;
    if current.generation > generation
        || (current.generation == generation && current.state == CheckpointState::Done)
    {
        return Ok(());
    }
    if runtime.ledger.active_job_count().await? >= PAGE_SIZE * 2 {
        return Ok(());
    }
    let now = runtime.now_rfc3339();
    let claim = if current.state == CheckpointState::Running {
        storage.claim_running_probe(&now).await?
    } else {
        storage.claim_new_generation(current.generation, generation, &now).await?
    };
    let CheckpointClaim::Claimed(mut checkpoint) = claim else { return Ok(()); };
    let token = checkpoint.planner_token.clone().ok_or_else(|| {
        NarouError::Platform("claimed body repair checkpoint has no planner token".into())
    })?;
    let ids = runtime.novels.scan_ids(
        &NovelFilter::all(), checkpoint.cursor.map(NovelId), PAGE_SIZE,
    ).await?;
    let frozen = runtime.freeze.frozen_ids().await?;
    let records = runtime.novels.get_many_current(&ids).await?;
    let plans: Vec<_> = records.into_iter().flatten()
        .filter(|record| !frozen.contains(&record.id) && needs_automatic_site_repair(sites, record))
        .map(|record| JobPlan {
            kind: JobKind::Update,
            target: JobTarget::Id(NovelId(record.id)),
            options: Vec::new(),
        })
        .collect();
    // Explicit blocked outcomes (e.g. frozen after planning) are terminal
    // for that job, not a reason to stall or re-enqueue the whole page.
    runtime.enqueue_batch(&plans).await?;
    if ids.len() < PAGE_SIZE {
        checkpoint = checkpoint.finish(&runtime.now_rfc3339());
    } else if let Some(last) = ids.last() {
        checkpoint = checkpoint.advance(last.0);
        checkpoint.planner_lease_until = None;
        checkpoint.planner_token = None;
    }
    storage.save_owned(&checkpoint, &token).await
}

/// Plan + enqueue one bounded auto-update page.
///
/// `probe_generation` is retained only for source compatibility with the
/// previous helper signature. It is deliberately not persisted or compared
/// with the scheduler checkpoint.
pub async fn plan_auto_update(runtime: &WorkerRuntime, _probe_generation: u64) -> Result<()> {
    let loaded = runtime.checkpoint.load().await?;
    let now = runtime.now_rfc3339();
    let mut checkpoint = if loaded.state
        == narou_rs::application::CheckpointState::Running
    {
        match runtime.checkpoint.claim_running_probe(&now).await? {
            CheckpointClaim::Busy | CheckpointClaim::Duplicate => return Ok(()),
            CheckpointClaim::Claimed(checkpoint) => checkpoint,
        }
    } else {
        // スケジュール判断は投入判断の材料なので primary + キャッシュ無しで読む。
        let services = &runtime.write_services();
        // One scoped load instead of three app_state scans per cron tick.
        let mut values = services
            .settings
            .get_many(&[
                "update.auto-schedule.enable",
                "update.auto-schedule",
                "update.auto-schedule.timezone",
            ])
            .await
            .map_err(|error| {
                NarouError::Platform(format!("cannot read scheduler settings: {error}"))
            })?
            .into_iter();
        let enabled = values
            .next()
            .flatten()
            .and_then(|value| narou_rs::setting_core::setting_bool_value(&value))
            .unwrap_or(false);
        let schedule_string = yaml_string(values.next().flatten());
        let schedule = match parse_auto_update_schedule(enabled, &schedule_string) {
            Ok(Some(schedule)) => schedule,
            Ok(None) => return Ok(()),
            Err(message) => {
                console_warn!("{message}");
                return Ok(());
            }
        };
        let timezone = yaml_timezone(values.next().flatten())?;
        let policy = services.scheduler.policy(enabled, schedule, Vec::new());
        let last_run = loaded
            .last_run
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc));
        let decision = services
            .scheduler
            .decide_in_timezone(&policy, last_run, timezone);
        if !decision.run_now {
            return Ok(());
        }
        match runtime
            .checkpoint
            .claim_new_generation(loaded.generation, loaded.generation.saturating_add(1), &now)
            .await?
        {
            CheckpointClaim::Busy | CheckpointClaim::Duplicate => return Ok(()),
            CheckpointClaim::Claimed(checkpoint) => checkpoint,
        }
    };

    let planner_token = checkpoint.planner_token.clone().ok_or_else(|| {
        NarouError::Platform("claimed scheduler checkpoint has no planner token".to_string())
    })?;
    let done = plan_page(runtime, &mut checkpoint).await?;
    if done {
        runtime.enqueue_author_checks(true).await?;
        checkpoint = checkpoint.finish(&runtime.now_rfc3339());
    }
    runtime
        .checkpoint
        .save_owned(&checkpoint, &planner_token)
        .await
}

/// Scan and dispatch at most one bounded page. The cursor is advanced only
/// after every plan in the page has been sent or durably blocked.
async fn plan_page(
    runtime: &WorkerRuntime,
    checkpoint: &mut narou_rs::application::SchedulerCheckpoint,
) -> Result<bool> {
    let frozen_ids: HashSet<i64> = runtime.freeze.frozen_ids().await?;
    let (records, next_cursor, page_full) = scan_page(runtime, checkpoint).await?;
    if records.is_empty() && !page_full {
        return Ok(true);
    }
    let plans: Vec<JobPlan> = records
        .into_iter()
        .filter(|record| !frozen_ids.contains(&record.id)
            && narou_rs::downloader::site_setting::allows_automatic_update(runtime.site_settings(), record))
        .map(|record| JobPlan {
            kind: JobKind::Update,
            target: JobTarget::Id(NovelId(record.id)),
            options: Vec::new(),
        })
        .collect();
    let dispatch = runtime.enqueue_batch(&plans).await.map(|_| ());
    apply_page_dispatch(checkpoint, next_cursor, dispatch)?;
    console_log!(
        "auto-update: dispatched page up to cursor {:?} (full: {page_full}, jobs: {})",
        next_cursor,
        plans.len()
    );
    Ok(!page_full)
}

/// 1 ページ分の作品と、除外前の走査位置・ページ充足状態を返す。
///
/// `update.sort-by` が設定されていれば native `commands::update` と同じ順序
/// (`sort_update_ids_by_key`: 日付系は新しい順) で `novels.query` を捲る。
/// ソート順は id 順と一致しないためキーセットカーソルは張れず、checkpoint の
/// `cursor` は「消費済み行数 (offset)」になる。`scan_sort_key` に使用中の
/// キーを記録し、世代途中で設定が変わったときはカーソルをリセットして
/// 先頭から読み直す (再 enqueue されても台帳側で更新済み扱いになるだけ)。
/// 未設定・`id`・未知キー・読み取り失敗は既定の id キーセットスキャン。
async fn scan_page(
    runtime: &WorkerRuntime,
    checkpoint: &mut SchedulerCheckpoint,
) -> Result<(Vec<narou_rs::db::NovelRecord>, Option<i64>, bool)> {
    let sort = configured_scan_sort(runtime).await;
    let sort_key = sort.map(|sort| sort.key.as_db_key());
    if checkpoint.scan_sort_key.as_deref() != sort_key {
        checkpoint.cursor = None;
        checkpoint.scan_sort_key = sort_key.map(str::to_string);
    }
    match sort {
        None => {
            let after_id = checkpoint.cursor.map(NovelId);
            let ids = runtime
                .novels
                .scan_ids(&NovelFilter::default(), after_id, AUTO_UPDATE_PAGE_SIZE)
                .await?;
            let next_cursor = ids.last().map(|id| id.0);
            let page_full = ids.len() == AUTO_UPDATE_PAGE_SIZE;
            if ids.is_empty() {
                return Ok((Vec::new(), next_cursor, false));
            }
            let records = runtime.novels.query(&NovelQuery::page(
                NovelFilter { ids: Some(ids), ..NovelFilter::default() },
                NovelSort::default(),
                0,
                AUTO_UPDATE_PAGE_SIZE,
            )).await?;
            Ok((records, next_cursor, page_full))
        }
        Some(sort) => {
            let offset = usize::try_from(checkpoint.cursor.unwrap_or(0).max(0))
                .unwrap_or(usize::MAX);
            let records = runtime
                .novels
                .query(&NovelQuery::page(
                    NovelFilter::default(),
                    sort,
                    offset,
                    AUTO_UPDATE_PAGE_SIZE,
                ))
                .await?;
            let next_cursor = i64::try_from(offset + records.len()).ok();
            let page_full = records.len() == AUTO_UPDATE_PAGE_SIZE;
            Ok((records, next_cursor, page_full))
        }
    }
}

/// `update.sort-by` の設定値を `NovelSort` へ解決する。
async fn configured_scan_sort(runtime: &WorkerRuntime) -> Option<NovelSort> {
    let raw = match runtime.write_services().settings.get("update.sort-by").await {
        Ok(value) => value,
        Err(error) => {
            console_log!(
                "auto-update: cannot read update.sort-by ({error}); scanning in id order"
            );
            return None;
        }
    };
    resolve_scan_sort(&yaml_string(raw))
}

/// `update.sort-by` の文字列を `NovelSort` に変換する。空・未知キー・`id`
/// (キーセットスキャンと同順) は `None` = 既定の id スキャン。キーの
/// 解釈 (日付系は降順) は platform 側の共有規則に委ねる。
fn resolve_scan_sort(configured: &str) -> Option<NovelSort> {
    let configured = configured.trim();
    if configured.is_empty() {
        return None;
    }
    if NovelSortKey::from_db_key(&configured.to_lowercase()).is_none() {
        console_log!("auto-update: unknown update.sort-by {configured:?}; scanning in id order");
        return None;
    }
    narou_rs::platform::resolve_update_scan_sort(configured)
}

/// Commit a successful queue page and only then advance the durable cursor.
///
/// A failed dispatch leaves the cursor untouched so the next planner run can
/// repair the pending ledger rows from the same page.
fn apply_page_dispatch(
    checkpoint: &mut SchedulerCheckpoint,
    next_cursor: Option<i64>,
    dispatch: Result<()>,
) -> Result<()> {
    dispatch?;
    if let Some(cursor) = next_cursor {
        *checkpoint = checkpoint.advance(cursor);
    }
    Ok(())
}

fn yaml_timezone(value: Option<YamlValue>) -> Result<chrono_tz::Tz> {
    let text = match value {
        Some(YamlValue::String(value)) => value,
        Some(YamlValue::Number(value)) => value.to_string(),
        Some(_) | None => String::new(),
    };
    if text.trim().is_empty() {
        return Ok(chrono_tz::Asia::Tokyo);
    }
    text.parse().map_err(|_| {
        NarouError::Platform(format!(
            "invalid scheduler timezone {text:?}; expected an IANA timezone"
        ))
    })
}

fn yaml_string(value: Option<YamlValue>) -> String {
    match value {
        Some(YamlValue::String(value)) => value,
        Some(YamlValue::Number(value)) => value.to_string(),
        Some(_) | None => String::new(),
    }
}


#[cfg(test)]
mod tests {
    use super::{SchedulerCheckpoint, apply_page_dispatch};
    use narou_rs::error::NarouError;

    #[test]
    fn failed_page_dispatch_preserves_cursor_for_pending_repair() {
        let mut checkpoint = SchedulerCheckpoint::default().advance(100);
        let result = apply_page_dispatch(
            &mut checkpoint,
            Some(200),
            Err(NarouError::Platform("queue unavailable".into())),
        );
        assert!(result.is_err());
        assert_eq!(checkpoint.cursor, Some(100));

        apply_page_dispatch(&mut checkpoint, Some(200), Ok(())).unwrap();
        assert_eq!(checkpoint.cursor, Some(200));
    }

}
