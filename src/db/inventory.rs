use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::SystemTime;

use parking_lot::Mutex;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::NovelRecord;
use crate::error::{NarouError, Result};

const CACHE_MAX_SIZE: usize = 200;
const CACHE_TARGET_SIZE: usize = 160;
pub(crate) const MAX_YAML_SIZE_BYTES: u64 = 256 * 1024 * 1024;

const PROTECTED_KEYS: &[&str] = &[
    "local_setting",
    "database",
    "global_setting",
    "latest_convert",
    "database_index",
];

#[derive(Debug)]
struct CacheEntry {
    data: String,
    origin_mtime: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    name: String,
    scope: InventoryScope,
}

// Unlike the inventory mtime cache, authoritative database callers also
// accept direct writes from narou.rb and other processes. Compare file bytes
// even when the mtime (and length) are unchanged.
#[derive(Default)]
struct NovelRecordSnapshot {
    source: String,
    records: Arc<BTreeMap<i64, NovelRecord>>,
}

pub struct Inventory {
    root_dir: PathBuf,
    cache: Mutex<InventoryCache>,
    novel_records: Mutex<NovelRecordSnapshot>,
    /// SQLite-backed management state (P2). `Some` only when the instance's
    /// root owns the process-wide `.narou/db.sqlite` and no legacy escape
    /// hatch is active.
    #[cfg(feature = "native-runtime")]
    state: Option<crate::native::sqlite::state::StateDb>,
}

struct InventoryCache {
    entries: HashMap<CacheKey, CacheEntry>,
    access_order: Vec<CacheKey>,
}

impl InventoryCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            access_order: Vec::new(),
        }
    }

    fn touch(&mut self, key: &CacheKey) {
        if self.entries.contains_key(key) {
            self.access_order.retain(|existing| existing != key);
            self.access_order.push(key.clone());
        }
    }

    fn remember(&mut self, key: CacheKey, data: String, origin_mtime: Option<SystemTime>) {
        if !self.entries.contains_key(&key) && self.entries.len() >= CACHE_MAX_SIZE {
            self.evict_if_needed();
        }
        self.entries.insert(key.clone(), CacheEntry { data, origin_mtime });
        self.touch(&key);
    }

    fn evict_if_needed(&mut self) {
        if self.entries.len() >= CACHE_MAX_SIZE {
            while self.entries.len() > CACHE_TARGET_SIZE {
                if let Some(evict_key) = self.access_order.first() {
                    if PROTECTED_KEYS.contains(&evict_key.name.as_str()) {
                        if self.access_order.len() <= 1 {
                            break;
                        }
                        self.access_order.rotate_left(1);
                        continue;
                    }
                    let key = evict_key.clone();
                    self.access_order.remove(0);
                    self.entries.remove(&key);
                } else {
                    break;
                }
            }
        }
    }
}

impl Inventory {
    pub fn new(root_dir: PathBuf) -> Self {
        #[cfg(feature = "native-runtime")]
        let state = crate::native::sqlite::state::active_for(&root_dir.join(".narou"));
        Self {
            root_dir,
            cache: Mutex::new(InventoryCache::new()),
            novel_records: Mutex::default(),
            #[cfg(feature = "native-runtime")]
            state,
        }
    }

    pub fn with_default_root() -> Result<Self> {
        let root = find_narou_root()?;
        Ok(Self::new(root))
    }

    pub(crate) fn inventory_path(&self, name: &str, scope: InventoryScope) -> PathBuf {
        let dir = match scope {
            InventoryScope::Local => self.root_dir.join(".narou"),
            InventoryScope::Global => global_setting_dir(&self.root_dir),
        };
        dir.join(format!("{}.yaml", name))
    }

    pub(crate) fn read_novel_records(&self) -> Result<Arc<BTreeMap<i64, NovelRecord>>> {
        let path = self.inventory_path("database", InventoryScope::Local);
        self.parse_novel_records(Cow::Owned(read_optional_yaml_file(&path)?))
    }

