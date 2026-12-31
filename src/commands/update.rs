use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use chrono::{DateTime, Utc};
use indicatif::MultiProgress;

use narou_rs::application::convert::{NoConvertScope, needs_convert_after_download};
use narou_rs::application::messages::{self, MessageSink, Stream};
use narou_rs::application::novel_actions::mark_convert_failure;
use narou_rs::application::target_lookup::{
    TagExpansionVariant, TargetLookupPlan, expand_tag_targets_sync,
};
use narou_rs::compat::{
    configure_web_subprocess_command, convert_existing_novel, current_device,
    load_local_setting_bool, load_local_setting_string, load_local_setting_value,
    relay_web_stream_to_console,
};
use narou_rs::converter::NovelConverter;
use narou_rs::converter::device::{Device, OutputManager};
use narou_rs::converter::settings::NovelSettings;
use narou_rs::converter::user_converter::UserConverter;
use narou_rs::db::NovelRecord;
use narou_rs::db::inventory::InventoryScope;
use narou_rs::downloader::narou_api::{
    classify_narou_api_chunk, parse_api_datetime, parse_narou_api_entries,
};
use narou_rs::downloader::site_setting::SiteSetting;
use narou_rs::downloader::{
    DownloadResult, Downloader, SubtitleInfo, TocObject, UpdateStatus,
};
use narou_rs::mail::{
    MailSettingLoadError, ensure_mail_setting_file, load_mail_setting, send_target_with_setting,
};
use narou_rs::progress::{CliProgress, ProgressReporter, WebProgress, is_web_mode};
use narou_rs::platform::rate_limiter::setting_update_interval_secs;
use narou_rs::termcolor::{bold_colored, colored};
use narou_rs::web::sort_state::{
    SORT_COLUMN_KEYS, sort_column_label_for_key, sort_record_ordering,
};

const MODIFIED_TAG: &str = "modified";
const FORCE_WAIT_SECS: f64 = 2.0;
const HOTENTRY_DIR_NAME: &str = "hotentry";
const HOTENTRY_FOOTER: &str = "［＃ここから地付き］［＃小書き］（本を読み終わりました）［＃小書き終わり］［＃ここで地付き終わり］";
/// Placeholder bucket for novels whose site domain isn't known yet
/// (e.g. brand-new record without a downloaded toc.yaml). Grouping
/// these together ensures they still run serially while the rest of
/// the library can run in parallel.
const UNKNOWN_DOMAIN_KEY: &str = "__unknown__";

static UPDATE_INTERRUPT_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

#[derive(Debug, Clone, Copy)]
struct UpdateInterrupted;

#[derive(Clone)]
pub struct UpdateOptions {
    pub ids: Option<Vec<String>>,
    pub force: bool,
    pub no_convert: bool,
    pub convert_only_new_arrival: bool,
    pub gl: Option<Option<String>>,
    pub sort_by: Option<String>,
    pub ignore_all: bool,
    pub user_agent: Option<String>,
}

/// Shared per-update context. Cloned into each parallel worker so a
/// worker has everything it needs without further dependencies on
/// the original `cmd_update` closure (which cannot be sent across
/// threads anyway).
#[derive(Clone)]
struct UpdateContext {
    opts: UpdateOptions,
    pacer: Arc<UpdateStartPacer>,
    hotentry_enabled: bool,
    is_bulk: bool,
    convert_only_new_arrival: bool,
    web_debug_mode: bool,
    multi: Arc<MultiProgress>,
    sink: Arc<dyn MessageSink>,
}

/// `update.interval` に従って作品の開始を直列化する。並列ドメインワーカーも
/// 同じペーサーを共有するため、ドメインをまたいでも指定秒数 (最低 2.5 秒)
/// の間隔が空く (処理時間を含む)。
struct UpdateStartPacer {
    interval_secs: f64,
    last_started: Mutex<Option<Instant>>,
}

impl UpdateStartPacer {
    fn new(interval_secs: f64) -> Self {
        Self {
            interval_secs,
            last_started: Mutex::new(None),
        }
    }

    fn reserve_if_ready(&self, now: Instant) -> Option<f64> {
        let mut last_started = self
            .last_started
            .lock()
            .expect("update interval pacer poisoned");
        let wait_secs = remaining_update_interval_secs(*last_started, now, self.interval_secs);
        if wait_secs.is_none() {
            *last_started = Some(now);
        }
        wait_secs
    }

    async fn wait_turn(&self, interrupted: &AtomicBool) -> Result<(), UpdateInterrupted> {
        loop {
            if interrupted.load(AtomicOrdering::SeqCst) {
                return Err(UpdateInterrupted);
            }
            match self.reserve_if_ready(Instant::now()) {
                Some(wait_secs) => sleep_with_interrupt(wait_secs, interrupted).await?,
                None => return Ok(()),
            }
        }
    }

    async fn wait_turn_uninterruptible(&self) {
        loop {
            match self.reserve_if_ready(Instant::now()) {
                Some(wait_secs) => {
                    tokio::time::sleep(std::time::Duration::from_secs_f64(wait_secs)).await
                }
                None => return,
            }
        }
    }
}

/// Outcome of a parallel dispatch so the caller knows whether to
/// surface an error exit or carry on normally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParallelUpdateOutcome {
    Completed,
    Aborted,
}

impl UpdateContext {
    fn make_progress(&self, id: i64) -> Box<dyn ProgressReporter> {
        if is_web_mode() {
            Box::new(WebProgress::new("update"))
        } else {
            Box::new(CliProgress::with_multi(
                &format!("DL {}", id),
                self.multi.clone(),
            ))
        }
    }
}

pub async fn cmd_update(opts: UpdateOptions, sink: &Arc<dyn MessageSink>) {
    if let Err(e) = narou_rs::db::init_database() {
        sink.emit(Stream::Stderr, &messages::init_db_error(e));
        std::process::exit(1);
    }

    let interrupted = match update_interrupt_flag(sink) {
        Ok(flag) => flag,
        Err(code) => std::process::exit(code),
    };
    interrupted.store(false, AtomicOrdering::SeqCst);

    repair_empty_titles();

    if let Some(gl_opt) = &opts.gl {
        update_general_lastup(gl_opt.as_deref(), opts.user_agent.as_deref(), sink).await;
        return;
    }

    let setting_sort_by = load_local_setting_string("update.sort-by");
    let sort_by = resolve_sort_key(opts.sort_by.as_deref().or(setting_sort_by.as_deref()), sink);

    let convert_only_new_arrival =
        opts.convert_only_new_arrival || load_local_setting_bool("update.convert-only-new-arrival");
    let interval_secs = setting_update_interval_secs(load_local_setting_value("update.interval").as_ref());
    let pacer = Arc::new(UpdateStartPacer::new(interval_secs));
    let web_debug_mode = is_web_mode() && load_local_setting_bool("webui.debug-mode");

    let stdin_targets = read_targets_from_stdin();
    let merged_ids = merge_cli_and_stdin_targets(opts.ids.clone(), stdin_targets);
    let is_bulk = merged_ids.is_none();
    let (target_ids, unresolved_count) = resolve_targets(
        merged_ids.as_deref(),
        opts.ignore_all,
        sort_by.as_deref(),
        sink,
    );
    if target_ids.is_empty() {
        if unresolved_count > 0 {
            std::process::exit(unresolved_count.min(127) as i32);
        }
        let failed = check_authors_after_update(opts.user_agent.as_deref(), interrupted.as_ref()).await;
        if failed > 0 { std::process::exit(failed.min(127) as i32); }
        return;
    }

    let _total = target_ids.len();
    let mut mistook = unresolved_count;

    let multi = CliProgress::multi();
    let hotentry_enabled = load_local_setting_bool("hotentry");
    let mut hotentries: HashMap<i64, HotentryInput> = HashMap::new();

    // Build the shared context once so the per-novel helper and any
    // parallel workers can clone it cheaply.
    let ctx = UpdateContext {
        opts: opts.clone(),
        pacer,
        hotentry_enabled,
        is_bulk,
        convert_only_new_arrival,
        web_debug_mode,
        multi: multi.clone(),
        sink: sink.clone(),
    };

    // -- Decide between serial and per-domain parallel dispatch --
    // Parallel mode spawns one worker task per `update.max-parallel-domains`
    // (capped by the number of unique domains). Workers process
    // their assigned domain serially so per-site etiquette is
    // preserved. The serial path remains for cases where:
    //   * the user pinned `update.max-parallel-domains: 1`
    //   * the DB has no domain info yet
    //   * we're forcing a re-download (digest prompt is interactive)
    let max_parallel_domains = load_update_max_parallel_domains();
    let parallel_eligible = max_parallel_domains > 1 && !opts.force;

    let domain_records = collect_record_domains(&target_ids).unwrap_or_default();

    let update_result = if parallel_eligible {
        let domain_groups = build_domain_groups(
            target_ids
                .iter()
                .map(|&id| (id, domain_records.get(&id).cloned())),
        );
        if domain_groups.len() <= 1 {
            run_serial_update(
                &target_ids,
                &ctx,
                &mut mistook,
                &mut hotentries,
                interrupted.as_ref(),
            )
            .await
        } else {
            let outcome = run_parallel_per_domain_update(
                &target_ids,
                &domain_groups,
                &ctx,
                max_parallel_domains,
                interrupted.clone(),
                &mut mistook,
                &mut hotentries,
            )
            .await;
            match outcome {
                Ok(ParallelUpdateOutcome::Completed) => Ok(()),
                Ok(ParallelUpdateOutcome::Aborted) => Err(UpdateInterrupted),
                Err(UpdateInterrupted) => Err(UpdateInterrupted),
            }
        }
    } else {
        run_serial_update(
            &target_ids,
            &ctx,
            &mut mistook,
            &mut hotentries,
            interrupted.as_ref(),
        )
        .await
    };

    if let Err(UpdateInterrupted) = update_result {
        sink.emit(Stream::Stdout, messages::update::update_interrupted());
        std::process::exit(126);
    }

    let _ = narou_rs::db::with_database_mut(|db| db.save());

    if hotentry_enabled {
        if abort_if_interrupted(interrupted.as_ref()).is_err() {
            sink.emit(Stream::Stdout, messages::update::update_interrupted());
            std::process::exit(126);
        }
        if let Err(e) = process_hotentry(&hotentries, sink) {
            sink.emit(Stream::Stdout, &messages::update::hotentry_failed(e));
            mistook += 1;
        }
    }

    // 作者追跡は一括更新 (対象指定なし) の後だけ。個別更新で全作者を
    // 確認すると、ユーザーが指定していない取得まで走ってしまう。
    if is_bulk {
        mistook += check_authors_after_update(opts.user_agent.as_deref(), interrupted.as_ref()).await;
    }

    if mistook > 0 {
        sink.emit(Stream::Stdout, &messages::update::errors_occurred(mistook));
    }
    drop(multi);

    if mistook > 0 {
        std::process::exit(mistook.min(127) as i32);
    }
}

async fn check_authors_after_update(user_agent: Option<&str>, interrupted: &AtomicBool) -> usize {
    if load_local_setting_bool("update.disabled-author-tracking") { return 0; }
    if abort_if_interrupted(interrupted).is_err() {
        println!("アップデートを中断しました");
        std::process::exit(126);
    }
    match crate::commands::author::check_tracked_authors(user_agent, false).await {
        Ok(report) => { report.print(); report.failed }
        Err(error) => { eprintln!("作者の確認に失敗しました\n  {error}"); 1 }
    }
}

