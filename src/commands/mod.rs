use std::collections::HashMap;

use narou_rs::application::target_lookup::{TargetLookupPlan, UrlSource};
use narou_rs::compat::yaml_value_to_string;
use narou_rs::db::inventory::{Inventory, InventoryScope};
use narou_rs::downloader::site_setting::SiteSetting;
use narou_rs::error::NarouError;
use narou_rs::platform::repository::NovelLookup;
use narou_rs::queue::{JobType, PersistentQueue};

pub mod alias;
pub mod api;
pub mod backup;
pub mod browser;
pub mod clean;
pub mod convert;
pub mod author;
pub mod csv;
pub mod db;
pub mod diff;
pub mod download;
pub mod epub_order;
pub mod folder;
pub mod help;
pub mod hidden;
pub mod illust;
pub mod init;
pub mod inspect;
pub mod log;
pub mod login;
pub mod mail;
pub mod manage;
pub mod send;
pub mod setting;
pub mod trace;
pub mod transfer_archive;
pub mod virtual_novel;
pub mod update;
pub mod version;
pub mod web;

/// native `alias.yaml` (Local inventory スコープ) の別名表。
fn load_alias_map() -> HashMap<String, String> {
    narou_rs::db::with_database(|db| {
        let values: HashMap<String, serde_yaml::Value> =
            db.inventory().load("alias", InventoryScope::Local)?;
        Ok(narou_rs::application::aliases::alias_map_from_values(
            values,
        ))
    })
    .unwrap_or_default()
}


/// convert / clean / folder / illust / inspect / browser の共通ターゲット解決。
/// 探索順・URL fallback・title→ncode の規則は
/// `application::target_lookup::TargetLookupPlan::CONVERT` が唯一の定義。
fn resolve_target_to_id(target: &str) -> narou_rs::error::Result<Option<i64>> {
    let site_settings = narou_rs::downloader::site_setting::effective_site_settings();
    let lookup = narou_rs::native::novel_repository::NativeNovelRepository::new();
    resolve_target_to_id_with(target, TargetLookupPlan::CONVERT, &site_settings, &lookup)
}

/// Resolve a CLI target without turning storage failures into "not found".
/// `Ok(None)` means the lookup really returned no record; a busy/locked or
/// otherwise failing database is propagated to the caller's error output.
pub(crate) fn resolve_target_to_id_with(
    target: &str,
    plan: TargetLookupPlan,
    site_settings: &[SiteSetting],
    lookup: &dyn NovelLookup,
) -> narou_rs::error::Result<Option<i64>> {
    let aliases = load_alias_map();
    let record = narou_rs::application::target_lookup::resolve_target_record_sync(
        plan,
        &aliases,
        UrlSource::Settings(site_settings),
        target,
        lookup,
    )?;
    if record.is_none() {
        // A configured SQLite library whose open failed currently falls back
        // to an empty YAML database for diagnostics. Never present that empty
        // fallback as the novel having disappeared.
        if let Some(reason) = narou_rs::native::sqlite::state::current_configured_failure() {
            return Err(NarouError::Platform(format!(
                "sqlite storage unavailable: {reason}"
            )));
        }
    }
    Ok(record.map(|record| record.id))
}

fn latest_convert_target() -> Option<String> {
    let inventory = Inventory::with_default_root().ok()?;
    let latest: HashMap<String, serde_yaml::Value> = inventory
        .load("latest_convert", InventoryScope::Local)
        .ok()?;
    latest.get("id").and_then(yaml_value_to_string)
}