    pub(crate) fn parse_novel_records(&self, raw: Cow<'_, str>) -> Result<Arc<BTreeMap<i64, NovelRecord>>> {
        let mut snapshot = self.novel_records.lock();
        if snapshot.source != raw {
            let mut records: BTreeMap<i64, NovelRecord> =
                if raw.trim().is_empty() { BTreeMap::new() } else { serde_yaml::from_str(&raw)? };
            for (&id, record) in &mut records {
                record.id = id;
            }
            *snapshot = NovelRecordSnapshot { source: raw.into_owned(), records: Arc::new(records) };
        }
        Ok(Arc::clone(&snapshot.records))
    }

    /// Seed the parser cache with this writer's committed YAML and typed
    /// postimage. Authoritative readers still compare the current file bytes.
    pub(crate) fn remember_novel_records(&self, source: String, records: Arc<BTreeMap<i64, NovelRecord>>) {
        *self.novel_records.lock() = NovelRecordSnapshot { source, records };
    }

    fn cache_key(name: &str, scope: InventoryScope) -> CacheKey {
        CacheKey {
            name: name.to_string(),
            scope,
        }
    }

    pub fn load_raw(&self, name: &str, scope: InventoryScope) -> Result<String> {
        #[cfg(feature = "native-runtime")]
        if let Some(payload) = self.state_load_raw(name, scope)? {
            return Ok(payload);
        }
        let path = self.inventory_path(name, scope);
        let cache_key = Self::cache_key(name, scope);
        let current_mtime = file_mtime(&path);
        {
            let mut cache = self.cache.lock();
            if let Some(entry) = cache.entries.get(&cache_key)
                && entry.origin_mtime == current_mtime
            {
                let data = entry.data.clone();
                cache.touch(&cache_key);
                return Ok(data);
            }
        }

        let content = read_optional_yaml_file(&path)?;

        #[cfg(feature = "native-runtime")]
        if content.trim().is_empty()
            && scope == InventoryScope::Global
            && let Some(payload) = self.legacy_global_payload()?
        {
            // Older builds imported the global settings map into this
            // library's `app_state` and renamed the file away, which hid the
            // settings from other libraries and from narou.rb. Put the file
            // back on first read and drop the stale row.
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            atomic_write(&path, &payload)?;
            self.cache
                .lock()
                .remember(cache_key, payload.clone(), file_mtime(&path));
            return Ok(payload);
        }

        self.cache
            .lock()
            .remember(cache_key, content.clone(), current_mtime);
        Ok(content)
    }

    /// Legacy `app_state(global, global_setting)` row, if an older build left
    /// one behind. Removed once the file has been restored from it.
    #[cfg(feature = "native-runtime")]
    fn legacy_global_payload(&self) -> Result<Option<String>> {
        let Some(state) = &self.state else {
            return Ok(None);
        };
        let Some(payload) = state.get_raw("global", "global_setting")? else {
            return Ok(None);
        };
        if payload.trim().is_empty() {
            state.delete_raw("global", "global_setting")?;
            return Ok(None);
        }
        state.delete_raw("global", "global_setting")?;
        Ok(Some(payload))
    }