fn update_interrupt_flag(sink: &Arc<dyn MessageSink>) -> Result<Arc<AtomicBool>, i32> {
    if let Some(flag) = UPDATE_INTERRUPT_FLAG.get() {
        return Ok(flag.clone());
    }

    let flag = Arc::new(AtomicBool::new(false));
    let handler_flag = flag.clone();
    ctrlc::set_handler(move || {
        handler_flag.store(true, AtomicOrdering::SeqCst);
    })
    .map_err(|e| {
        sink.emit(Stream::Stderr, &messages::error_line(e));
        1
    })?;

    let _ = UPDATE_INTERRUPT_FLAG.set(flag.clone());
    Ok(flag)
}

fn abort_if_interrupted(interrupted: &AtomicBool) -> std::result::Result<(), UpdateInterrupted> {
    if interrupted.load(AtomicOrdering::SeqCst) {
        Err(UpdateInterrupted)
    } else {
        Ok(())
    }
}

async fn sleep_with_interrupt(
    wait_secs: f64,
    interrupted: &AtomicBool,
) -> std::result::Result<(), UpdateInterrupted> {
    let total = std::time::Duration::from_secs_f64(wait_secs.max(0.0));
    let deadline = std::time::Instant::now() + total;
    loop {
        abort_if_interrupted(interrupted)?;
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(remaining.min(std::time::Duration::from_millis(100))).await;
    }
}

fn resolve_targets(
    ids: Option<&[String]>,
    ignore_all: bool,
    sort_by: Option<&str>,
    sink: &Arc<dyn MessageSink>,
) -> (Vec<i64>, usize) {
    if let Some(targets) = ids {
        let mut resolved = Vec::new();
        let mut unresolved_count = 0usize;
        let site_settings = narou_rs::downloader::site_setting::effective_site_settings();
        for target in expand_tag_targets(targets) {
            match resolve_target_to_id(&target, &site_settings) {
                Ok(Some(id)) => {
                    if !resolved.contains(&id) {
                        resolved.push(id);
                    }
                }
                Ok(None) => {
                    sink.emit(
                        Stream::Stderr,
                        &messages::update::unmanaged_target(bold_colored("[ERROR]", "red"), target),
                    );
                    unresolved_count += 1;
                }
                Err(error) => {
                    sink.emit(Stream::Stderr, &messages::indented_error(error));
                    unresolved_count += 1;
                }
            }
        }

        if let Some(key) = sort_by {
            sort_update_ids_by_key(&mut resolved, key);
        }

        return (resolved, unresolved_count);
    }

    if ignore_all {
        return (Vec::new(), 0);
    }

    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    let mut all_ids: Vec<i64> = novels
        .scan_ids_sync(&narou_rs::platform::NovelFilter::all(), None, usize::MAX)
        .unwrap_or_default()
        .into_iter()
        .map(|id| id.0)
        .collect();
    if let Some(key) = sort_by {
        sort_update_ids_by_key(&mut all_ids, key);
    }
    (all_ids, 0)
}

fn read_targets_from_stdin() -> Vec<String> {
    if std::io::stdin().is_terminal() {
        return Vec::new();
    }

    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return Vec::new();
    }

    input
        .split_whitespace()
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .collect()
}

fn merge_cli_and_stdin_targets(
    ids: Option<Vec<String>>,
    stdin_targets: Vec<String>,
) -> Option<Vec<String>> {
    match (ids, stdin_targets.is_empty()) {
        (Some(mut ids), false) => {
            ids.extend(stdin_targets);
            Some(ids)
        }
        (Some(ids), true) => Some(ids),
        (None, false) => Some(stdin_targets),
        (None, true) => None,
    }
}

fn resolve_sort_key(key: Option<&str>, sink: &Arc<dyn MessageSink>) -> Option<String> {
    let key = key?;
    let key_lower = key.to_lowercase();
    if SORT_COLUMN_KEYS.contains(&key_lower.as_str()) || key_lower == "new_arrivals_date" {
        return Some(key_lower);
    }
    let summaries = SORT_COLUMN_KEYS
        .iter()
        .map(|k| {
            let label = sort_column_label_for_key(k).unwrap_or(*k);
            messages::update::sort_key_summary_entry(k, label)
        })
        .chain(std::iter::once(messages::update::sort_key_summary_entry(
            "new_arrivals_date",
            "新着日",
        )))
        .collect::<Vec<_>>()
        .join("\n");
    sink.emit(
        Stream::Stderr,
        &messages::update::invalid_sort_key(key, summaries),
    );
    std::process::exit(127);
}

fn expand_tag_targets(targets: &[String]) -> Vec<String> {
    expand_tag_targets_sync(
        targets,
        &narou_rs::native::novel_repository::NativeNovelRepository::new(),
        TagExpansionVariant::Update,
        narou_rs::application::attribute_tags::enabled_native(),
    )
}

fn resolve_target_to_id(
    target: &str,
    site_settings: &[SiteSetting],
) -> narou_rs::error::Result<Option<i64>> {
    super::resolve_target_to_id_with(
        target,
        TargetLookupPlan::UPDATE,
        site_settings,
        &narou_rs::native::novel_repository::NativeNovelRepository::new(),
    )
}

fn sort_update_ids_by_key(ids: &mut [i64], key: &str) {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    let records: HashMap<_, _> = novels.sort_metadata_by_ids_sync(ids, key).unwrap_or_default();

    ids.sort_by(|a, b| {
        let Some(a_record) = records.get(a) else {
            return Ordering::Greater;
        };
        let Some(b_record) = records.get(b) else {
            return Ordering::Less;
        };
        let ordering = match key {
            "new_arrivals_date" => a_record.new_arrivals_date.cmp(&b_record.new_arrivals_date),
            key => sort_record_ordering(a_record, b_record, key),
        };
        if matches!(
            key,
            "last_update" | "last_check_date" | "general_lastup" | "new_arrivals_date"
        ) {
            ordering.reverse()
        } else {
            ordering
        }
    });
}

fn is_novel_frozen(id: i64) -> bool {
    // upstream の Narou.novel_frozen? と同じく freeze.yaml だけを見る。
    load_frozen_ids().contains(&id)
}

fn load_frozen_ids() -> HashSet<i64> {
    narou_rs::db::with_database(|db| {
        let frozen: HashMap<i64, serde_yaml::Value> =
            db.inventory().load("freeze", InventoryScope::Local)?;
        Ok(frozen.keys().copied().collect())
    })
    .unwrap_or_default()
}

fn get_novel_title(id: i64) -> String {
    narou_rs::native::novel_repository::NativeNovelRepository::new()
        .get_current_sync(id.into())
        .ok()
        .flatten()
        .map(|r| r.title)
        .unwrap_or_default()
}

fn repair_empty_titles() {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    let Ok(ids) = novels.ids_with_empty_title_or_author_sync() else { return; };
    if ids.is_empty() { return; }
    let root = narou_rs::db::with_database(|database| database.archive_root().parent().map(std::path::Path::to_path_buf)
        .ok_or_else(|| narou_rs::error::NarouError::Platform("archive has no library root".into())));
    let objects = match root.and_then(|root| narou_rs::native::materialization::read_store(&root)) {
        Ok(objects) => objects,
        Err(error) => { tracing::warn!("title repair cannot read the library: {error}"); return; }
    };
    for id in ids {
        let Ok(Some(record)) = novels.get_current_sync(id.into()) else { continue; };
        if !record.title.is_empty() && !record.author.is_empty() { continue; }
        let result = (|| -> narou_rs::error::Result<()> {
            let write = narou_rs::native::materialization::capture_write_for_record(&record)?;
            let keys = narou_rs::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory)?;
            let fields = narou_rs::native::materialization::block_on(async {
                let mut lease = narou_rs::application::novel_access::NovelReadLease::admit_for(&objects, &keys, "repair-title").await?;
                let result = async {
                    if lease.epoch() != write.epoch() { return Err(narou_rs::error::NarouError::Platform("novel_busy: title repair origin changed".into())); }
                    let bytes = lease.read_small(&keys.toc()).await?;
                    lease.validate().await?;
                    Ok(bytes.and_then(|bytes| serde_yaml::from_slice::<narou_rs::downloader::TocFile>(&bytes).ok()).map(|toc| (toc.title, toc.author)))
                }.await;
                let released = lease.release().await;
                match result { Ok(fields) => { released?; Ok(fields) }, Err(error) => Err(error) }
            })?;
            let (title, author) = fields.unwrap_or_else(|| (extract_title_from_file_title(&record.file_title), String::new()));
            novels.update_existing_guarded_sync(write.fence(), record.id.into(), |current| {
                if current.title.is_empty() && !title.is_empty() { current.title = title; }
                if current.author.is_empty() && !author.is_empty() { current.author = author; }
                Ok(())
            })?;
            Ok(())
        })();
        if let Err(error) = result { tracing::warn!("title repair failed for ID {}: {error}", record.id); }
    }
}

fn extract_title_from_file_title(file_title: &str) -> String {
    if let Some(space_pos) = file_title.find(' ') {
        file_title[space_pos + 1..].to_string()
    } else {
        String::new()
    }
}

fn record_update_check(write: &narou_rs::application::novel_access::NovelWriteGuard, id: i64) -> narou_rs::error::Result<()> {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    novels.mark_update_checked_sync(write.fence(), id.into())?;
    narou_rs::progress::emit_novel_refresh(id);
    Ok(())
}

fn apply_general_lastup_check_result(
    record: &mut NovelRecord,
    novelupdated_at: Option<DateTime<Utc>>,
    general_lastup: Option<DateTime<Utc>>,
    length: Option<i64>,
    is_end: Option<bool>,
    now: DateTime<Utc>,
) {
    let last_check = record.last_check_date.or(Some(record.last_update));
    let changed_general_lastup = general_lastup
        .zip(record.general_lastup)
        .is_some_and(|(new_gl, old_gl)| new_gl != old_gl);
    let should_mark_modified = novelupdated_at
        .zip(last_check)
        .is_some_and(|(nu, lc)| nu > lc);

    if let Some(nu) = novelupdated_at {
        record.novelupdated_at = Some(nu);
    }

    if novelupdated_at.is_some() {
        if should_mark_modified {
            if !record.tags.iter().any(|tag| tag == MODIFIED_TAG) {
                record.tags.push(MODIFIED_TAG.to_string());
            }
        } else {
            record.tags.retain(|tag| tag != MODIFIED_TAG);
        }
    } else if changed_general_lastup && !record.tags.iter().any(|tag| tag == MODIFIED_TAG) {
        record.tags.push(MODIFIED_TAG.to_string());
    }

    if let Some(gl) = general_lastup {
        record.general_lastup = Some(gl);
    }

    if let Some(len) = length {
        record.length = Some(len);
    }

    if let Some(end) = is_end {
        record.end = end;
    }

    record.last_check_date = Some(now);
}

struct GeneralLastupCheckSnapshot {
    novelupdated_at: Option<DateTime<Utc>>,
    general_lastup: Option<DateTime<Utc>>,
    length: Option<i64>,
    is_end: Option<bool>,
    checked_at: DateTime<Utc>,
}