pub(crate) fn enqueue_web_convert_job(write: &narou_rs::application::novel_access::NovelWriteGuard, id: i64) -> Result<(), String> {
    let queue_path = std::env::current_dir()
        .map_err(|e| e.to_string())?
        .join(".narou")
        .join("queue.yaml");
    let queue = PersistentQueue::new(&queue_path).map_err(|e| e.to_string())?;
    let mut meta = serde_yaml::Mapping::new();
    meta.insert(serde_yaml::Value::String("write_origin".into()), serde_yaml::Value::String(serde_json::to_string(&write.origin()).map_err(|error| error.to_string())?));
    queue.push_with_legacy(JobType::Convert, &id.to_string(), "convert", vec![serde_yaml::Value::String(id.to_string())], meta)
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{latest_convert_target, resolve_target_to_id, resolve_target_to_id_with};
    use narou_rs::application::target_lookup::TargetLookupPlan;
    use chrono::{TimeZone, Utc};
    use narou_rs::db::{self, NovelRecord};
    use narou_rs::error::NarouError;
    use narou_rs::platform::repository::NovelLookup;
    use narou_rs::platform::{NovelFilter, NovelId};

    fn sample_record(id: i64, toc_url: &str, ncode: Option<&str>, title: &str) -> NovelRecord {
        NovelRecord {
            id,
            author: "author".to_string(),
            title: title.to_string(),
            file_title: format!("file-{id}"),
            toc_url: toc_url.to_string(),
            sitename: "小説家になろう".to_string(),
            novel_type: 1,
            end: false,
            last_update: Utc.with_ymd_and_hms(2026, 4, 20, 0, 0, 0).unwrap(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: Vec::new(),
            ncode: ncode.map(|value| value.to_string()),
            domain: None,
            general_all_no: None,
            length: None,
            suspend: false,
            is_narou: true,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: Default::default(),
        }
    }

    #[test]
    fn database_parity_latest_convert_target_reads_zero_id() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("latest_convert.yaml"),
            "id: 0\n",
        )
        .unwrap();

        assert_eq!(latest_convert_target().as_deref(), Some("0"));
    }

    #[test]
    fn resolve_target_to_id_accepts_id_ncode_url_and_alias() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("alias.yaml"),
            "sample: n9669bk\n",
        )
        .unwrap();

        db::init_database().unwrap();
        db::with_database_mut(|db| {
            db.insert(sample_record(
                0,
                "https://ncode.syosetu.com/n9669bk/",
                Some("n9669bk"),
                "sample title",
            ));
            db.save()?;
            Ok::<(), NarouError>(())
        })
        .unwrap();

        assert_eq!(resolve_target_to_id("0").unwrap(), Some(0));
        assert_eq!(resolve_target_to_id("n9669bk").unwrap(), Some(0));
        assert_eq!(
            resolve_target_to_id("https://ncode.syosetu.com/n9669bk/").unwrap(),
            Some(0)
        );
        assert_eq!(resolve_target_to_id("sample").unwrap(), Some(0));
    }

    struct FailingLookup;

    impl NovelLookup for FailingLookup {
        fn get(&self, _: NovelId) -> narou_rs::error::Result<Option<NovelRecord>> {
            Err(NarouError::Platform("sqlite: database is locked".to_string()))
        }
        fn find_by_toc_url(&self, _: &str) -> narou_rs::error::Result<Option<NovelRecord>> {
            Err(NarouError::Platform("sqlite: database is locked".to_string()))
        }
        fn find_by_ncode(&self, _: &str) -> narou_rs::error::Result<Option<NovelRecord>> {
            Err(NarouError::Platform("sqlite: database is locked".to_string()))
        }
        fn find_by_title(&self, _: &str) -> narou_rs::error::Result<Option<NovelRecord>> {
            Err(NarouError::Platform("sqlite: database is locked".to_string()))
        }
        fn scan_ids(
            &self,
            _: &NovelFilter,
            _: Option<NovelId>,
            _: usize,
        ) -> narou_rs::error::Result<Vec<NovelId>> {
            Err(NarouError::Platform("sqlite: database is locked".to_string()))
        }
    }

    #[test]
    fn resolve_target_to_id_propagates_storage_errors_instead_of_missing() {
        let error = resolve_target_to_id_with("16", TargetLookupPlan::CONVERT, &[], &FailingLookup)
            .expect_err("a locked lookup must not become Ok(None)");
        assert!(error.to_string().contains("database is locked"), "unexpected: {error}");
        assert!(
            resolve_target_to_id_with("16", TargetLookupPlan::UPDATE, &[], &FailingLookup).is_err(),
            "update target resolution must propagate the same failure"
        );
    }

    #[test]
    fn resolve_target_to_id_reports_unavailable_sqlite_instead_of_missing() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let narou_dir = temp.path().join(".narou");
        std::fs::create_dir_all(narou_dir.join("db.sqlite")).unwrap();
        std::fs::write(narou_dir.join("storage-backend"), "sqlite\n").unwrap();
        db::init_database().unwrap();
        let error = resolve_target_to_id("16").expect_err("empty fallback must not look like a missing novel");
        assert!(error.to_string().contains("sqlite storage unavailable"), "unexpected: {error}");
    }
}