    pub fn save_raw(&self, name: &str, scope: InventoryScope, content: &str) -> Result<()> {
        #[cfg(feature = "native-runtime")]
        if self.state_save_raw(name, scope, content)? {
            return Ok(());
        }
        let path = self.inventory_path(name, scope);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&path, content)?;
        self.cache
            .lock()
            .remember(Self::cache_key(name, scope), content.to_string(), file_mtime(&path));
        Ok(())
    }

    pub fn load<T: DeserializeOwned>(&self, name: &str, scope: InventoryScope) -> Result<T> {
        let raw = self.load_raw(name, scope)?;
        if raw.is_empty() {
            let default: HashMap<String, serde_yaml::Value> = HashMap::new();
            return Ok(serde_yaml::from_value(serde_yaml::to_value(default)?)?);
        }
        Ok(serde_yaml::from_str(&raw)?)
    }

    pub fn save<T: Serialize>(&self, name: &str, scope: InventoryScope, data: &T) -> Result<()> {
        let content = serialize_yaml_content(data)?;
        self.save_raw(name, scope, &content)
    }

    pub fn update_yaml<T, D, F>(&self, name: &str, scope: InventoryScope, update: F) -> Result<T>
    where
        D: DeserializeOwned + Default + Serialize,
        F: FnOnce(D) -> Result<(D, T)>,
    {
        #[cfg(feature = "native-runtime")]
        if self.state_managed(name)
            && let Some(state) = &self.state
        {
            let (content, result) = state.update_raw(Self::state_scope(scope), name, |raw| {
                let current = if raw.trim().is_empty() { D::default() } else { serde_yaml::from_str(raw)? };
                let (next, result) = update(current)?;
                Ok((serialize_yaml_content(&next)?, result))
            })?;
            self.cache.lock().remember(Self::cache_key(name, scope), content, None);
            return Ok(result);
        }
        let path = self.inventory_path(name, scope);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let (content, result) = update_locked_yaml_file::<T, D, _>(&path, update)?;
        self.cache
            .lock()
            .remember(Self::cache_key(name, scope), content, file_mtime(&path));
        Ok(result)
    }

    #[cfg(feature = "native-runtime")]
    fn state_managed(&self, name: &str) -> bool {
        self.state.is_some() && crate::db::state_inventory::inventory_managed(name)
    }

    #[cfg(feature = "native-runtime")]
    fn state_scope(scope: InventoryScope) -> &'static str {
        match scope {
            InventoryScope::Global => "global",
            InventoryScope::Local => "inv",
        }
    }

    #[cfg(feature = "native-runtime")]
    fn state_load_raw(
        &self,
        name: &str,
        scope: InventoryScope,
    ) -> Result<Option<String>> {
        if !self.state_managed(name) {
            return Ok(None);
        }
        let Some(state) = &self.state else {
            return Ok(None);
        };
        match state.get_raw(Self::state_scope(scope), name)? {
            Some(payload) => Ok(Some(payload)),
            // A missing SQLite row is empty managed state, not permission to
            // resurrect a retired compatibility/export file through the cache.
            None => Ok(Some(String::new())),
        }
    }

    #[cfg(feature = "native-runtime")]
    fn state_save_raw(
        &self,
        name: &str,
        scope: InventoryScope,
        content: &str,
    ) -> Result<bool> {
        if !self.state_managed(name) {
            return Ok(false);
        }
        let Some(state) = &self.state else {
            return Ok(false);
        };
        state.set_raw(Self::state_scope(scope), name, content)?;
        self.cache.lock().remember(
            Self::cache_key(name, scope),
            content.to_string(),
            None,
        );
        Ok(true)
    }

    pub fn clear_cache(&self) {
        let mut cache = self.cache.lock();
        cache.entries.clear();
        cache.access_order.clear();
    }

    pub fn unload(&self, name: &str) {
        let mut cache = self.cache.lock();
        cache.entries.retain(|key, _| key.name != name);
        cache.access_order.retain(|key| key.name != name);
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }
}