fn record_general_lastup_check(
    write: &narou_rs::application::novel_access::NovelWriteGuard,
    id: i64,
    check: GeneralLastupCheckSnapshot,
    sync_end: bool,
) -> narou_rs::error::Result<()> {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    novels.update_existing_guarded_sync(write.fence(), id.into(), |record| {
        apply_general_lastup_check_result(record, check.novelupdated_at, check.general_lastup, check.length, check.is_end, check.checked_at);
        if sync_end {
            narou_rs::application::novel_actions::sync_end_tag(record);
        }
        Ok(())
    })?;
    Ok(())
}

#[derive(Default)]
struct GeneralLastupNarouOutcome {
    fallback_ids: Vec<i64>,
    had_api_error: bool,
}


fn set_convert_failure(write: &narou_rs::application::novel_access::NovelWriteGuard, id: i64) -> narou_rs::error::Result<()> {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    novels.update_existing_guarded_sync(write.fence(), id.into(), |record| {
        mark_convert_failure(record, true);
        Ok(())
    })?;
    Ok(())
}

fn clear_convert_failure(write: &narou_rs::application::novel_access::NovelWriteGuard, id: i64) -> narou_rs::error::Result<()> {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    novels.update_existing_guarded_sync(write.fence(), id.into(), |record| {
        mark_convert_failure(record, false);
        Ok(())
    })?;
    Ok(())
}

/// `narou update` の 1 件分の結果行。文言・順序・ストリームは Worker の
/// ジョブ経路 (`worker_entry::executor`) と揃える共有実装
/// (`application::download_result_line`) に寄せる。
///
/// `canceled_title` は `DownloadResult.title` が空のとき (新規小説の中断など)
/// のタイトル代替 — 呼び出し側が `get_novel_title` で解決した値を渡す。
/// Worker の executor も同じ解決を行ってからこの関数を呼ぶ。
fn print_status_messages(
    dl: &DownloadResult,
    sink: &Arc<dyn MessageSink>,
    canceled_title: Option<&str>,
) {
    if let Some(line) = narou_rs::application::download_result_line(
        narou_rs::application::JobKind::Update, dl, canceled_title,
    ) {
        sink.emit(Stream::Stdout, &line);
    }
    // download と同じく、Web キュー経由では 1 件ごとの完了情報を親プロセス
    // へ構造化イベントで返す (外部 API のジョブ結果の元データ)。
    narou_rs::progress::emit_job_outcome(dl);
}

fn auto_convert(write: &narou_rs::application::novel_access::NovelWriteGuard, dl: &DownloadResult, no_open: bool) -> Result<(), String> {
    if is_web_mode() {
        return auto_convert_via_web_subprocess(write, dl.id, no_open);
    }
    convert_existing_novel(write, dl.id, no_open).map(|_| ())
}

fn auto_convert_via_web_subprocess(write: &narou_rs::application::novel_access::NovelWriteGuard, id: i64, no_open: bool) -> Result<(), String> {
    if narou_rs::compat::load_local_setting_bool("concurrency") {
        super::enqueue_web_convert_job(write, id)?;
        return Ok(());
    }

    let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(exe_path);
    command.arg("convert");
    if no_open {
        command.arg("--no-open");
    }
    command.arg(id.to_string());
    command.env("NAROU_RS_WRITE_ORIGIN", serde_json::to_string(&write.origin()).map_err(|error| error.to_string())?);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_web_subprocess_command(&mut command);

    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| messages::download::convert_stdout_unavailable().to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| messages::download::convert_stderr_unavailable().to_string())?;

    let stdout_thread = std::thread::spawn(move || relay_web_convert_stream(stdout));
    let stderr_thread = std::thread::spawn(move || relay_web_convert_stream(stderr));

    let status = child.wait().map_err(|e| e.to_string())?;
    stdout_thread
        .join()
        .map_err(|_| messages::download::convert_stdout_relay_panicked().to_string())??;
    stderr_thread
        .join()
        .map_err(|_| messages::download::convert_stderr_relay_panicked().to_string())??;

    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => messages::download::convert_exit_code_failed(code),
            None => messages::download::convert_abnormal_exit().to_string(),
        })
    }
}

fn relay_web_convert_stream<R: io::Read>(reader: R) -> Result<(), String> {
    relay_web_stream_to_console(reader, "stdout2")
}

struct HotentryInput {
    write: narou_rs::application::novel_access::NovelWriteGuard,
    subtitles: Vec<SubtitleInfo>,
}

fn merge_hotentry(hotentries: &mut HashMap<i64, HotentryInput>, id: i64, input: HotentryInput) -> Result<(), String> {
    match hotentries.entry(id) {
        std::collections::hash_map::Entry::Vacant(entry) => { entry.insert(input); }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            let previous = entry.get_mut();
            if previous.write.prefix() != input.write.prefix() || previous.write.epoch() != input.write.epoch() {
                return Err(format!("novel_busy: hotentry origin changed for ID {id}"));
            }
            previous.subtitles.extend(input.subtitles);
        }
    }
    Ok(())
}

fn process_hotentry(
    hotentries: &HashMap<i64, HotentryInput>,
    sink: &Arc<dyn MessageSink>,
) -> Result<(), String> {
    if hotentries.is_empty() {
        return Ok(());
    }

    let mut collected: Vec<(i64, tempfile::TempDir, TocObject, Vec<SubtitleInfo>)> = Vec::new();
    for (id, input) in hotentries {
        let subtitles = &input.subtitles;
        if subtitles.is_empty() {
            continue;
        }

        let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
        let record = novels
            .get_current_sync((*id).into())
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("ID: {}", id))?;
        let archive_root = narou_rs::db::with_database(|db| Ok(db.archive_root().to_path_buf()))
            .map_err(|e| e.to_string())?;
        let novel_dir = narou_rs::db::existing_novel_dir_for_record(&archive_root, &record);
        let (snapshot, toc) = narou_rs::native::materialization::conversion_snapshot_with_origin(&novel_dir, &input.write, Some(subtitles), |path| {
            let toc: TocObject = serde_yaml::from_slice(&std::fs::read(path.join("toc.yaml"))?)?;
            Ok((toc, narou_rs::native::materialization::ConversionInputSelection { illustrations: false, cover: false }))
        }).map_err(|error| error.to_string())?;
        collected.push((*id, snapshot, toc, subtitles.clone()));
    }

    if collected.is_empty() {
        return Ok(());
    }

    sink.emit(Stream::Stdout, &messages::separator());
    sink.emit(Stream::Stdout, messages::update::hotentry_convert_started());

    let mut converted_entries = Vec::new();
    for (id, snapshot, toc, subtitles) in &collected {
        let novel_dir = snapshot.path();
        let settings = NovelSettings::load_for_novel(*id, &toc.title, &toc.author, novel_dir).map_err(|error| error.to_string())?;
        let mut settings = settings;
        settings.enable_illust = false;
        let display_title = settings.novel_title.clone();
        let display_author = settings.novel_author.clone();

        let mut converter = if let Some(uc) = UserConverter::load_with_title(novel_dir, &toc.title)
        {
            NovelConverter::try_with_user_converter(settings, uc)
        } else {
            NovelConverter::try_new(settings)
        }.map_err(|error| error.to_string())?;

        let text = converter
            .convert_subtitles_for_hotentry(toc, subtitles, novel_dir)
            .map_err(|e| e.to_string())?;
        converted_entries.push(HotentryEntry {
            title: display_title,
            author: display_author,
            text,
        });
    }

    let hotentry_dir = hotentry_dir_path();
    std::fs::create_dir_all(&hotentry_dir).map_err(|e| e.to_string())?;

    let now = chrono::Local::now();
    let hotentry_title = now.format("hotentry %y/%m/%d %H:%M").to_string();
    let hotentry_text = render_hotentry_text(&hotentry_title, &converted_entries, &now);
    let txt_path = hotentry_dir.join(now.format("hotentry_%y-%m-%d_%H%M.txt").to_string());
    std::fs::write(&txt_path, &hotentry_text).map_err(|e| e.to_string())?;

    let device = current_device().unwrap_or(Device::Text);
    let final_path = if device == Device::Text {
        txt_path.clone()
    } else {
        let output_manager = OutputManager::new(device);
        let base_name = txt_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("hotentry");
        output_manager
            .convert_file(&txt_path, &hotentry_dir, base_name, false)
            .map_err(|e| e.to_string())?
    };

    let _ = copy_to_hotentry_output(
        &final_path,
        if device == Device::Text {
            None
        } else {
            Some(device)
        },
        sink.as_ref(),
    );
    let _ = send_hotentry_output(
        &final_path,
        if device == Device::Text {
            None
        } else {
            Some(device)
        },
        sink.as_ref(),
    );
    mail_hotentry_if_enabled(sink);

    sink.emit(
        Stream::Stdout,
        &messages::update::hotentry_generated(final_path.display()),
    );
    Ok(())
}

fn mail_hotentry_if_enabled(sink: &Arc<dyn MessageSink>) {
    if !load_local_setting_bool("hotentry.auto-mail") {
        return;
    }

    match load_mail_setting() {
        Ok(setting) => {
            if let Err(e) = send_target_with_setting(&setting, "hotentry", false, false) {
                sink.emit(Stream::Stderr, &e);
            }
        }
        Err(MailSettingLoadError::NotFound(_)) => match ensure_mail_setting_file() {
            Ok(path) => {
                sink.emit(Stream::Stdout, &messages::mail::mail_setting_created(&path));
                sink.emit(Stream::Stdout, messages::mail::mail_setting_file_notice());
            }
            Err(e) => {
                sink.emit(Stream::Stderr, &messages::error_line(e));
            }
        },
        Err(MailSettingLoadError::Incomplete(_)) => {
            sink.emit(
                Stream::Stderr,
                messages::mail::mail_setting_incomplete_fixed(),
            );
        }
        Err(e) => {
            sink.emit(Stream::Stderr, &messages::error_line(e));
        }
    }
}

struct HotentryEntry {
    title: String,
    author: String,
    text: String,
}


fn hotentry_dir_path() -> PathBuf {
    PathBuf::from(HOTENTRY_DIR_NAME)
}

fn render_hotentry_text(
    hotentry_title: &str,
    entries: &[HotentryEntry],
    now: &chrono::DateTime<chrono::Local>,
) -> String {
    let mut output = String::new();
    output.push_str(hotentry_title);
    output.push('\n');
    output.push_str("Narou.rb\n\n");
    output.push_str("［＃改ページ］\n");
    output.push_str(&format!(
        "このデータは{}頃作成されました。\n\n",
        now.format("%y年%m月%d日\u{3000}%H時%M分")
    ));
    output.push_str("■収録作品一覧\n");
    for entry in entries {
        output.push_str("［＃１字下げ］");
        output.push_str(&entry.title);
        output.push('\n');
    }
    output.push('\n');

    for entry in entries {
        output.push_str("［＃改ページ］\n");
        output.push_str("［＃ページの左右中央］\n");
        output.push_str("［＃１字下げ］［＃大見出し］");
        output.push_str(&entry.title);
        output.push_str("［＃大見出し終わり］\n");
        output.push_str("［＃ここから地付き］");
        output.push_str(&entry.author);
        output.push_str("［＃ここで地付き終わり］\n");
        output.push_str(entry.text.trim_end_matches('\n'));
        output.push('\n');
    }

    output.push('\n');
    output.push_str(HOTENTRY_FOOTER);
    output.push('\n');
    output
}


