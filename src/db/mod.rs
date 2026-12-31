#[cfg(feature = "native-runtime")]
pub mod database;
#[cfg(feature = "native-runtime")]
pub mod index_store;
#[cfg(feature = "native-runtime")]
pub mod inventory;
#[cfg(feature = "native-runtime")]
pub mod settings;
pub mod novel_codec;
pub mod novel_query;
pub mod object_query;
#[cfg(feature = "native-runtime")]
pub(crate) mod state_inventory;
pub mod novel_record;
pub mod paths;
pub mod sort;
pub mod ruby_time;

#[cfg(all(test, feature = "native-runtime"))]
pub(crate) mod memory_probe {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct MemoryProbe {
        pub(crate) load_all_records_calls: usize,
        pub(crate) loaded_rows: usize,
        pub(crate) max_loaded_rows: usize,
        pub(crate) snapshot_rebuilds: usize,
    }

    thread_local! {
        static PROBE: Cell<MemoryProbe> = const { Cell::new(MemoryProbe {
            load_all_records_calls: 0,
            loaded_rows: 0,
            max_loaded_rows: 0,
            snapshot_rebuilds: 0,
        }) };
    }

    pub(crate) fn reset() {
        PROBE.with(|probe| probe.set(MemoryProbe::default()));
    }

    pub(crate) fn snapshot() -> MemoryProbe {
        PROBE.with(Cell::get)
    }

    pub(crate) fn record_load_all(rows: usize) {
        PROBE.with(|cell| {
            let mut probe = cell.get();
            probe.load_all_records_calls += 1;
            probe.loaded_rows += rows;
            probe.max_loaded_rows = probe.max_loaded_rows.max(rows);
            cell.set(probe);
        });
    }

    pub(crate) fn record_snapshot_rebuild() {
        PROBE.with(|cell| {
            let mut probe = cell.get();
            probe.snapshot_rebuilds += 1;
            cell.set(probe);
        });
    }
}

#[cfg(feature = "native-runtime")]
pub use database::Database;
pub use sort::{compare_records_by_key, sort_key_valid, sort_keys, SORT_KEYS};
#[cfg(feature = "native-runtime")]
pub use inventory::narou_root_exists;
pub use novel_record::NovelRecord;
#[cfg(feature = "native-runtime")]
pub use paths::{
    create_subdirectory_name, existing_novel_dir_for_record, novel_dir_for_record,
};
#[cfg(all(feature = "worker-runtime", not(feature = "native-runtime")))]
pub use paths::{create_subdirectory_name, novel_dir_for_record};

#[cfg(feature = "native-runtime")]
use parking_lot::Mutex;

#[cfg(feature = "native-runtime")]
use crate::error::{NarouError, Result};

#[cfg(feature = "native-runtime")]
pub static DATABASE: Mutex<Option<Database>> = Mutex::new(None);

#[cfg(feature = "native-runtime")]
pub fn init_database() -> Result<()> {
    // CLI entry points and individual commands both call this in one process
    // (as do Web job children). When the initialized database already belongs
    // to the current library, reuse it instead of re-reading every record and
    // rebuilding the indexes a second time.
    if let Ok(root) = crate::db::inventory::find_narou_root()
        && let Some(db) = DATABASE.lock().as_ref()
        && db.archive_root().parent() == Some(root.as_path())
    {
        return Ok(());
    }
    let mut db = Database::new()?;
    let sites = crate::downloader::site_setting::effective_site_settings();
    if db.all_records().values().any(|record| crate::application::attribute_tags::needs_initialization(record.as_ref(), &sites)) {
        db.update_records(|mut records| {
            for record in records.values_mut() {
                crate::application::attribute_tags::initialize_record(record, &sites);
            }
            Ok((records, ()))
        })?;
    }
    *DATABASE.lock() = Some(db);
    // 既存バーチャル小説の属性タグを、メンバーの属性構成に合わせて整合させる。
    // 混在しているものは保存済みの値を維持し、単一種別なら自動分類の値へ直す。
    // メンバーが見つからないものは既存値をそのまま残す。
    if let Err(error) = crate::native::virtual_novel::reconcile_attribute_tags() {
        tracing::warn!("バーチャル小説の属性タグを整合できません: {error}");
    }
    Ok(())
}

#[cfg(feature = "native-runtime")]
pub fn with_database<F, T>(f: F) -> Result<T>
where
    F: FnOnce(&Database) -> Result<T>,
{
    let guard = DATABASE.lock();
    let db = guard
        .as_ref()
        .ok_or_else(|| NarouError::Database("Database not initialized".to_string()))?;
    f(db)
}

#[cfg(feature = "native-runtime")]
pub fn with_database_mut<F, T>(f: F) -> Result<T>
where
    F: FnOnce(&mut Database) -> Result<T>,
{
    let mut guard = DATABASE.lock();
    let db = guard
        .as_mut()
        .ok_or_else(|| NarouError::Database("Database not initialized".to_string()))?;
    f(db)
}