static PROCESS_WRITE_LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<StdMutex<()>>>>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InventoryScope {
    Local,
    Global,
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

pub(crate) fn atomic_write(path: &Path, content: &str) -> Result<()> {
    with_exclusive_file_lock(path, || atomic_write_locked(path, content))
}

pub fn update_locked_yaml_file<T, D, F>(path: &Path, update: F) -> Result<(String, T)>
where
    D: DeserializeOwned + Default + Serialize,
    F: FnOnce(D) -> Result<(D, T)>,
{
    with_locked_file_update(path, |raw| {
        let current = if raw.is_empty() {
            D::default()
        } else {
            serde_yaml::from_str(raw)?
        };
        let (updated, result) = update(current)?;
        let content = serialize_yaml_content(&updated)?;
        Ok((content, result))
    })
}

pub(crate) fn with_locked_file_update<T, F>(path: &Path, update: F) -> Result<(String, T)>
where
    F: FnOnce(&str) -> Result<(String, T)>,
{
    with_exclusive_file_lock(path, || {
        let current = read_optional_yaml_file(path)?;
        let (new_content, result) = update(&current)?;
        if new_content != current {
            atomic_write_locked(path, &new_content)?;
        }
        Ok((new_content, result))
    })
}

pub(crate) fn compare_locked_file_content(path: &Path, expected: &str, replacement: &str) -> Result<bool> {
    with_exclusive_file_lock(path, || {
        let current = read_optional_yaml_file(path)?;
        if current != expected {
            return Ok(false);
        }
        if current != replacement {
            atomic_write_locked(path, replacement)?;
        }
        Ok(true)
    })
}

pub(crate) fn with_exclusive_file_lock<T, F>(path: &Path, operation: F) -> Result<T>
where
    F: FnOnce() -> Result<T>,
{
    let process_lock = process_write_lock_for(path);
    let _process_guard = process_lock.lock().unwrap_or_else(|e| e.into_inner());
    let lock_path = lock_file_path(path);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    // Never unlink a lock file here: another process may already hold the
    // old inode while a new opener creates a second file at the same path,
    // which would let two writers enter this critical section at once.
    crate::native::fs_retry::lock_with_retry(
        &lock_file,
        true,
        crate::native::fs_retry::OS_LOCK_RETRY_TIMEOUT,
    )
    .map_err(|error| {
        if crate::native::fs_retry::is_lock_contention(&error) {
            NarouError::Platform(format!(
                "novel_busy: OS file lock is held: {}",
                lock_path.display()
            ))
        } else {
            error.into()
        }
    })?;
    let result = operation();
    let _ = lock_file.unlock();
    result
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_PUBLICATION: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn fail_after_publication(path: PathBuf) {
    FAIL_AFTER_PUBLICATION.with(|slot| *slot.borrow_mut() = Some(path));
}

pub(crate) fn atomic_write_locked(path: &Path, content: &str) -> Result<()> {
    let retries = 20u32;
    let mut last_error = None;

    for attempt in 0..retries {
        let (mut file, tmp_path) = temporary_write_file(path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);

        match fs::rename(&tmp_path, path) {
            Ok(_) => {
                #[cfg(test)]
                if FAIL_AFTER_PUBLICATION.with(|slot| slot.borrow_mut().take_if(|expected| expected == path).is_some()) {
                    return Err(std::io::Error::other("injected post-publication sync failure").into());
                }
                crate::compat::fsync_parent_dir(path)?;
                return Ok(());
            }
            Err(e) => {
                last_error = Some(e);
                let _ = fs::remove_file(&tmp_path);
                if cfg!(windows) && attempt + 1 < retries {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
                break;
            }
        }
    }

    Err(NarouError::Io(last_error.unwrap_or_else(|| {
        std::io::Error::other(format!("failed to atomically write {}", path.display()))
    })))
}

pub(crate) fn serialize_yaml_content<T: Serialize>(data: &T) -> Result<String> {
    let mut content = serde_yaml::to_string(data)?;
    // Strip the `---` document-start header that serde_yaml emits by default,
    // to match Ruby Psych output and keep files byte-compatible with narou.rb.
    if content.starts_with("---\n") {
        content.drain(..4);
    } else if content.starts_with("---") {
        // Handle `---` without trailing newline (unlikely but safe)
        let after = content[3..].trim_start_matches('\r').trim_start_matches('\n');
        content = after.to_string();
    }
    Ok(content)
}

pub(crate) fn read_optional_yaml_file(path: &Path) -> Result<String> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if metadata.len() > MAX_YAML_SIZE_BYTES {
                return Err(NarouError::Database(format!(
                    "{} exceeds maximum supported YAML size ({} bytes)",
                    path.display(),
                    MAX_YAML_SIZE_BYTES
                )));
            }
            match fs::read_to_string(path) {
                Ok(content) => Ok(content),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
                Err(e) => Err(NarouError::Io(e)),
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(NarouError::Io(e)),
    }
}

pub(crate) fn ensure_yaml_size_limit(path: &Path) -> Result<()> {
    let size = fs::metadata(path)?.len();
    if size > MAX_YAML_SIZE_BYTES {
        return Err(NarouError::Database(format!(
            "{} exceeds maximum supported YAML size ({} bytes)",
            path.display(),
            MAX_YAML_SIZE_BYTES
        )));
    }
    Ok(())
}

fn temporary_write_file(path: &Path) -> Result<(fs::File, PathBuf)> {
    let filename = path.file_name().and_then(|name| name.to_str()).unwrap_or("inventory");
    let tempfile = tempfile::Builder::new()
        .prefix(&format!(".{filename}."))
        .suffix(".tmp")
        .rand_bytes(16)
        .tempfile_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    tempfile.keep().map_err(|e| NarouError::Io(e.error))
}

fn lock_file_path(path: &Path) -> PathBuf {
    let filename = path.file_name().and_then(|name| name.to_str()).unwrap_or("inventory");
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{filename}.lock"))
}

fn process_write_lock_for(path: &Path) -> Arc<StdMutex<()>> {
    let key = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut locks = PROCESS_WRITE_LOCKS
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    locks
        .entry(key)
        .or_insert_with(|| Arc::new(StdMutex::new(())))
        .clone()
}

/// `.narou/` を持つディレクトリが CWD かその親にあるか。未初期化のディレクトリでは
/// 設定やサイト定義の読み込み対象が無いので、呼び出し側で読み込みを省く判断に使う。
pub fn narou_root_exists() -> bool {
    find_narou_root().is_ok()
}

pub(crate) fn find_narou_root() -> Result<PathBuf> {
    #[cfg(feature = "native-runtime")]
    if let Some(root) = crate::server_profile::library_root() {
        return if root.join(".narou").exists() {
            Ok(root)
        } else {
            Err(NarouError::Database(format!(
                ".narou directory not found under NAROU_RS_LIBRARY ({})",
                root.display()
            )))
        };
    }
    let mut current = std::env::current_dir()?;
    loop {
        if current.join(".narou").exists() {
            return Ok(current);
        }
        if !current.pop() {
            return Err(NarouError::Database(
                ".narou directory not found in any parent directory".to_string(),
            ));
        }
    }
}

/// narou.rb prefers a library-local `.narousetting` directory when present.
pub(crate) fn global_setting_dir(root: &Path) -> PathBuf {
    #[cfg(feature = "native-runtime")]
    if let Ok(configured) = std::env::var("NAROU_RS_CONFIG_DIR") {
        let configured = configured.trim();
        if !configured.is_empty() {
            return PathBuf::from(configured);
        }
    }
    let local = root.join(".narousetting");
    if local.is_dir() { local } else { dirs_home().join(".narousetting") }
}

fn dirs_home() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/"))
        })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs::OpenOptions;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, SystemTime};

    use super::{
        CACHE_MAX_SIZE, CACHE_TARGET_SIZE, Inventory, InventoryScope, MAX_YAML_SIZE_BYTES,
        NarouError,
    };

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn load_raw_reloads_when_file_mtime_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();
        let path = narou_dir.join("local_setting.yaml");
        std::fs::write(&path, "foo: 1\n").unwrap();

        let inventory = Inventory::new(root);
        assert_eq!(
            inventory
                .load_raw("local_setting", InventoryScope::Local)
                .unwrap(),
            "foo: 1\n"
        );

        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, "foo: 2\n").unwrap();
        assert_eq!(
            inventory
                .load_raw("local_setting", InventoryScope::Local)
                .unwrap(),
            "foo: 2\n"
        );
    }

    #[test]
    fn unload_drops_cached_entry_for_all_scopes_with_same_name() {
        let _guard = env_lock().lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        let global_dir = root.join(".narousetting");
        std::fs::create_dir_all(&narou_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();
        let old_userprofile = std::env::var_os("USERPROFILE");
        let old_home = std::env::var_os("HOME");
        unsafe {
            std::env::set_var("USERPROFILE", &root);
            std::env::set_var("HOME", &root);
        }
        std::fs::write(narou_dir.join("local_setting.yaml"), "foo: local\n").unwrap();
        std::fs::write(global_dir.join("local_setting.yaml"), "foo: global\n").unwrap();

        let inventory = Inventory::new(root);
        inventory.unload("local_setting");
        assert_eq!(
            inventory
                .load_raw("local_setting", InventoryScope::Local)
                .unwrap(),
            "foo: local\n"
        );
        assert_eq!(
            inventory
                .load_raw("local_setting", InventoryScope::Global)
                .unwrap(),
            "foo: global\n"
        );
        match old_userprofile {
            Some(value) => unsafe { std::env::set_var("USERPROFILE", value) },
            None => unsafe { std::env::remove_var("USERPROFILE") },
        }
        match old_home {
            Some(value) => unsafe { std::env::set_var("HOME", value) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }

    #[test]
    fn eviction_keeps_protected_entries() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = Inventory::new(root);

        inventory
            .load_raw("local_setting", InventoryScope::Local)
            .unwrap();
        for index in 0..CACHE_MAX_SIZE {
            inventory
                .load_raw(&format!("cache-{index}"), InventoryScope::Local)
                .unwrap();
        }

        let cache = inventory.cache.lock();
        assert_eq!(cache.entries.len(), CACHE_TARGET_SIZE + 1);
        assert!(cache
            .entries
            .keys()
            .any(|key| key.name == "local_setting" && key.scope == InventoryScope::Local));
    }

    #[test]
    fn load_raw_rejects_yaml_larger_than_size_limit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();
        let path = narou_dir.join("local_setting.yaml");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_YAML_SIZE_BYTES + 1).unwrap();

        let inventory = Inventory::new(root);
        let err = inventory
            .load_raw("local_setting", InventoryScope::Local)
            .unwrap_err();

        assert!(err.to_string().contains("maximum supported YAML size"));
    }

    #[test]
    fn update_yaml_performs_read_modify_write_under_same_helper() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();
        std::fs::write(narou_dir.join("freeze.yaml"), "1: true\n").unwrap();

        let inventory = Inventory::new(root.clone());
        inventory
            .update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
                "freeze",
                InventoryScope::Local,
                |mut frozen| {
                    frozen.insert(2, serde_yaml::Value::Bool(true));
                    frozen.remove(&1);
                    Ok((frozen, ()))
                },
            )
            .unwrap();

        let raw = std::fs::read_to_string(narou_dir.join("freeze.yaml")).unwrap();
        assert!(!raw.contains("1:"));
        assert!(raw.contains("2: true"));
        assert!(narou_dir.join("freeze.yaml.lock").exists());
    }

    #[test]
    fn stale_lock_file_is_reused_without_unlinking() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();
        let lock_path = narou_dir.join("freeze.yaml.lock");
        // The sentinel proves this exact file stayed in place: unlinking a
        // lock file that another process may already hold lets a new opener
        // create a second inode and breaks mutual exclusion.
        std::fs::write(&lock_path, "sentinel").unwrap();
        let lock_file = OpenOptions::new().write(true).open(&lock_path).unwrap();
        lock_file
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60)),
            )
            .unwrap();
        drop(lock_file);

        let inventory = Inventory::new(root);
        inventory
            .update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
                "freeze",
                InventoryScope::Local,
                |mut frozen| {
                    frozen.insert(1, serde_yaml::Value::Bool(true));
                    Ok((frozen, ()))
                },
            )
            .unwrap();

        assert!(lock_path.exists());
        assert_eq!(std::fs::read_to_string(&lock_path).unwrap(), "sentinel");
        let raw = std::fs::read_to_string(narou_dir.join("freeze.yaml")).unwrap();
        assert!(raw.contains("1: true"));
    }

    #[test]
    fn lock_file_remains_when_update_fails() {
        let _global = crate::test_support::global_state_guard();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let narou_dir = root.join(".narou");
        std::fs::create_dir_all(&narou_dir).unwrap();

        let inventory = Inventory::new(root);
        let result = inventory.update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
            "freeze",
            InventoryScope::Local,
            |_frozen| Err(NarouError::Database("boom".to_string())),
        );

        assert!(result.is_err());
        assert!(narou_dir.join("freeze.yaml.lock").exists());
    }
}