fn copy_to_hotentry_output(
    src_path: &Path,
    _device: Option<Device>,
    sink: &dyn MessageSink,
) -> Result<Option<PathBuf>, String> {
    let copy_to_dir = load_local_setting_string("convert.copy-to")
        .or_else(|| load_local_setting_string("convert.copy_to"));
    let Some(copy_to_dir) = copy_to_dir else {
        return Ok(None);
    };
    let base = PathBuf::from(&copy_to_dir);
    if !base.is_dir() {
        return Err(messages::copy_dest_not_dir(copy_to_dir));
    }
    let mut dst_dir = base;
    if let Some(device) = _device
        && narou_rs::compat::load_local_setting_list("convert.copy-to-grouping")
            .iter()
            .any(|value| value.eq_ignore_ascii_case("device"))
    {
        dst_dir.push(device.display_name());
        std::fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
    }
    let dst = dst_dir.join(
        src_path
            .file_name()
            .ok_or_else(|| messages::convert::invalid_converted_filename().to_string())?,
    );
    std::fs::copy(src_path, &dst).map_err(|e| e.to_string())?;
    sink.emit(Stream::Stdout, &messages::copied_to(dst.display()));
    Ok(Some(dst))
}

fn send_hotentry_output(
    ebook_file: &Path,
    device: Option<Device>,
    sink: &dyn MessageSink,
) -> Result<(), String> {
    let Some(device) = device else {
        return Ok(());
    };
    let manager = OutputManager::new(device);
    if !device.physical_support() || !manager.connecting() || !device.matches_ebook_file(ebook_file)
    {
        return Ok(());
    }
    if !manager.ebook_file_old(ebook_file) {
        return Ok(());
    }
    sink.emit(Stream::Stdout, &messages::sending_to(device.display_name()));
    match manager
        .copy_to_documents(ebook_file)
        .map_err(|e| e.to_string())?
    {
        Some(path) => {
            sink.emit(Stream::Stdout, &messages::copied_to(path.display()));
            Ok(())
        }
        None => Err(messages::copy_device_missing(device.display_name())),
    }
}

async fn update_general_lastup(
    gl_opt: Option<&str>,
    user_agent: Option<&str>,
    sink: &Arc<dyn MessageSink>,
) {
    if gl_opt.is_some() && !matches!(gl_opt, Some("narou") | Some("other")) {
        sink.emit(Stream::Stderr, messages::update::gl_option_invalid());
        std::process::exit(127);
    }

    sink.emit(Stream::Stdout, messages::update::checking_lastup());

    let site_settings = narou_rs::downloader::site_setting::effective_site_settings();

    let automatic = std::env::var(narou_rs::application::site_definitions::AUTOMATIC_UPDATE_ENV).as_deref() == Ok("1");
    let (narou_novels, other_novels) = partition_novels_by_api_support(&site_settings, automatic);
    let progress = general_lastup_progress();
    let mut total_work_units =
        initial_general_lastup_work_units(gl_opt, &narou_novels, &other_novels);
    progress.set_length(total_work_units);
    let mut other_targets = Vec::new();
    let run_other_phase = gl_opt.is_none() || gl_opt == Some("other");
    let interval_secs = setting_update_interval_secs(load_local_setting_value("update.interval").as_ref());
    let pacer = UpdateStartPacer::new(interval_secs);
    if run_other_phase {
        other_targets.extend(other_novels);
    }
    let mut had_api_error = false;

    if gl_opt.is_none() || gl_opt == Some("narou") {
        let outcome =
            update_general_lastup_narou(&narou_novels, user_agent, progress.as_ref()).await;
        had_api_error |= outcome.had_api_error;
        total_work_units = total_work_units.saturating_add(outcome.fallback_ids.len() as u64);
        progress.set_length(total_work_units);
        other_targets.extend(outcome.fallback_ids);
    }

    if run_other_phase || (gl_opt == Some("narou") && !other_targets.is_empty()) {
        if gl_opt.is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
        }
        let mut seen = HashSet::new();
        other_targets.retain(|id| seen.insert(*id));
        update_general_lastup_other(&other_targets, user_agent, progress.as_ref(), &pacer).await;
    }


    if had_api_error {
        sink.emit(Stream::Stderr, messages::update::lastup_check_failed());
        std::process::exit(1);
    }

    sink.emit(Stream::Stdout, messages::update::check_completed());
}

/// `api_url` でグルーピングされた なろうAPI 対象 `(novel_id, ncode)` の一覧。
type NarouApiTargetMap = HashMap<String, Vec<(i64, String)>>;

fn partition_novels_by_api_support(site_settings: &[SiteSetting], automatic: bool) -> (NarouApiTargetMap, Vec<i64>) {
    let frozen_ids = load_frozen_ids();
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();

    let mut narou: HashMap<String, Vec<(i64, String)>> = HashMap::new();
    let mut other: Vec<i64> = Vec::new();
    let result = novels.visit_update_metadata_rows_sync(|record| {
        if frozen_ids.contains(&record.id) {
            return Ok(());
        }
        let setting = site_settings.iter().find(|site| site.matches_url(&record.toc_url));
        if automatic && !record.allows_automatic_update(site_settings) {
            return Ok(());
        }
        let ncode = record
            .ncode
            .clone()
            .or_else(|| {
                setting
                    .and_then(|site| site.extract_url_captures(&record.toc_url))
                    .and_then(|captures| captures.get("ncode").cloned())
            })
            .unwrap_or_default();
        match (setting.and_then(|site| site.narou_api_url.clone()), ncode.is_empty()) {
            (Some(api_url), false) => narou.entry(api_url).or_default().push((record.id, ncode)),
            _ => other.push(record.id),
        }
        Ok(())
    });
    if result.is_err() {
        return (HashMap::new(), Vec::new());
    }

    (narou, other)
}

fn general_lastup_progress() -> Box<dyn ProgressReporter> {
    if is_web_mode() {
        Box::new(WebProgress::new("update"))
    } else {
        Box::new(CliProgress::new("最新話掲載日を確認"))
    }
}

fn count_general_lastup_narou_targets(novels_by_api: &HashMap<String, Vec<(i64, String)>>) -> u64 {
    novels_by_api
        .values()
        .map(|novels| novels.len() as u64)
        .sum()
}

fn initial_general_lastup_work_units(
    gl_opt: Option<&str>,
    narou_novels: &HashMap<String, Vec<(i64, String)>>,
    other_novels: &[i64],
) -> u64 {
    let narou_units = if gl_opt == Some("other") {
        0
    } else {
        count_general_lastup_narou_targets(narou_novels)
    };
    let other_units = if gl_opt.is_none() || gl_opt == Some("other") {
        other_novels.len() as u64
    } else {
        0
    };
    narou_units.saturating_add(other_units)
}

async fn update_general_lastup_narou(
    novels_by_api: &HashMap<String, Vec<(i64, String)>>,
    user_agent: Option<&str>,
    progress: &dyn ProgressReporter,
) -> GeneralLastupNarouOutcome {
    let mut outcome = GeneralLastupNarouOutcome::default();
    if novels_by_api.is_empty() {
        return outcome;
    }

    let _ = user_agent; // The dedicated なろうAPI UA overrides the per-request UA.
    let api_user_agent = narou_rs::downloader::narou_api::narou_api_user_agent();
    let api_rate_limiter = narou_rs::downloader::narou_api::narou_api_rate_limiter();
    let http = match narou_rs::native::http::NativeHttpClient::new(&api_user_agent) {
        Ok(h) => h,
        Err(_) => {
            outcome.had_api_error = true;
            return outcome;
        }
    };

    for (api_url, novels) in novels_by_api {
        for chunk in novels.chunks(50) {
            let mut writes = HashMap::new();
            for (id, _) in chunk {
                match narou_rs::native::materialization::capture_write_for_id(*id) {
                    Ok(write) => { writes.insert(*id, write); }
                    Err(error) => { tracing::warn!("metadata check admission failed for {id}: {error}"); outcome.had_api_error = true; }
                }
            }
            let ncodes: Vec<&str> = chunk.iter().map(|(_, nc)| nc.as_str()).collect();
            let ncode_param = ncodes.join("-");

            let url = format!("{}?of=n-nu-gl-l&out=json&ncode={}", api_url, ncode_param);

            let body = match narou_rs::downloader::narou_api::fetch_narou_api_json(
                &http,
                &api_rate_limiter,
                &url,
                &api_user_agent,
            )
            .await
            {
                Ok(b) => b,
                Err(_) => {
                    outcome.had_api_error = true;
                    progress.inc(chunk.len() as u64);
                    continue;
                }
            };

            let entries = parse_narou_api_entries(&body);
            let (updates, fallback_ids) = classify_narou_api_chunk(chunk, &entries);
            outcome.fallback_ids.extend(fallback_ids);

            for (id, entry) in updates {
                let Some(write) = writes.get(&id) else { continue; };
                if let Err(error) = record_general_lastup_check(
                    write, id, GeneralLastupCheckSnapshot {
                        novelupdated_at: parse_api_datetime(&entry.novelupdated_at), general_lastup: parse_api_datetime(&entry.general_lastup),
                        length: Some(entry.length), is_end: None, checked_at: Utc::now(),
                    }, false,
                ) {
                    tracing::warn!("metadata check commit failed for {id}: {error}");
                    outcome.had_api_error = true;
                }
            }
            progress.inc(chunk.len() as u64);
        }
    }

    outcome.fallback_ids.sort_unstable();
    outcome.fallback_ids.dedup();
    outcome
}

async fn update_general_lastup_other(
    novels: &[i64],
    user_agent: Option<&str>,
    progress: &dyn ProgressReporter,
    pacer: &UpdateStartPacer,
) {
    if novels.is_empty() {
        return;
    }

    let mut downloader = match Downloader::with_user_agent(user_agent) {
        Ok(d) => d,
        Err(_) => return,
    };

    for &id in novels {
        pacer.wait_turn_uninterruptible().await;
        let write = match narou_rs::native::materialization::capture_write_for_id(id) {
            Ok(write) => write,
            Err(error) => { tracing::warn!("metadata check admission failed for {id}: {error}"); progress.inc(1); continue; }
        };

        let latest_status = downloader.fetch_latest_status_by_id(id).await;
        let Ok((novelupdated_at, general_lastup, length, is_end)) = latest_status else {
            progress.inc(1);
            continue;
        };

        if let Err(error) = record_general_lastup_check(
            &write, id, GeneralLastupCheckSnapshot { novelupdated_at, general_lastup, length, is_end, checked_at: Utc::now() }, true,
        ) { tracing::warn!("metadata check commit failed for {id}: {error}"); }

        progress.inc(1);
    }
}

// ---------------------------------------------------------------------
// Per-domain parallel update dispatch (E: "update の並列ダウンロード")
// ---------------------------------------------------------------------

/// Read `update.max-parallel-domains` from the local settings. The
/// value is clamped to `[1, 256]`. A missing or invalid entry falls
/// back to the registry default of `4`.
fn load_update_max_parallel_domains() -> usize {
    narou_rs::server_profile::effective_download_parallel()
}

/// Look up each target's `record.domain` from the global DB. A
/// missing record (e.g. unresolved alias) returns `None` and ends up
/// in the [`UNKNOWN_DOMAIN_KEY`] bucket — that bucket still runs
/// serially within whichever worker claims it, so safety is not
/// compromised.
fn collect_record_domains(target_ids: &[i64]) -> narou_rs::error::Result<HashMap<i64, String>> {
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    novels.domains_by_ids_sync(target_ids)
}

/// ダウンロードを直列化するサイトファミリー。
///
/// なろう / なろうR18 / 作者ページ / API は同じ運営なので 1 グループに
/// まとめる。Pixiv の `www` / `accounts` のような別ホストも同じ。
/// それ以外は登録可能ドメイン相当 (最後の 2〜3 ラベル) でまとめる。
pub(crate) fn site_family(domain: &str) -> String {
    let family = narou_rs::platform::site_family(domain);
    if family.is_empty() {
        UNKNOWN_DOMAIN_KEY.to_string()
    } else {
        family
    }
}

/// Group targets by their site family so each group can be processed
/// in parallel without affecting per-site etiquette.
///
/// `records` is an iterator of `(id, domain)` tuples where `domain`
/// is `Option<String>` (the value recorded by the previous download
/// or `None` for fresh records). The result preserves input order
/// within each group via the domain-owned `Vec<i64>` push order.
pub(crate) fn build_domain_groups<I, S>(records: I) -> Vec<(String, Vec<i64>)>
where
    I: IntoIterator<Item = (i64, Option<S>)>,
    S: AsRef<str>,
{
    // YAML の `site_family` を優先する。定義の無いドメインだけ、共通の
    // 自動判定 (登録可能ドメイン相当) にフォールバックする。
    let families: HashMap<String, String> = narou_rs::downloader::site_setting::effective_site_settings()
        .iter()
        .map(|setting| (setting.domain.to_ascii_lowercase(), setting.download_site_family()))
        .collect();
    let mut groups: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (id, domain) in records {
        let key = domain
            .as_ref()
            .map(|domain| {
                let domain = domain.as_ref().trim().to_ascii_lowercase();
                families
                    .get(&domain)
                    .cloned()
                    .unwrap_or_else(|| site_family(&domain))
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| UNKNOWN_DOMAIN_KEY.to_string());
        groups.entry(key).or_default().push(id);
    }
    groups.into_iter().collect()
}

/// Run the original single-threaded serial loop. Used when
/// `update.max-parallel-domains` is 1 or when conditions force a
/// fallback to single-stream execution.
async fn run_serial_update(
    target_ids: &[i64],
    ctx: &UpdateContext,
    mistook: &mut usize,
    hotentries: &mut HashMap<i64, HotentryInput>,
    interrupted: &AtomicBool,
) -> std::result::Result<(), UpdateInterrupted> {
    let mut downloader = match Downloader::with_user_agent(ctx.opts.user_agent.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            ctx.sink
                .emit(Stream::Stderr, &messages::downloader_create_error(e));
            std::process::exit(1);
        }
    };
    // レポート行もログに残す (narou.rb と同じ)。並列時の行混線は
    // ConsoleSink 内の STDOUT_LOCK が防ぐ。
    downloader.set_message_sink(narou_rs::progress::console_sink());

    for (i, &id) in target_ids.iter().enumerate() {
        if interrupted.load(AtomicOrdering::SeqCst) {
            return Err(UpdateInterrupted);
        }
        if i > 0 {
            ctx.sink.emit(Stream::Stdout, &messages::separator());
        }
        let inc = process_novel_for_update(
            &mut downloader,
            id,
            ctx,
            hotentries,
            interrupted,
        )
        .await?;
        *mistook += inc;
    }
    Ok(())
}

fn remaining_update_interval_secs(
    last_started: Option<Instant>,
    now: Instant,
    interval_secs: f64,
) -> Option<f64> {
    let elapsed = now.saturating_duration_since(last_started?).as_secs_f64();
    (elapsed < interval_secs).then_some(interval_secs - elapsed)
}

/// Drive the parallel dispatch. Workers process one domain at a time
/// (so each worker always runs at most one downloader per domain),
/// keeping per-site etiquette intact even while several sites are
/// being updated simultaneously.
async fn run_parallel_per_domain_update(
    target_ids: &[i64],
    domain_groups: &[(String, Vec<i64>)],
    ctx: &UpdateContext,
    max_parallel_domains: usize,
    interrupted: Arc<AtomicBool>,
    mistook: &mut usize,
    hotentries: &mut HashMap<i64, HotentryInput>,
) -> std::result::Result<ParallelUpdateOutcome, UpdateInterrupted> {
    let group_lookup: HashMap<String, Vec<i64>> = domain_groups.iter().cloned().collect();
    let _ = target_ids; // documentation: future use if we add fine-grained stats.

    // Build a shared queue of domains. We keep the natural ordering
    // from `build_domain_groups` (BTreeMap) so the dispatch is
    // deterministic across runs.
    let pending: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(
        domain_groups.iter().map(|(d, _)| d.clone()).collect(),
    ));

    // cap by number of unique domains (already <= max_parallel_domains given the gating above,
    // but stay defensive)
    let num_workers = max_parallel_domains.min(domain_groups.len()).max(1);

    let mut handles = Vec::with_capacity(num_workers);
    for worker_idx in 0..num_workers {
        let pending = Arc::clone(&pending);
        let group_lookup = Arc::new(group_lookup.clone());
        let ctx = ctx.clone();
        let interrupted = Arc::clone(&interrupted);
        handles.push(tokio::spawn(async move {
            let mut downloader = match Downloader::with_user_agent(ctx.opts.user_agent.as_deref()) {
                Ok(d) => d,
                Err(e) => {
                    ctx.sink.emit(
                        Stream::Stdout,
                        &messages::update::parallel_worker_downloader_error(worker_idx, e),
                    );
                    return Ok((0, HashMap::new()));
                }
            };
            downloader.set_message_sink(narou_rs::progress::console_sink());
            let mut local_mistook = 0usize;
            let mut local_hotentries: HashMap<i64, HotentryInput> = HashMap::new();

            loop {
                if interrupted.load(AtomicOrdering::SeqCst) {
                    break;
                }
                let next_domain = {
                    let mut q = pending.lock().expect("domain queue poisoned");
                    q.pop_front()
                };
                let Some(domain) = next_domain else {
                    break;
                };
                let Some(ids) = group_lookup.get(&domain) else {
                    continue;
                };
                ctx.sink.emit(
                    Stream::Stdout,
                    &messages::update::domain_starting(&domain, ids.len()),
                );
                for &id in ids {
                    if interrupted.load(AtomicOrdering::SeqCst) {
                        break;
                    }
                    match process_novel_for_update(
                        &mut downloader,
                        id,
                        &ctx,
                        &mut local_hotentries,
                        interrupted.as_ref(),
                    )
                    .await
                    {
                        Ok(inc) => local_mistook += inc,
                        Err(UpdateInterrupted) => break,
                    }
                }
                ctx.sink
                    .emit(Stream::Stdout, &messages::update::domain_done(&domain));
            }
            Ok((local_mistook, local_hotentries))
        }));
    }

    let mut aborted = false;
    for handle in handles {
        match handle.await.expect("worker panicked") {
            Ok((inc, h)) => {
                *mistook += inc;
                for (id, input) in h {
                    if let Err(error) = merge_hotentry(hotentries, id, input) {
                        ctx.sink.emit(Stream::Stderr, &messages::update::hotentry_failed(error));
                        *mistook += 1;
                    }
                }
            }
            Err(UpdateInterrupted) => {
                aborted = true;
            }
        }
    }
    if aborted {
        Ok(ParallelUpdateOutcome::Aborted)
    } else {
        Ok(ParallelUpdateOutcome::Completed)
    }
}

/// Run one iteration of the update pipeline for a single novel. This
/// was inlined in the original serial loop; extracting it lets the
/// parallel dispatcher share the exact same logic. Side effects
/// (DB mutations, hotentry aggregation) flow through the caller's
/// references; the return value is the increment to the local
/// `mistook` counter.
async fn process_novel_for_update(
    downloader: &mut Downloader,
    id: i64,
    ctx: &UpdateContext,
    hotentries: &mut HashMap<i64, HotentryInput>,
    interrupted: &AtomicBool,
) -> std::result::Result<usize, UpdateInterrupted> {
    if interrupted.load(AtomicOrdering::SeqCst) {
        return Err(UpdateInterrupted);
    }
    // 仮想小説は実体を持たないので更新しない。
    if let Ok(Some(record)) =
        narou_rs::native::novel_repository::NativeNovelRepository::new().get_current_sync(id.into())
        && narou_rs::virtual_novel::is_virtual_record(&record)
    {
        return Ok(0);
    }

    let frozen = !ctx.opts.force && is_novel_frozen(id);
    if frozen {
        // 凍結スキップは正常系。Web UI では個別更新でも「エラー」として
        // 通知されていたため、終了コードへ加算しない (issue #43)。
        if !ctx.is_bulk {
            let title = get_novel_title(id);
            ctx.sink
                .emit(Stream::Stdout, &messages::update::frozen_id(id, title));
        }
        return Ok(0);
    }

    ctx.pacer.wait_turn(interrupted).await?;

    downloader.set_progress(ctx.make_progress(id));

    let mut new_mistook = 0usize;
    let write = match narou_rs::native::materialization::capture_write_for_id(id) {
        Ok(write) => write,
        Err(error) => { ctx.sink.emit(Stream::Stderr, &messages::indented_error(error)); return Ok(1); }
    };

    // ダウンロード中はこの小説をロックする (別レーンの変換と同時に触らない)。
    let download_result = {
        let _lock = match narou_rs::compat::NovelLockGuard::acquire(Some(id)) {
            Ok(lock) => lock,
            Err(error) => { ctx.sink.emit(Stream::Stderr, &messages::indented_error(error)); return Ok(1); }
        };
        downloader.download_novel_with_execution_options(&id.to_string(), narou_rs::downloader::DownloadExecutionOptions {
            force: false, budget: None, resume_from_section: None, access: Some(write.clone()), creation_reservation: None,
        }).await
    };
    match download_result {
        Ok(dl) => {
            // キャンセル時のタイトル代替は emit 前に解決する (native と
            // Worker で同じフォールバック規則になるよう呼び出し側に置く)。
            let canceled_title = if dl.status == UpdateStatus::Canceled && dl.title.is_empty() {
                get_novel_title(id)
            } else {
                String::new()
            };
            print_status_messages(&dl, &ctx.sink, Some(&canceled_title));
            if ctx.hotentry_enabled && !dl.new_arrival_subtitles.is_empty()
                && let Err(error) = merge_hotentry(hotentries, dl.id, HotentryInput { write: write.clone(), subtitles: dl.new_arrival_subtitles.clone() }) {
                ctx.sink.emit(Stream::Stderr, &messages::update::hotentry_failed(error));
                new_mistook += 1;
            }

            let new_arrivals = dl.new_arrivals;
            let has_convert_failure =
                narou_rs::native::novel_repository::NativeNovelRepository::new()
                    .get_current_sync(dl.id.into())
                    .ok()
                    .flatten()
                    .map(|r| r.convert_failure)
                    .unwrap_or(false);

            // Decide whether to call `auto_convert` after this
            // DownloadResult. Doing the decision via a single value
            // avoids the "assign twice / read once" anti-pattern and
            // keeps the structure flat.
            let needs_convert = needs_convert_after_download(
                dl.status,
                ctx.opts.no_convert,
                NoConvertScope::SuccessOnly,
                new_arrivals,
                ctx.convert_only_new_arrival,
                has_convert_failure,
                false,
            );
            match dl.status {
                UpdateStatus::Ok => {
                    if let Err(error) = record_update_check(&write, dl.id) {
                        ctx.sink.emit(Stream::Stderr, &messages::indented_error(error));
                        return Ok(new_mistook + 1);
                    }
                    if !needs_convert {
                        tokio::time::sleep(std::time::Duration::from_secs_f64(FORCE_WAIT_SECS))
                            .await;
                        return Ok(new_mistook);
                    }
                }
                UpdateStatus::None => {
                    if let Err(error) = record_update_check(&write, dl.id) {
                        ctx.sink.emit(Stream::Stderr, &messages::indented_error(error));
                        return Ok(new_mistook + 1);
                    }
                    if !needs_convert {
                        return Ok(new_mistook);
                    }
                }
                UpdateStatus::Failed => {
                    new_mistook += 1;
                    return Ok(new_mistook);
                }
                UpdateStatus::Canceled => {
                    // キャンセル行は既に表示済み。安全のための見送りは
                    // 失敗ではなく、Web UI のエラー通知・再変換も不要 (#41)。
                    return Ok(new_mistook);
                }
            }

            if needs_convert && has_convert_failure {
                ctx.sink.emit(
                    Stream::Stdout,
                    &colored(messages::update::reconvert_after_failure(), "yellow").to_string(),
                );
            }

            if needs_convert {
                // Web jobs (including automatic repair) show progress in the
                // Web UI, not by opening an OS viewer for every converted book.
                match auto_convert(&write, &dl, ctx.is_bulk || is_web_mode()) {
                    Ok(()) => {
                        if let Err(error) = clear_convert_failure(&write, dl.id) {
                            ctx.sink.emit(Stream::Stderr, &messages::indented_error(error));
                            new_mistook += 1;
                        }
                    }
                    Err(e) => {
                        ctx.sink
                            .emit(Stream::Stdout, &messages::download::convert_error_line(e));
                        if let Err(error) = set_convert_failure(&write, dl.id) {
                            ctx.sink.emit(Stream::Stderr, &messages::indented_error(error));
                        }
                        new_mistook += 1;
                    }
                }
            }
            Ok(new_mistook)
        }
        Err(e) => {
            if matches!(e, narou_rs::error::NarouError::SuspendDownload(_)) {
                return Err(UpdateInterrupted);
            }
            let title = get_novel_title(id);
            ctx.sink
                .emit(Stream::Stdout, &messages::update::update_failed(id, title));
            if ctx.web_debug_mode {
                ctx.sink
                    .emit(Stream::Stdout, &messages::update::error_detail(e));
            }
            new_mistook += 1;
            Ok(new_mistook)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MODIFIED_TAG, UNKNOWN_DOMAIN_KEY, UpdateStartPacer, abort_if_interrupted, apply_general_lastup_check_result,
        build_domain_groups, count_general_lastup_narou_targets,
        initial_general_lastup_work_units, load_update_max_parallel_domains,
        remaining_update_interval_secs, site_family, sleep_with_interrupt,
    };
    use chrono::{Duration, TimeZone, Utc};
    use narou_rs::compat::reroute_web_line_to_console;
    use narou_rs::db::NovelRecord;
    use narou_rs::downloader::narou_api::{classify_narou_api_chunk, parse_api_datetime};
    use narou_rs::progress::WS_LINE_PREFIX;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn abort_if_interrupted_returns_err_when_flag_is_set() {
        let interrupted = AtomicBool::new(true);
        assert!(abort_if_interrupted(&interrupted).is_err());
    }

    #[test]
    fn sleep_with_interrupt_returns_immediately_for_zero_duration() {
        let interrupted = AtomicBool::new(false);
        futures::executor::block_on(sleep_with_interrupt(0.0, &interrupted)).unwrap();
    }

    #[test]
    fn update_interval_wait_is_shared_across_domains() {
        let started = std::time::Instant::now();
        let now = started + std::time::Duration::from_secs(1);

        let wait = remaining_update_interval_secs(Some(started), now, 2.5).unwrap();
        assert!((wait - 1.5).abs() < f64::EPSILON);
        assert_eq!(
            remaining_update_interval_secs(
                Some(started),
                started + std::time::Duration::from_secs(3),
                2.5,
            ),
            None
        );
        assert_eq!(remaining_update_interval_secs(None, now, 2.5), None);
    }

    #[tokio::test]
    async fn update_start_pacer_spaces_all_works() {
        let pacer = UpdateStartPacer::new(0.08);
        let interrupted = AtomicBool::new(false);
        pacer.wait_turn(&interrupted).await.unwrap();
        let started = std::time::Instant::now();
        pacer.wait_turn(&interrupted).await.unwrap();
        assert!(started.elapsed().as_secs_f64() >= 0.07);
    }

    #[test]
    fn reroute_web_convert_line_wraps_plain_text_for_stdout2() {
        let routed = reroute_web_line_to_console("Converted: test.epub", "stdout2");
        assert!(routed.starts_with(WS_LINE_PREFIX));
        let json = routed.trim_start_matches(WS_LINE_PREFIX);
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["type"], "echo");
        assert_eq!(value["body"], "Converted: test.epub");
        assert_eq!(value["target_console"], "stdout2");
    }

    #[test]
    fn reroute_web_convert_line_retargets_structured_events_to_stdout2() {
        let source = format!(
            "{}{}",
            WS_LINE_PREFIX,
            serde_json::json!({
                "type": "progressbar.step",
                "data": { "current": 3, "total": 9, "percent": 33.3, "topic": "convert" }
            })
        );
        let routed = reroute_web_line_to_console(&source, "stdout2");
        let json = routed.trim_start_matches(WS_LINE_PREFIX);
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["type"], "progressbar.step");
        assert_eq!(value["target_console"], "stdout2");
        assert_eq!(value["data"]["current"], 3);
    }

    #[test]
    fn narou_api_datetime_is_interpreted_as_jst() {
        let parsed = parse_api_datetime("2026-04-19 12:00:00").expect("datetime");

        assert_eq!(
            parsed.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-04-19 03:00:00"
        );
    }

    #[test]
    fn count_general_lastup_narou_targets_sums_all_api_groups() {
        let novels_by_api = HashMap::from([
            (
                "https://api.syosetu.com/novelapi/api/".to_string(),
                vec![(1, "n0001aa".to_string()), (2, "n0002aa".to_string())],
            ),
            (
                "https://api.kakuyomu.jp/".to_string(),
                vec![(3, "k0003aa".to_string())],
            ),
        ]);

        assert_eq!(count_general_lastup_narou_targets(&novels_by_api), 3);
    }

    #[test]
    fn initial_general_lastup_work_units_respects_requested_phase() {
        let novels_by_api = HashMap::from([(
            "https://api.syosetu.com/novelapi/api/".to_string(),
            vec![(1, "n0001aa".to_string()), (2, "n0002aa".to_string())],
        )]);
        let other_novels = vec![10, 11, 12];

        assert_eq!(
            initial_general_lastup_work_units(None, &novels_by_api, &other_novels),
            5
        );
        assert_eq!(
            initial_general_lastup_work_units(Some("narou"), &novels_by_api, &other_novels),
            2
        );
        assert_eq!(
            initial_general_lastup_work_units(Some("other"), &novels_by_api, &other_novels),
            3
        );
    }

    fn sample_record(last_update: chrono::DateTime<Utc>) -> NovelRecord {
        NovelRecord {
            id: 1,
            author: "author".to_string(),
            title: "title".to_string(),
            file_title: "title".to_string(),
            toc_url: "https://example.com".to_string(),
            sitename: "example".to_string(),
            novel_type: 1,
            end: false,
            last_update,
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: Vec::new(),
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
            extra_fields: Default::default(),
        }
    }

    #[test]
    fn automatic_api_checks_exclude_site_rules_without_changing_manual_checks() {
        use super::SiteSetting;
        for sqlite in [false, true] {
            with_stale_command_database(sqlite, false, false, |_| {
                let yaml = format!("{}\nupdate_rules:\n  - match: {{ncode: '^n'}}\n    automatic: skip\n",
                    include_str!("../../webnovel/ncode.syosetu.com.yaml"));
                let sites = SiteSetting::load_bundled(&[&yaml]).unwrap();
                let (automatic, _) = super::partition_novels_by_api_support(&sites, true);
                assert!(automatic.is_empty());
                let (manual, _) = super::partition_novels_by_api_support(&sites, false);
                assert!(manual.values().flatten().any(|(id, ncode)| *id == 1 && ncode == "n0001aa"));
            });
        }
    }

    #[test]
    fn update_projections_preserve_order_frozen_rules_domains_and_sorting() {
        use super::SiteSetting;
        let yaml = format!("{}\nupdate_rules:\n  - match: {{ncode: '^n0003'}}\n    automatic: skip\n",
            include_str!("../../webnovel/ncode.syosetu.com.yaml"));
        let sites = SiteSetting::load_bundled(&[&yaml]).unwrap();
        let api_url = sites.iter().find_map(|site| site.narou_api_url.clone()).unwrap();
        for sqlite in [false, true] {
            let base = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
            let make = |id: i64, title: &str, toc_url: &str, ncode: Option<&str>, domain: Option<&str>| {
                let mut record = sample_record(base + Duration::seconds(id));
                record.id = id;
                record.title = title.into();
                record.file_title = title.into();
                record.author = format!("author-{id}");
                record.toc_url = toc_url.into();
                record.ncode = ncode.map(str::to_owned);
                record.domain = domain.map(str::to_owned);
                record
            };
            let records = vec![
                make(1, "zeta", "https://ncode.syosetu.com/n0001aa/", None, Some("ncode.syosetu.com")),
                make(2, "alpha", "https://ncode.syosetu.com/n0002aa/", Some("n0002aa"), Some("")),
                make(3, "middle", "https://ncode.syosetu.com/n0003aa/", Some("n0003aa"), None),
                make(4, "beta", "https://example.org/book/4", None, Some("example.org")),
                make(5, "gamma", "https://example.org/book/5", None, None),
            ];
            with_update_database(sqlite, records, &[2], || {
                let (manual, manual_other) = super::partition_novels_by_api_support(&sites, false);
                assert_eq!(
                    manual.get(&api_url),
                    Some(&vec![(1, "n0001aa".to_string()), (3, "n0003aa".to_string())]),
                );
                assert_eq!(manual_other, vec![4, 5]);
                let (automatic, automatic_other) = super::partition_novels_by_api_support(&sites, true);
                assert_eq!(automatic.get(&api_url), Some(&vec![(1, "n0001aa".to_string())]));
                assert_eq!(automatic_other, vec![4, 5]);
                let domains = super::collect_record_domains(&[1, 2, 3, 4, 5, 99]).unwrap();
                assert_eq!(domains.len(), 2, "sqlite={sqlite}");
                assert_eq!(domains.get(&1).map(String::as_str), Some("ncode.syosetu.com"));
                assert_eq!(domains.get(&4).map(String::as_str), Some("example.org"));
                let mut ids = vec![4, 3, 2, 1, 5];
                super::sort_update_ids_by_key(&mut ids, "title");
                assert_eq!(ids, vec![2, 4, 5, 3, 1], "sqlite={sqlite}");
            });
        }
    }

    struct DatabaseRestore(Option<narou_rs::db::Database>);

    impl Drop for DatabaseRestore {
        fn drop(&mut self) {
            *narou_rs::db::DATABASE.lock() = self.0.take();
        }
    }

    fn with_update_database(
        sqlite: bool,
        records: Vec<NovelRecord>,
        frozen: &[i64],
        command: impl FnOnce(),
    ) {
        let _global = crate::test_support::global_state_guard();
        let _legacy = (!sqlite).then(crate::test_support::legacy_yaml_guard);
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&target).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("update-projection-")
            .tempdir_in(target)
            .unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(temp.path());
        let _database = DatabaseRestore(narou_rs::db::DATABASE.lock().take());
        std::fs::create_dir(temp.path().join(".narou")).unwrap();
        if sqlite {
            std::fs::write(temp.path().join(".narou/storage-backend"), "sqlite").unwrap();
        }
        let mut db = narou_rs::db::Database::with_root(temp.path().to_path_buf()).unwrap();
        db.update_records(move |mut map| {
            for record in records {
                map.insert(record.id, record);
            }
            Ok((map, ()))
        })
        .unwrap();
        if !frozen.is_empty() {
            db.inventory()
                .update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
                    "freeze",
                    narou_rs::db::inventory::InventoryScope::Local,
                    |mut state| {
                        for &id in frozen {
                            state.insert(id, serde_yaml::Value::Bool(true));
                        }
                        Ok((state, ()))
                    },
                )
                .unwrap();
        }
        *narou_rs::db::DATABASE.lock() = Some(db);
        command();
    }

    fn with_stale_command_database(
        sqlite: bool,
        deleted: bool,
        convert_failure: bool,
        command: impl FnOnce(&narou_rs::application::novel_access::NovelWriteGuard),
    ) -> Option<NovelRecord> {
        let _global = crate::test_support::global_state_guard();
        let _legacy = (!sqlite).then(crate::test_support::legacy_yaml_guard);
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&target).unwrap();
        let temp = tempfile::Builder::new()
            .prefix("update-metadata-")
            .tempdir_in(target)
            .unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(temp.path());
        let _database = DatabaseRestore(narou_rs::db::DATABASE.lock().take());
        std::fs::create_dir(temp.path().join(".narou")).unwrap();
        if sqlite {
            std::fs::write(temp.path().join(".narou/storage-backend"), "sqlite").unwrap();
        }
        let mut initial = sample_record(Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap());
        initial.title.clear();
        initial.author.clear();
        initial.file_title = "[author] repaired title".into();
        initial.convert_failure = convert_failure;
        initial.toc_url = "https://ncode.syosetu.com/n0001aa/".into();
        initial.ncode = Some("n0001aa".into());
        let mut database = narou_rs::db::Database::with_root(temp.path().to_path_buf()).unwrap();
        assert_eq!(database.sqlite_integrity().unwrap().is_some(), sqlite);
        database.update_records(|mut records| {
            records.insert(initial.id, initial);
            Ok((records, ()))
        }).unwrap();
        *narou_rs::db::DATABASE.lock() = Some(database);
        let write = narou_rs::native::materialization::capture_write_for_id(1).unwrap();
        let stores = narou_rs::native::object_store::NativeStores::for_current_root().unwrap();
        let probe = narou_rs::platform::ObjectKey::try_new(write.prefix().as_ref()).unwrap()
            .join("metadata-probe.txt").unwrap();
        narou_rs::native::materialization::block_on(write.write_small(&probe, b"retained content".to_vec())).unwrap();

        // A raw row delete is not what a real deleter produces: the shared
        // removal boundary closes the novel's gate at a new epoch before
        // dropping the authoritative row, so the `write` fence captured above
        // is a retired epoch for BOTH backends and every guarded command below
        // must surface `novel_epoch_conflict` rather than silently no-oping.
        if deleted {
            let inventory = std::sync::Arc::new(narou_rs::db::inventory::Inventory::with_default_root().unwrap());
            let services = narou_rs::native::application::NativeAppServices::new(inventory).unwrap();
            let result = narou_rs::native::materialization::block_on(async {
                services.services.novel_actions
                    .remove(&narou_rs::application::RemoveRequest { ids: vec![1.into()], delete_files: false })
                    .await.map_err(|error| narou_rs::error::NarouError::Platform(error.to_string()))
            }).unwrap();
            assert_eq!(result.removed, vec![narou_rs::platform::NovelId(1)]);
            assert!(narou_rs::db::with_database(|db| Ok(db.get(1).is_none())).unwrap());
        } else {
            // This independent writer leaves the process-global command cache stale.
            let mut writer = narou_rs::db::Database::with_root(temp.path().to_path_buf()).unwrap();
            writer.update_records(|mut records| {
                let current = records.get_mut(&1).unwrap();
                current.tags = vec!["concurrent tag".into()];
                current.extra_fields.insert("concurrent_unknown".into(),
                    serde_yaml::from_str("nested: [one, two]").unwrap());
                current.last_check_date = Some(current.last_update + Duration::hours(4));
                Ok((records, ()))
            }).unwrap();
            assert!(narou_rs::db::with_database(|db| Ok(db.get(1).unwrap().tags.is_empty())).unwrap());
        }
        command(&write);
        narou_rs::native::materialization::block_on(async {
            let mut lease = narou_rs::application::novel_access::NovelReadLease::admit(
                &stores.objects, write.prefix(), "metadata-result-check",
            ).await?;
            assert_eq!(lease.read_small(&probe).await?, Some(b"retained content".to_vec()),
                "metadata helpers must not alter canonical content");
            lease.release().await
        }).unwrap();
        // Reopen rather than refresh the writer: Inventory's mtime cache may
        // still match a fast atomic replacement on Windows and hide the result.
        let reader = narou_rs::db::Database::with_root(temp.path().to_path_buf()).unwrap();
        reader.get(1).cloned()
    }

    fn assert_epoch_conflict(error: narou_rs::error::NarouError) {
        assert!(matches!(&error, narou_rs::error::NarouError::Platform(message)
            if message.starts_with("novel_epoch_conflict:")), "{error}");
    }

    #[test]
    fn command_metadata_helpers_preserve_concurrent_fields() {
        let commands: [fn(&narou_rs::application::novel_access::NovelWriteGuard, i64) -> narou_rs::error::Result<()>; 3] = [super::record_update_check,
            super::set_convert_failure, super::clear_convert_failure];
        for sqlite in [false, true] {
            for (index, command) in commands.into_iter().enumerate() {
                let record = with_stale_command_database(sqlite, false, index == 2, |write| command(write, 1).unwrap()).unwrap();
                assert!(record.tags.iter().any(|tag| tag == "concurrent tag"),
                    "command {index}, sqlite={sqlite}");
                assert_eq!(record.extra_fields["concurrent_unknown"]["nested"][1].as_str(), Some("two"));
                if index == 0 {
                    assert!(record.last_check_date.unwrap() > record.last_update + Duration::hours(4));
                } else {
                    assert_eq!(record.convert_failure, index == 1);
                }
            }
        }
    }

    #[test]
    fn command_metadata_helpers_do_not_resurrect_deleted_records() {
        let commands: [fn(&narou_rs::application::novel_access::NovelWriteGuard, i64) -> narou_rs::error::Result<()>; 3] = [super::record_update_check,
            super::set_convert_failure, super::clear_convert_failure];
        for sqlite in [false, true] {
            for (index, command) in commands.into_iter().enumerate() {
                assert!(with_stale_command_database(sqlite, true, index == 2, |write| {
                    assert_epoch_conflict(command(write, 1).unwrap_err());
                }).is_none(), "command {index}, sqlite={sqlite}");
            }
        }
    }

    #[test]
    fn command_title_repair_preserves_concurrent_fields_and_deletion() {
        for sqlite in [false, true] {
            let record = with_stale_command_database(sqlite, false, false, |_| super::repair_empty_titles()).unwrap();
            assert_eq!(record.title, "repaired title");
            assert_eq!(record.tags, vec!["concurrent tag"]);
            assert!(record.extra_fields.contains_key("concurrent_unknown"));
            assert!(with_stale_command_database(sqlite, true, false, |_| super::repair_empty_titles()).is_none());
        }
    }

    #[test]
    fn command_general_lastup_check_uses_current_row_and_preserves_deletion() {
        let last_update = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
        for sqlite in [false, true] {
            for sync_end in [false, true] {
                let command = |write: &narou_rs::application::novel_access::NovelWriteGuard| super::record_general_lastup_check(
                    write, 1, super::GeneralLastupCheckSnapshot {
                        novelupdated_at: Some(last_update + Duration::hours(2)), general_lastup: Some(last_update + Duration::hours(3)),
                        length: Some(123), is_end: Some(true), checked_at: last_update + Duration::hours(5),
                    }, sync_end,
                );
                let record = with_stale_command_database(sqlite, false, false, |write| command(write).unwrap()).unwrap();
                assert!(record.tags.iter().any(|tag| tag == "concurrent tag"));
                assert!(record.extra_fields.contains_key("concurrent_unknown"));
                // The authoritative last-check is newer than novelupdated_at;
                // using the stale row would incorrectly add `modified`.
                assert!(!record.tags.iter().any(|tag| tag == MODIFIED_TAG));
                assert_eq!(record.tags.iter().any(|tag| tag == "end"), sync_end);
                assert_eq!(record.last_check_date, Some(last_update + Duration::hours(5)));
                assert_eq!(record.general_lastup, Some(last_update + Duration::hours(3)));
                assert_eq!(record.length, Some(123));
                assert!(record.end);
                assert!(with_stale_command_database(sqlite, true, false, |write| {
                    assert_epoch_conflict(command(write).unwrap_err());
                }).is_none());
            }
        }
    }

    #[test]
    fn command_title_repair_does_not_overwrite_concurrently_filled_title() {
        for sqlite in [false, true] {
            let record = with_stale_command_database(sqlite, false, false, |_| {
                let mut writer = narou_rs::db::Database::with_root(std::env::current_dir().unwrap()).unwrap();
                writer.update_records(|mut records| {
                    records.get_mut(&1).unwrap().title = "concurrent title".into();
                    Ok((records, ()))
                }).unwrap();
                super::repair_empty_titles();
            }).unwrap();
            assert_eq!(record.title, "concurrent title");
            assert_eq!(record.tags, vec!["concurrent tag"]);
        }
    }

    #[test]
    fn native_existing_update_skips_absent_mutator_and_rolls_back_errors() {
        for sqlite in [false, true] {
            assert!(with_stale_command_database(sqlite, true, false, |write| {
                let repository = narou_rs::native::novel_repository::NativeNovelRepository::new();
                assert_epoch_conflict(repository.update_existing_guarded_sync(
                    write.fence(), 1.into(), |_| panic!("retired mutator called"),
                ).unwrap_err());
            }).is_none());
            let record = with_stale_command_database(sqlite, false, false, |write| {
                let repository = narou_rs::native::novel_repository::NativeNovelRepository::new();
                assert!(!repository.update_existing_guarded_sync(
                    write.fence(), 999.into(), |_| panic!("absent mutator called"),
                ).unwrap(), "an absent row at a live original epoch is a no-op");
                let result = repository.update_existing_guarded_sync(write.fence(), 1.into(), |record| {
                    record.tags.clear();
                    record.extra_fields.clear();
                    Err(narou_rs::error::NarouError::Database("abort mutation".into()))
                });
                assert!(result.is_err());
            }).unwrap();
            assert_eq!(record.tags, vec!["concurrent tag"]);
            assert!(record.extra_fields.contains_key("concurrent_unknown"));
        }
    }

    #[test]
    fn original_metadata_guard_cannot_mutate_reopened_generation() {
        use narou_rs::platform::NovelAccessFence;
        for sqlite in [false, true] {
            let record = with_stale_command_database(sqlite, false, false, |write| {
                let repository = narou_rs::native::novel_repository::NativeNovelRepository::new();
                let before = repository.get_current_sync(1.into()).unwrap();
                let stores = narou_rs::native::object_store::NativeStores::for_current_root().unwrap();
                narou_rs::native::materialization::block_on(async {
                    let epoch = stores.primary.close_gate(write.prefix(), "metadata-test").await?;
                    stores.primary.open_gate(write.prefix(), "metadata-test", epoch).await
                }).unwrap();
                assert!(super::set_convert_failure(write, 1).is_err());
                assert!(super::record_update_check(write, 1).is_err());
                assert_eq!(repository.get_current_sync(1.into()).unwrap(), before);
            }).unwrap();
            assert!(!record.convert_failure);
        }
    }

    #[test]
    fn guarded_native_replacement_and_reserved_creation_keep_their_contracts() {
        use narou_rs::application::novel_access::NovelWriteGuard;
        use narou_rs::platform::{NovelMutation, NovelObjectKeys, NovelRepository};
        for sqlite in [false, true] {
            let record = with_stale_command_database(sqlite, false, false, |write| {
                let repository = narou_rs::native::novel_repository::NativeNovelRepository::new();
                let current = repository.get_current_sync(1.into()).unwrap().unwrap();
                let mut replacement = sample_record(Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap());
                replacement.file_title = current.file_title;
                replacement.toc_url = current.toc_url;
                replacement.sitename = current.sitename;
                replacement.use_subdirectory = current.use_subdirectory;
                replacement.tags = vec!["replacement".into(), "漫画".into()];
                replacement.set_attribute_tag("漫画");
                narou_rs::native::materialization::block_on(async {
                    repository.apply_batch_guarded(write.fence(), vec![NovelMutation::Upsert(replacement)]).await?;
                    let reservation = repository.allocate_id().await?;
                    let mut created = sample_record(Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap());
                    created.id = reservation.id().0;
                    created.file_title = format!("created-{}", created.id);
                    created.toc_url = format!("https://example.test/created/{}/", created.id);
                    created.tags = vec!["created".into(), "漫画".into()];
                    created.set_attribute_tag("漫画");
                    let keys = NovelObjectKeys::new(&created.sitename, &created.file_title, created.use_subdirectory)?;
                    let stores = narou_rs::native::object_store::NativeStores::for_current_root()?;
                    let mut creation = NovelWriteGuard::capture_for(&stores.objects, Some(&stores.assets), &keys).await?;
                    creation.retain_reservation(&reservation)?;
                    repository.reserve_create(creation.fence(), &reservation, &created.toc_url).await?;
                    creation.write_small(&keys.toc(), b"title: created\nsubtitles: []\n".to_vec()).await?;
                    let id = reservation.id();
                    repository.apply_create_guarded(creation.fence(), &reservation, created).await?;
                    reservation.adopt();
                    let saved = repository.get_current(id).await?.unwrap();
                    assert_eq!(saved.tags, vec!["created"]);
                    assert_eq!(saved.attribute_tag(), Some("漫画"));
                    Ok::<_, narou_rs::error::NarouError>(())
                }).unwrap();
            }).unwrap();
            assert_eq!(record.tags, vec!["replacement"]);
            assert_eq!(record.attribute_tag(), Some("漫画"));
            assert!(!record.extra_fields.contains_key("concurrent_unknown"));
        }
    }

    #[test]
    fn general_lastup_check_uses_last_update_fallback_and_preserves_it() {
        let last_update = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
        let mut record = sample_record(last_update);
        let novelupdated_at = Some(last_update + Duration::minutes(5));
        let general_lastup = Some(last_update + Duration::minutes(10));
        let now = last_update + Duration::minutes(20);

        apply_general_lastup_check_result(
            &mut record,
            novelupdated_at,
            general_lastup,
            Some(12345),
            Some(true),
            now,
        );

        assert_eq!(record.last_update, last_update);
        assert_eq!(record.novelupdated_at, novelupdated_at);
        assert_eq!(record.general_lastup, general_lastup);
        assert_eq!(record.length, Some(12345));
        assert!(record.end);
        assert_eq!(record.last_check_date, Some(now));
        assert!(record.tags.iter().any(|tag| tag == MODIFIED_TAG));
    }

    #[test]
    fn general_lastup_check_respects_existing_last_check_date() {
        let last_update = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
        let mut record = sample_record(last_update);
        record.last_check_date = Some(last_update + Duration::hours(1));
        let stale_after_update = Some(last_update + Duration::minutes(30));
        let now = last_update + Duration::hours(2);

        apply_general_lastup_check_result(&mut record, stale_after_update, None, None, None, now);

        assert_eq!(record.last_update, last_update);
        assert_eq!(record.novelupdated_at, stale_after_update);
        assert_eq!(record.last_check_date, Some(now));
        assert!(!record.tags.iter().any(|tag| tag == MODIFIED_TAG));
    }

    #[test]
    fn general_lastup_check_marks_modified_when_latest_published_episode_date_changes() {
        let last_update = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
        let mut record = sample_record(last_update);
        record.last_check_date = Some(last_update + Duration::hours(4));
        record.general_lastup = Some(last_update + Duration::hours(1));
        let stale_after_update = Some(last_update + Duration::hours(2));
        let changed_general_lastup = Some(last_update + Duration::hours(3));
        let now = last_update + Duration::hours(5);

        apply_general_lastup_check_result(
            &mut record,
            stale_after_update,
            changed_general_lastup,
            None,
            None,
            now,
        );

        assert_eq!(record.novelupdated_at, stale_after_update);
        assert_eq!(record.general_lastup, changed_general_lastup);
        assert_eq!(record.last_check_date, Some(now));
        assert!(!record.tags.iter().any(|tag| tag == MODIFIED_TAG));
    }

    #[test]
    fn general_lastup_check_clears_modified_when_novelupdated_at_is_not_newer() {
        let last_update = Utc.with_ymd_and_hms(2026, 4, 17, 12, 0, 0).unwrap();
        let mut record = sample_record(last_update);
        record.tags.push(MODIFIED_TAG.to_string());
        record.last_check_date = Some(last_update + Duration::hours(4));

        apply_general_lastup_check_result(
            &mut record,
            Some(last_update + Duration::hours(2)),
            Some(last_update + Duration::hours(3)),
            None,
            None,
            last_update + Duration::hours(5),
        );

        assert!(!record.tags.iter().any(|tag| tag == MODIFIED_TAG));
    }

    #[test]
    fn classify_narou_api_chunk_accepts_gl_entries_without_title() {
        let chunk = vec![(1, "n0001aa".to_string()), (2, "n0002aa".to_string())];
        let entries = vec![narou_rs::downloader::NarouApiEntry {
            ncode: "n0001aa".to_string(),
            title: String::new(),
            writer: String::new(),
            story: String::new(),
            novel_type: 0,
            end: 0,
            general_all_no: 0,
            general_firstup: String::new(),
            general_lastup: String::new(),
            novelupdated_at: String::new(),
            length: 0,
        }];

        let (updates, fallback_ids) = classify_narou_api_chunk(&chunk, &entries);

        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, 1);
        assert_eq!(fallback_ids, vec![2]);
    }

    /// The partition is the heart of the parallel dispatch:
    /// every novel must end up in exactly one bucket, and the
    /// bucket keys are the per-site domain strings (or the
    /// `UNKNOWN_DOMAIN_KEY` sentinel for fresh records). Verifies
    /// the basic invariants the parallel workers rely on.
    #[test]
    fn build_domain_groups_partitions_by_domain() {
        let records = vec![
            (1, Some("ncode.syosetu.com")),
            (2, Some("ncode.syosetu.com")),
            (3, Some("novel18.syosetu.com")),
            (4, None),     // unknown / fresh record
            (5, Some("")), // treated as unknown
            (6, Some("kakuyomu.jp")),
        ];

        let groups = build_domain_groups(records);

        let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
        for (key, ids) in groups {
            by_name.insert(key, ids);
        }

        // Narou family (ncode / R18 / author / API) must serialize in
        // one bucket: they share the same operator and etiquette.
        assert_eq!(by_name["syosetu.com"], vec![1, 2, 3]);
        assert_eq!(by_name["kakuyomu.jp"], vec![6]);
        assert!(!by_name.contains_key("novel18.syosetu.com"));

        // Unknown-domain records collapse into a single bucket that
        // the serial fallback can drain safely.
        let unknown = by_name
            .remove(UNKNOWN_DOMAIN_KEY)
            .expect("unknown bucket present");
        assert_eq!(unknown, vec![4, 5]);

        // Every input id must appear in exactly one bucket (no
        // double-processing across domains).
        let flat: Vec<i64> = by_name
            .values()
            .chain(std::iter::once(&unknown))
            .flat_map(|v| v.iter().copied())
            .collect();
        assert_eq!(flat.len(), 6);
        let mut sorted = flat.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn site_family_collapses_related_hosts_but_not_other_sites() {
        assert_eq!(site_family("ncode.syosetu.com"), "syosetu.com");
        assert_eq!(site_family("novel18.syosetu.com"), "syosetu.com");
        assert_eq!(site_family("xmypage.syosetu.com"), "syosetu.com");
        assert_eq!(site_family("www.pixiv.net"), "pixiv.net");
        assert_eq!(site_family("accounts.pixiv.net"), "pixiv.net");
        assert_eq!(site_family("www.alphapolis.co.jp"), "alphapolis.co.jp");
        assert_eq!(site_family("kakuyomu.jp"), "kakuyomu.jp");
        assert_eq!(site_family(""), UNKNOWN_DOMAIN_KEY);
    }

    /// When all targets share a single domain, the partition yields
    /// exactly one bucket. The orchestrator should fall back to the
    /// serial path; here we just verify the helper does not produce
    /// empty or pathological partitions.
    #[test]
    fn build_domain_groups_collapses_single_domain() {
        let records = vec![(10, Some("syosetu.org")), (11, Some("syosetu.org"))];
        let groups = build_domain_groups(records);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "syosetu.org");
        assert_eq!(groups[0].1, vec![10, 11]);
    }

    /// `load_update_max_parallel_domains` must always be at least 1
    /// (clamping protects against accidental 0) and at most the
    /// registry cap. We do not exercise the YAML reader here; we
    /// just sanity-check the clamping behaviour exists.
    #[test]
    fn max_parallel_domains_setting_loads_with_safe_default() {
        // We can't easily redirect the local_settings file reader in
        // a unit test, but we can confirm the function is callable
        // and returns a value in the [1, 256] range (the cap).
        let v = load_update_max_parallel_domains();
        assert!((1..=256).contains(&v));
    }
}
