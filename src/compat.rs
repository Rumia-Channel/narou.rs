use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

use crate::converter::NovelConverter;
use crate::converter::device::Device;
use crate::converter::settings::NovelSettings;
use crate::converter::user_converter::UserConverter;
use crate::db::inventory::{Inventory, InventoryScope};
use crate::error::{NarouError, Result};
use crate::setting_core::SettingScope;
use unicode_normalization::UnicodeNormalization;

const DIGEST_CHOICES: &[(&str, &str)] = &[
    ("1", "このまま更新する"),
    ("2", "更新をキャンセル"),
    ("3", "更新をキャンセルして小説を凍結する"),
    ("4", "バックアップを作成する"),
    ("5", "最新のあらすじを表示する"),
    ("6", "小説ページをブラウザで開く"),
    ("7", "保存フォルダを開く"),
    ("8", "変換する"),
];
const DIGEST_DEFAULT: &str = "2";
pub const HIDE_CONSOLE_ENV: &str = "NAROU_RS_HIDE_CONSOLE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestChoice {
    Update,
    Cancel,
    CancelAndFreeze,
    Backup,
    ShowStory,
    OpenBrowser,
    OpenFolder,
    Convert,
}

pub fn inherited_hide_console_requested() -> bool {
    matches!(
        std::env::var(HIDE_CONSOLE_ENV).ok().as_deref(),
        Some("1" | "true" | "TRUE" | "yes" | "YES")
    ) || std::env::args().any(|arg| arg == "--hide-console")
}

pub fn configure_hidden_console_command(command: &mut Command) {
    if !inherited_hide_console_requested() {
        return;
    }

    command.env(HIDE_CONSOLE_ENV, "1");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        command.creation_flags(CREATE_NO_WINDOW);
    }
}

pub fn configure_web_subprocess_command(command: &mut Command) {
    configure_process_group_command(command);
    command.env("NAROU_RS_WEB_MODE", "1");
    configure_hidden_console_command(command);
}

pub fn configure_process_group_command(command: &mut Command) {
    // Unix 側では setsid(2) で新セッションリーダー化することで、
    // 親セッション終了時の SIGHUP (SSH 切断・端末クローズ等) が
    // 子プロセスに伝播しないようにする。setsid は新セッションと
    // 同時に新プロセスグループを作るため、process_group(0) よりも
    // デタッチの効果が強い。
    #[cfg(unix)]
    {
        use std::io;
        use std::os::unix::process::CommandExt;

        unsafe {
            command.pre_exec(|| {
                // setsid はプロセス自身がセッションリーダでない場合にのみ成功する。
                // 親が setsid 済みの子をさらに setsid しても害はない。
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Windows 側: 既存の挙動 (何もしない) を維持。Windows での
    // デタッチは呼び出し側で DETACHED_PROCESS 等のフラグを別途立てる。
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

pub fn terminate_process(pid: u32) -> io::Result<()> {
    terminate_process_tree(pid)
}

#[cfg(unix)]
fn terminate_process_tree(pid: u32) -> io::Result<()> {
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid is out of range"))?;

    if !send_signal_to_process_group_or_process(pid, libc::SIGTERM)? {
        return Ok(());
    }
    if wait_for_process_group_or_process_exit(pid, Duration::from_secs(2))? {
        return Ok(());
    }
    send_signal_to_process_group_or_process(pid, libc::SIGKILL)?;
    let _ = wait_for_process_group_or_process_exit(pid, Duration::from_millis(500));
    Ok(())
}

#[cfg(unix)]
fn send_signal_to_process_group_or_process(pid: i32, signal: i32) -> io::Result<bool> {
    unsafe {
        if libc::kill(-pid, signal) == 0 {
            return Ok(true);
        }
        let group_err = io::Error::last_os_error();
        if group_err.raw_os_error() != Some(libc::ESRCH) {
            return Err(group_err);
        }

        if libc::kill(pid, signal) == 0 {
            return Ok(true);
        }
        let process_err = io::Error::last_os_error();
        if process_err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(process_err)
    }
}

#[cfg(unix)]
fn wait_for_process_group_or_process_exit(pid: i32, timeout: Duration) -> io::Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match process_group_or_process_exists(pid)? {
            true if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            true => return Ok(false),
            false => return Ok(true),
        }
    }
}

#[cfg(unix)]
fn process_group_or_process_exists(pid: i32) -> io::Result<bool> {
    unsafe {
        if libc::kill(-pid, 0) == 0 {
            return Ok(true);
        }
        let group_err = io::Error::last_os_error();
        if group_err.raw_os_error() != Some(libc::ESRCH) {
            return Err(group_err);
        }

        if libc::kill(pid, 0) == 0 {
            return Ok(true);
        }
        let process_err = io::Error::last_os_error();
        if process_err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(process_err)
    }
}

#[cfg(windows)]
fn terminate_process_tree(pid: u32) -> io::Result<()> {
    let mut command = Command::new("taskkill");
    command
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    configure_hidden_console_command(&mut command);
    command.status().map(|_| ())
}

pub fn sanitize_java_command(command: &mut Command) -> &mut Command {
    command
        .env_remove("JAVA_TOOL_OPTIONS")
        .env_remove("_JAVA_OPTIONS")
        .env_remove("JDK_JAVA_OPTIONS")
        .env_remove("CLASSPATH")
}

pub fn canonicalize_existing_path(path: impl AsRef<Path>) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

#[cfg(unix)]
pub fn fsync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub fn fsync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn fsync_parent_dir(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fsync_dir(parent)
}

#[cfg(not(unix))]
pub fn fsync_parent_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// `dir` (または jpackage MSI 配置の `<dir>/app/`) から `AozoraEpub3.jar` を探す。
pub fn find_aozoraepub3_jar_in_dir(dir: &Path) -> Option<PathBuf> {
    let canonical_dir = canonicalize_existing_path(dir)?;
    for candidate in [
        canonical_dir.join("AozoraEpub3.jar"),
        canonical_dir.join("app").join("AozoraEpub3.jar"),
    ] {
        if candidate.is_file()
            && let Some(jar) = canonicalize_existing_path(candidate)
        {
            return Some(jar);
        }
    }
    None
}

/// AozoraEpub3 の資材 (`chuki_tag.txt` / `template/` / `gaiji/`) が置かれた
/// ディレクトリを解決する。jpackage MSI 版では `<dir>/app/` を返す。
pub fn resolve_aozora_assets_dir(dir: &Path) -> Option<PathBuf> {
    if let Some(jar) = find_aozoraepub3_jar_in_dir(dir) {
        return jar.parent().map(Path::to_path_buf);
    }
    let canonical_dir = canonicalize_existing_path(dir)?;
    let app_dir = canonical_dir.join("app");
    if app_dir.join("chuki_tag.txt").is_file()
        && let Some(resolved) = canonicalize_existing_path(app_dir)
    {
        return Some(resolved);
    }
    Some(canonical_dir)
}

/// jpackage MSI 版 (`<install_dir>/app/AozoraEpub3.jar` + `<install_dir>/runtime/bin/java`)
/// に同梱された JRE を探す。
pub fn resolve_bundled_java_for_jar(jar_path: &Path) -> Option<PathBuf> {
    let java_name = if cfg!(windows) { "java.exe" } else { "java" };
    let candidate = jar_path
        .parent()?
        .parent()?
        .join("runtime")
        .join("bin")
        .join(java_name);
    candidate
        .is_file()
        .then(|| canonicalize_existing_path(candidate))
        .flatten()
}

/// `aozoraepub3dir` 設定が指すディレクトリから変換ツールの実体を解決する。
/// Java 版 (`AozoraEpub3.jar` または jpackage 配置の `app/AozoraEpub3.jar`) を優先し、
/// 無ければ Rust 製 Lite のバイナリ (`AozoraEpub3_Lite.exe` / `AozoraEpub3.exe`、
/// 非 Windows は拡張子なし) を受け付ける。
pub fn canonicalize_aozoraepub3_tool_path(dir: &str) -> Option<PathBuf> {
    if let Some(jar) = find_aozoraepub3_jar_in_dir(Path::new(dir)) {
        return Some(jar);
    }
    let canonical_dir = canonicalize_existing_path(PathBuf::from(dir))?;
    [
        "AozoraEpub3_Lite.exe",
        "AozoraEpub3.exe",
        "AozoraEpub3_Lite",
        "AozoraEpub3",
    ]
    .into_iter()
    .find_map(|name| canonicalize_existing_path(canonical_dir.join(name)))
}

/// `aozoraepub3dir` 設定が指す AozoraEpub3 ディレクトリ。
///
/// Java 版を起動する場合はカレントディレクトリとして使われ、`chuki_*.txt` /
/// `gaiji/*.ttf` / `AozoraEpub3.ini` がここから読まれる。組み込みエンジンも
/// 同じ資産を読む必要があるため、ツール本体 (jar / exe) の有無とは独立に解決する。
pub fn aozora_assets_dir() -> Option<PathBuf> {
    let dir = load_global_setting_string("aozoraepub3dir")?;
    resolve_aozora_assets_dir(Path::new(&dir))
}

/// 組み込みエンジン (AozoraEpub3_Lite) の設定ディレクトリ。
///
/// 配布物の exe と同じ場所、または開発時のカレントディレクトリにある
/// `preset/` を返す。ここには `AozoraEpub3.ini.default` (同梱の既定値) と
/// `custom_chuki_tag.txt.default` があり、利用者は同じ名前の `.ini` /
/// `.txt` (配布物には含まれない) を作って上書きできる。外部 AozoraEpub3 の
/// `aozoraepub3dir` とは独立して編集できる (issue #45)。
pub fn lite_preset_dir() -> Option<PathBuf> {
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|parent| parent.join("preset"))),
        std::env::current_dir().ok().map(|cwd| cwd.join("preset")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find_map(canonicalize_existing_path)
}

/// 組み込み EPUB エンジンが読む資産ディレクトリ。
///
/// 旧来の `aozoraepub3dir` が有効ならそれを優先し、未設定 (または実在しない)
/// なら配布物の `preset/` へフォールバックする。CLI 変換と Web UI の
/// オンデマンド EPUB で同じ順序に解決し、経路ごとにカスタムの効き方が
/// 変わらないようにする。
pub fn embedded_epub_assets_dir() -> Option<PathBuf> {
    embedded_epub_assets_dir_from(aozora_assets_dir(), lite_preset_dir())
}

fn embedded_epub_assets_dir_from(
    aozora_assets: Option<PathBuf>,
    preset: Option<PathBuf>,
) -> Option<PathBuf> {
    aozora_assets.or(preset)
}

pub fn resolve_java_command_path() -> Option<PathBuf> {
    if let Some(path) =
        load_global_setting_string_with_aliases(&["java_path", "java-path", "javapath"])
        && let Some(canonical) = canonicalize_existing_path(PathBuf::from(path)) {
            return Some(canonical);
        }

    if let Some(java_home) = std::env::var_os("JAVA_HOME") {
        let java_name = if cfg!(windows) { "java.exe" } else { "java" };
        let java_path = PathBuf::from(java_home).join("bin").join(java_name);
        if let Some(canonical) = canonicalize_existing_path(java_path) {
            return Some(canonical);
        }
    }

    let locator = if cfg!(windows) { "where" } else { "which" };
    let mut command = Command::new(locator);
    command.arg("java");
    configure_hidden_console_command(&mut command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| canonicalize_existing_path(PathBuf::from(line)))
}

pub fn load_global_setting_value(key: &str) -> Option<serde_yaml::Value> {
    crate::db::settings::value(SettingScope::Global, key)
}

pub fn load_global_setting_string(key: &str) -> Option<String> {
    crate::db::settings::string(SettingScope::Global, key)
}

pub fn load_global_setting_string_with_aliases(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| load_global_setting_string(key))
}

pub fn load_local_setting_value(key: &str) -> Option<serde_yaml::Value> {
    crate::db::settings::value(SettingScope::Local, key)
}

pub fn load_local_setting_string(key: &str) -> Option<String> {
    load_local_setting_value(key).and_then(|v| yaml_value_to_string(&v))
}

/// 未設定なら `default` を返す bool 設定。既定 true の設定を「明示的に
/// false のときだけ切る」ために使う。
pub fn load_local_setting_bool_or(key: &str, default: bool) -> bool {
    load_local_setting_value(key)
        .and_then(|v| crate::setting_core::setting_bool_value(&v))
        .unwrap_or(default)
}

pub fn load_local_setting_bool(key: &str) -> bool {
    load_local_setting_bool_or(key, false)
}

pub fn relay_web_stream_to_console<R: io::Read>(
    reader: R,
    target_console: &str,
) -> std::result::Result<(), String> {
    let reader = BufReader::new(reader);
    for line in reader.lines() {
        println!(
            "{}",
            reroute_web_line_to_console(&line.map_err(|e| e.to_string())?, target_console)
        );
    }
    Ok(())
}

pub fn reroute_web_line_to_console(text: &str, target_console: &str) -> String {
    if let Some(json_str) = text.strip_prefix(crate::progress::WS_LINE_PREFIX)
        && let Ok(mut message) =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json_str)
        {
            message.insert(
                "target_console".to_string(),
                serde_json::Value::String(target_console.to_string()),
            );
            return format!(
                "{}{}",
                crate::progress::WS_LINE_PREFIX,
                serde_json::Value::Object(message)
            );
        }
    format!(
        "{}{}",
        crate::progress::WS_LINE_PREFIX,
        serde_json::json!({
            "type": "echo",
            "body": text,
            "target_console": target_console
        })
    )
}

pub fn load_local_setting_list(key: &str) -> Vec<String> {
    match load_local_setting_value(key) {
        Some(serde_yaml::Value::Sequence(values)) => values
            .into_iter()
            .filter_map(|v| yaml_value_to_string(&v))
            .collect(),
        Some(serde_yaml::Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

pub fn yaml_value_to_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub fn current_device() -> Option<Device> {
    if device_outputs_disabled_in_runtime() {
        return None;
    }
    let raw = load_local_setting_string("device")?;
    let device = raw.parse::<Device>().unwrap_or(Device::Text);
    (device != Device::Text).then_some(device)
}

/// コンテナ / サーバー運用では端末別出力を使用しない。
pub fn device_outputs_disabled_in_runtime() -> bool {
    device_outputs_disabled_for(
        crate::version::is_container_runtime(),
        crate::server_profile::is_server(),
    )
}

/// 実行種別から端末別出力の無効化を判定する。
pub fn device_outputs_disabled_for(container: bool, server_profile: bool) -> bool {
    container || server_profile
}

pub fn load_frozen_ids() -> Result<HashSet<i64>> {
    crate::db::with_database(|db| load_frozen_ids_from_inventory(db.inventory()))
}

pub fn load_frozen_ids_from_inventory(inventory: &Inventory) -> Result<HashSet<i64>> {
    let frozen: HashMap<i64, serde_yaml::Value> =
        inventory.load("freeze", InventoryScope::Local)?;
    Ok(frozen.into_keys().collect())
}

pub fn load_locked_ids_from_inventory(inventory: &Inventory) -> Result<HashSet<i64>> {
    let locked: HashMap<i64, serde_yaml::Value> = inventory.load("lock", InventoryScope::Local)?;
    Ok(locked.into_keys().collect())
}

/// Novels a running child says it is working on right now.
///
/// `lock.yaml` is written by the child that owns a novel (`convert`,
/// `download`, `update`) and cleared when it finishes. Entries older than
/// `max_age` are ignored so a killed child cannot block a novel forever.
pub fn load_active_locked_ids(max_age: std::time::Duration) -> Result<HashSet<i64>> {
    let inventory = Inventory::with_default_root()?;
    let locked: HashMap<i64, serde_yaml::Value> = inventory.load("lock", InventoryScope::Local)?;
    let now = chrono::Local::now();
    Ok(locked
        .into_iter()
        .filter(|(_, value)| lock_is_fresh(value, now, max_age))
        .map(|(id, _)| id)
        .collect())
}

/// A lock value is `%Y-%m-%d %H:%M:%S%.9f %:z` in local time. Unparseable or
/// future values count as fresh (a clock change must not unlock a novel).
fn lock_is_fresh(value: &serde_yaml::Value, now: chrono::DateTime<chrono::Local>, max_age: std::time::Duration) -> bool {
    let Some(text) = value.as_str() else {
        return true;
    };
    let Ok(when) = chrono::DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.9f %:z") else {
        return true;
    };
    match now.signed_duration_since(when.with_timezone(&chrono::Local)).to_std() {
        Ok(age) => age <= max_age,
        Err(_) => true,
    }
}

pub struct NovelLockGuard {
    inventory: Option<Inventory>,
    id: Option<i64>,
}

impl NovelLockGuard {
    pub fn acquire(id: Option<i64>) -> Result<Self> {
        let Some(id) = id else {
            return Ok(Self {
                inventory: None,
                id: None,
            });
        };

        let inventory = Inventory::with_default_root()?;
        inventory.update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
            "lock",
            InventoryScope::Local,
            |mut locked| {
                locked.insert(id, current_lock_timestamp());
                Ok((locked, ()))
            },
        )?;

        Ok(Self {
            inventory: Some(inventory),
            id: Some(id),
        })
    }
}

impl Drop for NovelLockGuard {
    fn drop(&mut self) {
        let (Some(inventory), Some(id)) = (&self.inventory, self.id) else {
            return;
        };
        let _ = inventory.update_yaml::<(), HashMap<i64, serde_yaml::Value>, _>(
            "lock",
            InventoryScope::Local,
            |mut locked| {
                locked.remove(&id);
                Ok((locked, ()))
            },
        );
    }
}

fn current_lock_timestamp() -> serde_yaml::Value {
    serde_yaml::Value::String(
        chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.9f %:z")
            .to_string(),
    )
}

pub fn record_is_frozen(record: &crate::db::NovelRecord, frozen_ids: &HashSet<i64>) -> bool {
    // upstream の Narou.novel_frozen? は freeze inventory だけを見る。
    // `frozen` という名前のタグは upstream では意味を持たない。
    crate::platform::repository::record_is_frozen(
        record,
        Some(frozen_ids),
        crate::platform::repository::FreezeReadMode::InventoryOnly,
    )
}

pub fn is_frozen_id(id: i64) -> bool {
    load_frozen_ids()
        .map(|frozen_ids| frozen_ids.contains(&id))
        .unwrap_or(false)
}

/// Set the frozen state, or toggle the effective state when `frozen` is None.
pub fn set_frozen_state(write: &crate::application::novel_access::NovelWriteGuard, id: i64, frozen: Option<bool>) -> Result<bool> {
    let repository = crate::native::novel_repository::NativeNovelRepository::new();
    let record = repository.get_current_sync(id.into())?.ok_or_else(|| NarouError::NotFound(format!("ID: {id}")))?;
    let keys = crate::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory)?;
    if write.prefix().as_ref() != keys.prefix().as_ref() { return Err(NarouError::Platform("freeze record changed its origin".into())); }
    let inventory = crate::db::inventory::Inventory::with_default_root()?;
    let primary = crate::native::object_store::NativeStore::for_narou_root(inventory.root_dir())?;
    let frozen = primary.with_open_write(write.fence(), || {
        inventory.update_yaml::<bool, HashMap<i64, serde_yaml::Value>, _>(
            "freeze", InventoryScope::Local, |mut frozen_list| {
                let current = frozen_list.contains_key(&id) || record.tags.iter().any(|tag| tag == "frozen");
                let frozen = frozen.unwrap_or(!current);
                if frozen { frozen_list.insert(id, serde_yaml::Value::Bool(true)); }
                else { frozen_list.remove(&id); }
                Ok((frozen_list, frozen))
            },
        )
    })?;
    repository.update_existing_guarded_sync(write.fence(), id.into(), |record| {
        crate::application::novel_actions::sync_frozen_tag(record, frozen);
        Ok(())
    })?;
    Ok(frozen)
}

pub fn mark_not_found_and_freeze(write: &crate::application::novel_access::NovelWriteGuard, id: i64) -> Result<()> {
    set_frozen_state(write, id, Some(true))?;
    crate::native::novel_repository::NativeNovelRepository::new()
        .update_existing_guarded_sync(write.fence(), id.into(), |record| {
            crate::application::novel_actions::mark_not_found(record);
            Ok(())
        })?;
    Ok(())
}
fn absolute_directory_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

pub fn open_directory(path: &Path, confirm_message: Option<&str>) {
    if device_outputs_disabled_in_runtime() {
        return;
    }
    if let Some(message) = confirm_message
        && !confirm(message, false, false) {
            return;
        }

    // 相対パスのまま explorer に渡すと、explorer 側の CWD (多くの場合
    // Documents) を開いてしまう。必ず絶対パスへ直し、Windows では
    // `file:///` URL ではなく OS パスをそのまま渡す (issue #41)。
    let path = absolute_directory_path(path).to_string_lossy().to_string();
    if cfg!(windows) {
        let mut command = std::process::Command::new("explorer");
        command.arg(&path);
        configure_hidden_console_command(&mut command);
        let _ = command.spawn();
    } else if cfg!(target_os = "macos") {
        let _ = std::process::Command::new("open").arg(&path).spawn();
    } else {
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
    }
}

pub fn open_browser(url: &str) {
    let _ = open::that(url);
}

pub fn confirm(message: &str, default: bool, nontty_default: bool) -> bool {
    if !io::stdin().is_terminal() {
        return nontty_default;
    }

    print!("{} (y/n)?: ", message);
    let _ = io::stdout().flush();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).ok().unwrap_or(0) == 0 {
        return nontty_default;
    }
    let input = input.trim().to_lowercase();
    if input.is_empty() {
        return default;
    }
    matches!(input.as_str(), "y" | "yes")
}

fn parse_digest_auto_choices(value: Option<&str>) -> Option<VecDeque<String>> {
    value.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.to_string())
            .collect()
    })
}

pub fn load_digest_auto_choices() -> Option<VecDeque<String>> {
    parse_digest_auto_choices(load_local_setting_string("download.choices-of-digest-options").as_deref())
}

fn choose_digest_action_inner(
    title: &str,
    message: &str,
    auto_choices: &mut Option<VecDeque<String>>,
) -> DigestChoice {
    loop {
        let choice = if let Some(queue) = auto_choices.as_mut() {
            let choice = queue.pop_front().unwrap_or_else(|| DIGEST_DEFAULT.to_string());
            println!("{}", title);
            println!("{}", message);
            for (key, label) in DIGEST_CHOICES {
                println!("{}: {}", key, label);
            }
            println!("> {}", choice);
            choice
        } else if !io::stdin().is_terminal() {
            DIGEST_DEFAULT.to_string()
        } else {
            println!("{}", title);
            println!("{}", message);
            for (key, label) in DIGEST_CHOICES {
                println!("{}: {}", key, label);
            }
            print!("> ");
            let _ = io::stdout().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).ok().unwrap_or(0) == 0 {
                DIGEST_DEFAULT.to_string()
            } else {
                input.trim().to_string()
            }
        };

        match choice.as_str() {
            "1" => return DigestChoice::Update,
            "2" => return DigestChoice::Cancel,
            "3" => return DigestChoice::CancelAndFreeze,
            // 閲覧・バックアップ・変換は更新の承認ではない。自動選択を
            // 使い切ったら既定の 2 で止め、続行には明示的な 1 を必要とする。
            "4" => return DigestChoice::Backup,
            "5" => return DigestChoice::ShowStory,
            "6" => return DigestChoice::OpenBrowser,
            "7" => return DigestChoice::OpenFolder,
            "8" => return DigestChoice::Convert,
            _ => {
                if auto_choices.is_some() {
                    continue;
                }
                if !io::stdin().is_terminal() {
                    return DigestChoice::Cancel;
                }
                println!("選択肢の中にありません。もう一度入力して下さい");
            }
        }
    }
}

pub fn choose_digest_action_with_auto_choices(
    title: &str,
    message: &str,
    auto_choices: &mut Option<VecDeque<String>>,
) -> DigestChoice {
    choose_digest_action_inner(title, message, auto_choices)
}

pub fn choose_digest_action(title: &str, message: &str) -> DigestChoice {
    let mut auto_choices = load_digest_auto_choices();
    choose_digest_action_inner(title, message, &mut auto_choices)
}

pub fn create_backup(write: &crate::application::novel_access::NovelWriteGuard, title: &str) -> Result<String> {
    let inventory = crate::db::inventory::Inventory::with_default_root()?;
    let directory = crate::native::materialization::directory_for_origin(write)?;
    let snapshot = crate::native::materialization::snapshot_with_origin(&directory, write)?;
    // The archive must be staged outside the snapshotted inputs so the zip
    // being written can never end up inside itself.
    let staging = tempfile::Builder::new().prefix(".narou-snapshot-").tempdir_in(inventory.root_dir())?;
    let name = create_backup_from_private(snapshot.path(), staging.path(), title)?;
    crate::native::materialization::publish_file(write, &staging.path().join("backup").join(&name), &directory.join("backup").join(&name))?;
    Ok(name)
}

fn create_backup_from_private(source_dir: &Path, staging_dir: &Path, title: &str) -> Result<String> {
    crate::application::novel_access::require_private_path(source_dir)?;
    crate::application::novel_access::require_private_path(staging_dir)?;
    let backup_dir = staging_dir.join("backup");
    fs::create_dir_all(&backup_dir)?;
    let backup_name = format!(
        "{}_{}.zip",
        sanitize_backup_name(title),
        chrono::Local::now().format("%Y%m%d%H%M%S")
    );
    let backup_path = backup_dir.join(&backup_name);

    let file = fs::File::create(&backup_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    add_directory_to_zip(&mut zip, source_dir, source_dir, options)?;
    zip.finish()
        .map_err(|e| NarouError::Conversion(e.to_string()))?;
    Ok(backup_name)
}

pub fn convert_existing_novel(
    write: &crate::application::novel_access::NovelWriteGuard,
    id: i64,
    no_open: bool,
) -> std::result::Result<PathBuf, String> {
    let _lock = NovelLockGuard::acquire(Some(id)).map_err(|e| e.to_string())?;
    // All inputs are copied privately; the original operation token authorizes
    // canonical publication after rendering, including subprocess continuations.
    let novel_dir = crate::native::materialization::directory_for_origin(write).map_err(|error| error.to_string())?;
    let primary = crate::native::object_store::NativeStore::for_current_root().map_err(|error| error.to_string())?;
    let record = primary.with_open_write(write.fence(), || {
        let record = crate::native::novel_repository::NativeNovelRepository::new().get_current_sync(id.into())?
            .ok_or_else(|| NarouError::NotFound(format!("ID: {id}")))?;
        let keys = crate::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory)?;
        if keys.prefix().as_ref() != write.prefix().as_ref() { return Err(NarouError::Platform("conversion record changed its original namespace".into())); }
        Ok(record)
    }).map_err(|error| error.to_string())?;
    let title = record.title.as_str();
    let author = record.author.as_str();
    let novel_dir = novel_dir.as_path();
    let multi_device = load_local_setting_string("convert.multi-device").is_some();
    let devices = resolve_auto_convert_devices()?;
    let (snapshot, base_settings) = crate::native::materialization::conversion_snapshot_with_origin(novel_dir, write, None, |path| {
        let settings = NovelSettings::load_for_novel(id, title, author, path)?;
        let selection = crate::native::materialization::ConversionInputSelection {
            illustrations: settings.enable_illust,
            cover: devices.iter().any(|device| device.is_some_and(|device| device != Device::Text)),
        };
        Ok((settings, selection))
    }).map_err(|error| error.to_string())?;
    let mut last_output_path = None;
    for device in devices {
        let mut settings = base_settings.clone();
        apply_auto_convert_device_settings(&mut settings, device, multi_device);
        let mut converter = if let Some(user_converter) = UserConverter::load_with_title(snapshot.path(), title) {
            NovelConverter::try_with_user_converter(settings, user_converter)
        } else {
            NovelConverter::try_new(settings)
        }.map_err(|error| error.to_string())?;
        converter.set_write_guard(write.clone()).map_err(|error| error.to_string())?;
        converter.set_progress(Box::new(crate::platform::progress::NoProgress));

        let output_path = match device {
            Some(device) => converter
                .convert_novel_by_id_with_device(id, snapshot.path(), device, false, false)
                .map_err(|e| e.to_string())?,
            None => PathBuf::from(
                converter
                    .convert_novel_by_id(id, snapshot.path())
                    .map_err(|e| e.to_string())?,
            ),
        };

        println!("  Converted: {}", output_path.display());
        if let Some(inspection) = converter.take_inspection_output() {
            println!("{}", inspection);
        }

        let private_output = match output_path.strip_prefix(novel_dir) {
            Ok(relative) => snapshot.path().join(relative),
            Err(_) => { crate::application::novel_access::require_private_path(&output_path).map_err(|error| error.to_string())?; output_path.clone() }
        };
        if let Some(device) = device {
            match copy_to_converted_file(&private_output, Some(device), id) {
                Ok(Some(path)) => println!("{} へコピーしました", path.display()),
                Ok(None) => {}
                Err(err) => println!("{}", err),
            }
            let _ = send_file_to_device(&private_output, device);
        }
        last_output_path = Some(output_path);
    }

    let output_path = last_output_path.ok_or_else(|| "有効な端末名がひとつもありませんでした".to_string())?;

    if !no_open && !load_local_setting_bool("convert.no-open") {
        open_directory(novel_dir, Some("小説の保存フォルダを開きますか"));
    }

    Ok(output_path)
}

fn resolve_auto_convert_devices() -> std::result::Result<Vec<Option<Device>>, String> {
    if device_outputs_disabled_in_runtime() {
        return Ok(vec![None]);
    }
    let Some(raw) = load_local_setting_string("convert.multi-device") else {
        return Ok(vec![current_device()]);
    };

    let mut devices = Vec::new();
    for name in raw.split(',').map(str::trim) {
        if name.is_empty() {
            continue;
        }
        if let Some(device) = parse_convert_device_name(name) {
            devices.push(Some(device));
        } else {
            println!("[convert.multi-device] {} は有効な端末名ではありません", name);
        }
    }

    if devices.is_empty() {
        return Err("有効な端末名がひとつもありませんでした".to_string());
    }

    if let Some(index) = devices
        .iter()
        .position(|device| matches!(device, Some(Device::Mobi)))
    {
        let kindle = devices.remove(index);
        devices.insert(0, kindle);
    }

    Ok(devices)
}

fn parse_convert_device_name(name: &str) -> Option<Device> {
    match name.trim().to_ascii_lowercase().as_str() {
        "kindle" | "mobi" => Some(Device::Mobi),
        "kobo" => Some(Device::Kobo),
        "epub" => Some(Device::Epub),
        "ibunko" => Some(Device::Ibunko),
        "reader" => Some(Device::Reader),
        "ibooks" => Some(Device::Ibooks),
        _ => None,
    }
}

/// ダウンロード/更新後の自動変換で、端末由来の設定を適用する。
///
/// Ruby 版 `Command::Convert#change_settings` と同じく、端末を明示した変換
/// (`convert.multi-device`) のときだけ `Device::RELATED_VARIABLES` を適用する。
/// 通常の変換 (端末設定から選ばれた `device`) では何もしない — `device` を
/// 変えた時点で `default.enable_half_indent_bracket` が保存されており、変換時は
/// `force.*` > setting.ini > `default.*` の順で解決されるため、ここで上書きすると
/// 利用者の設定を無視してしまう (issue #42)。
fn apply_auto_convert_device_settings(
    settings: &mut NovelSettings,
    device: Option<Device>,
    explicit_device: bool,
) {
    if !explicit_device {
        return;
    }
    if matches!(device, Some(Device::Mobi)) {
        settings.enable_half_indent_bracket = true;
    }
}

pub fn copy_to_converted_file(
    src_path: &Path,
    device: Option<Device>,
    novel_id: i64,
) -> std::result::Result<Option<PathBuf>, String> {
    let copy_to_dir = get_copy_to_directory(device, novel_id)?;
    let Some(copy_to_dir) = copy_to_dir else {
        return Ok(None);
    };

    fs::create_dir_all(&copy_to_dir).map_err(|e| e.to_string())?;
    let dst = copy_to_dir.join(
        src_path
            .file_name()
            .ok_or_else(|| "Invalid converted filename".to_string())?,
    );
    fs::copy(src_path, &dst).map_err(|e| e.to_string())?;
    Ok(Some(dst))
}

fn get_copy_to_directory(
    device: Option<Device>,
    novel_id: i64,
) -> std::result::Result<Option<PathBuf>, String> {
    if device_outputs_disabled_in_runtime() {
        return Ok(None);
    }
    let copy_to_dir = load_local_setting_string("convert.copy-to")
        .or_else(|| load_local_setting_string("convert.copy_to"));
    let Some(copy_to_dir) = copy_to_dir else {
        return Ok(None);
    };

    let base = PathBuf::from(&copy_to_dir);
    if !base.is_dir() {
        return Err(format!(
            "{} はフォルダではないかすでに削除されています。コピー出来ませんでした",
            copy_to_dir
        ));
    }

    let grouping = load_local_setting_list("convert.copy-to-grouping");
    let mut dir = base;
    if grouping
        .iter()
        .any(|value| value.eq_ignore_ascii_case("device"))
        && let Some(device) = device {
            dir.push(device.display_name());
        }
    if grouping
        .iter()
        .any(|value| value.eq_ignore_ascii_case("site"))
    {
        let sitename = crate::native::novel_repository::NativeNovelRepository::new()
            .get_current_sync(novel_id.into())
            .ok()
            .flatten()
            .map(|record| record.sitename);
        if let Some(sitename) = sitename.filter(|value| !value.is_empty()) {
            dir.push(sitename);
        }
    }
    Ok(Some(dir))
}

pub fn send_file_to_device(ebook_file: &Path, device: Device) -> std::result::Result<(), String> {
    let manager = crate::converter::device::OutputManager::new(device);
    if !device.physical_support() || !manager.connecting() || !device.matches_ebook_file(ebook_file)
    {
        return Ok(());
    }
    if !manager.ebook_file_old(ebook_file) {
        return Ok(());
    }

    println!("{}へ送信しています", device.display_name());
    match manager
        .copy_to_documents(ebook_file)
        .map_err(|e| e.to_string())?
    {
        Some(path) => {
            println!("{} へコピーしました", path.display());
            Ok(())
        }
        None => Err(format!(
            "{}が見つからなかったためコピー出来ませんでした",
            device.display_name()
        )),
    }
}

fn add_directory_to_zip(
    zip: &mut zip::ZipWriter<fs::File>,
    base_dir: &Path,
    current_dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> Result<()> {
    let mut files = Vec::new();
    collect_backup_files(base_dir, current_dir, &mut files)?;

    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|path| {
            let rel_name = relative_backup_path(base_dir, &path)?;
            Ok((rel_name, path))
        })
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));

    for (rel_name, path) in entries {
        let mut file = fs::File::open(&path)?;
        zip.start_file(rel_name.replace('\\', "/"), options)
            .map_err(|e| NarouError::Conversion(e.to_string()))?;
        std::io::copy(&mut file, zip)?;
    }
    Ok(())
}

fn collect_backup_files(
    base_dir: &Path,
    current_dir: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(current_dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(base_dir)
            .map_err(|e| NarouError::Conversion(e.to_string()))?;
        if rel.components().next().map(|c| c.as_os_str()) == Some(std::ffi::OsStr::new("backup")) {
            continue;
        }
        if path.is_dir() {
            collect_backup_files(base_dir, &path, files)?;
        } else if path.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn relative_backup_path(base_dir: &Path, path: &Path) -> Result<String> {
    let rel = path
        .strip_prefix(base_dir)
        .map_err(|e| NarouError::Conversion(e.to_string()))?;
    Ok(rel.to_string_lossy().to_string())
}

fn sanitize_backup_name(title: &str) -> String {
    let mut cleaned = String::with_capacity(title.len());
    for ch in title.chars() {
        match ch {
            '/' => cleaned.push('／'),
            '\\' => cleaned.push('￥'),
            ':' => cleaned.push('：'),
            '*' => cleaned.push('＊'),
            '?' => cleaned.push('？'),
            '"' => cleaned.push('”'),
            '<' => cleaned.push('〈'),
            '>' => cleaned.push('〉'),
            '[' => cleaned.push('［'),
            ']' => cleaned.push('］'),
            '{' => cleaned.push('｛'),
            '}' => cleaned.push('｝'),
            '|' => cleaned.push('｜'),
            '.' => cleaned.push('．'),
            '`' => cleaned.push('｀'),
            '\0' | '\t' | '\n' | '\r' => {}
            _ => cleaned.push(ch),
        }
    }
    if load_local_setting_bool("normalize-filename") {
        cleaned = cleaned.nfc().collect();
    }
    while cleaned.len() > 180 {
        cleaned.pop();
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::db::inventory::Inventory;
    use crate::progress::WS_LINE_PREFIX;
    use chrono::{TimeZone, Utc};

    use super::{
        DigestChoice, NovelLockGuard, absolute_directory_path,
        canonicalize_aozoraepub3_tool_path,
        canonicalize_existing_path, choose_digest_action_with_auto_choices, configure_web_subprocess_command, get_copy_to_directory, load_frozen_ids_from_inventory,
        device_outputs_disabled_for,
        load_locked_ids_from_inventory, mark_not_found_and_freeze, parse_digest_auto_choices,
        record_is_frozen, reroute_web_line_to_console, resolve_auto_convert_devices,
        sanitize_backup_name, terminate_process,
    };
    #[cfg(unix)]
    use super::configure_process_group_command;
    use crate::converter::device::Device;
    use crate::db::NovelRecord;

    fn sample_record(id: i64, tags: &[&str]) -> NovelRecord {
        NovelRecord {
            id,
            author: "author".to_string(),
            title: format!("title-{}", id),
            file_title: format!("file-{}", id),
            toc_url: format!("https://example.com/{}/", id),
            sitename: "site".to_string(),
            novel_type: 1,
            end: false,
            last_update: Utc.with_ymd_and_hms(2026, 4, 14, 0, 0, 0).unwrap(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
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
    fn sanitize_backup_name_matches_ruby_replacements() {
        assert_eq!(
            sanitize_backup_name("a/b\\c:d*e?f\"g<h>i[j]k{l}m|n.o`p\tq\nr"),
            "a／b￥c：d＊e？f”g〈h〉i［j］k｛l｝m｜n．o｀pqr"
        );
    }

    #[test]
    fn sanitize_backup_name_truncates_by_byte_length() {
        let name = sanitize_backup_name(&"あ".repeat(100));
        assert!(name.len() <= 180);
        assert!(name.chars().all(|ch| ch == 'あ'));
    }

    #[test]
    fn sanitize_backup_name_falls_back_when_empty() {
        assert_eq!(sanitize_backup_name(""), "");
    }

    #[test]
    fn configure_web_subprocess_command_sets_web_mode_env() {
        let mut command = Command::new("cmd");
        configure_web_subprocess_command(&mut command);

        let envs: std::collections::HashMap<_, _> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().to_string(),
                    value.map(|value| value.to_string_lossy().to_string()),
                )
            })
            .collect();

        assert_eq!(envs.get("NAROU_RS_WEB_MODE"), Some(&Some("1".to_string())));
    }

    #[test]
    fn terminate_process_treats_missing_pid_as_success() {
        assert!(terminate_process(i32::MAX as u32).is_ok());
    }

    #[test]
    fn open_directory_path_is_always_absolute() {
        // explorer へ相対パスを渡すと explorer 側の CWD を開くため、必ず絶対化する。
        let relative = Path::new("小説データ").join("site").join("title");
        assert!(absolute_directory_path(&relative).is_absolute());
        let absolute = std::env::current_dir().unwrap().join("x");
        assert_eq!(absolute_directory_path(&absolute), absolute);
    }

    #[test]
    fn parse_digest_auto_choices_splits_comma_separated_values() {
        let queue = parse_digest_auto_choices(Some("8, 4,1")).unwrap();
        assert_eq!(
            queue.into_iter().collect::<Vec<_>>(),
            vec!["8".to_string(), "4".to_string(), "1".to_string()]
        );
    }

    #[test]
    fn digest_auto_choices_cancel_after_non_terminal_actions_unless_update_is_explicit() {
        // issue #41: 閲覧・バックアップだけでは本文の置き換えを承認しない。
        for (value, action) in [
            ("4", DigestChoice::Backup),
            ("5", DigestChoice::ShowStory),
            ("6", DigestChoice::OpenBrowser),
            ("7", DigestChoice::OpenFolder),
            ("8", DigestChoice::Convert),
        ] {
            for (suffix, expected) in [
                ("", DigestChoice::Cancel),
                (",1", DigestChoice::Update),
                (",2", DigestChoice::Cancel),
                (",3", DigestChoice::CancelAndFreeze),
            ] {
                let mut choices = parse_digest_auto_choices(Some(&format!("{value}{suffix}")));
                assert_eq!(
                    choose_digest_action_with_auto_choices("title", "message", &mut choices),
                    action
                );
                assert_eq!(
                    choose_digest_action_with_auto_choices("title", "message", &mut choices),
                    expected
                );
            }
        }
    }

    #[test]
    fn empty_and_invalid_digest_auto_choices_cancel_safely() {
        for value in ["", " , ", "invalid", "0,9", "7,invalid"] {
            let mut choices = parse_digest_auto_choices(Some(value));
            if value.starts_with('7') {
                assert_eq!(
                    choose_digest_action_with_auto_choices("title", "message", &mut choices),
                    DigestChoice::OpenFolder
                );
            }
            assert_eq!(
                choose_digest_action_with_auto_choices("title", "message", &mut choices),
                DigestChoice::Cancel
            );
        }
    }

    #[test]
    fn digest_auto_choices_advance_across_repeated_prompts() {
        let mut auto_choices = parse_digest_auto_choices(Some("8,4,1"));

        assert_eq!(
            choose_digest_action_with_auto_choices("title", "message", &mut auto_choices),
            DigestChoice::Convert
        );
        assert_eq!(
            choose_digest_action_with_auto_choices("title", "message", &mut auto_choices),
            DigestChoice::Backup
        );
        assert_eq!(
            choose_digest_action_with_auto_choices("title", "message", &mut auto_choices),
            DigestChoice::Update
        );
        assert_eq!(
            choose_digest_action_with_auto_choices("title", "message", &mut auto_choices),
            DigestChoice::Cancel
        );
    }

    #[test]
    fn reroute_web_line_to_console_wraps_plain_text_for_requested_console() {
        let routed = reroute_web_line_to_console("Converted: test.txt", "stdout2");
        assert!(routed.starts_with(WS_LINE_PREFIX));
        let json = routed.trim_start_matches(WS_LINE_PREFIX);
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["type"], "echo");
        assert_eq!(value["body"], "Converted: test.txt");
        assert_eq!(value["target_console"], "stdout2");
    }

    #[test]
    fn reroute_web_line_to_console_retargets_structured_messages() {
        let source = format!(
            "{}{}",
            WS_LINE_PREFIX,
            serde_json::json!({
                "type": "progressbar.step",
                "data": { "current": 1, "total": 2, "percent": 50.0, "topic": "convert" }
            })
        );
        let routed = reroute_web_line_to_console(&source, "stdout2");
        let json = routed.trim_start_matches(WS_LINE_PREFIX);
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value["type"], "progressbar.step");
        assert_eq!(value["target_console"], "stdout2");
        assert_eq!(value["data"]["topic"], "convert");
    }

    #[test]
    fn record_is_frozen_uses_only_freeze_inventory() {
        // upstream の Narou.novel_frozen? は freeze inventory だけを見る。
        // `frozen` タグを手動で付けても凍結扱いにはならない。
        let mut frozen_ids = std::collections::HashSet::new();
        frozen_ids.insert(1);

        assert!(record_is_frozen(&sample_record(1, &[]), &frozen_ids));
        assert!(!record_is_frozen(
            &sample_record(2, &["frozen"]),
            &frozen_ids
        ));
        assert!(!record_is_frozen(&sample_record(3, &[]), &frozen_ids));
    }

    #[test]
    fn database_parity_load_frozen_ids_from_inventory_reads_zero_id() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("freeze.yaml"),
            "0: true\n3: true\n",
        )
        .unwrap();

        let inventory = Inventory::new(temp.path().to_path_buf());
        let frozen_ids = load_frozen_ids_from_inventory(&inventory).unwrap();

        assert!(frozen_ids.contains(&0));
        assert!(frozen_ids.contains(&3));
        assert_eq!(frozen_ids.len(), 2);
    }

    #[test]
    fn mark_not_found_and_freeze_adds_404_tag_and_freeze_inventory() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(temp.path().join(".narou/storage-backend"), "sqlite").unwrap();

        *crate::db::DATABASE.lock() = None;
        crate::db::init_database().unwrap();
        crate::db::with_database_mut(|db| {
            db.insert(sample_record(7, &[]));
            db.save()
        })
        .unwrap();

        let write = crate::native::materialization::capture_write_for_id(7).unwrap();
        mark_not_found_and_freeze(&write, 7).unwrap();

        let record = crate::db::with_database(|db| Ok(db.get(7).cloned().unwrap())).unwrap();
        assert!(record.tags.contains(&"404".to_string()));
        assert!(record.tags.contains(&"frozen".to_string()));

        let inventory = Inventory::new(temp.path().to_path_buf());
        let frozen_ids = load_frozen_ids_from_inventory(&inventory).unwrap();
        assert!(frozen_ids.contains(&7));
        assert!(!temp.path().join(".narou/freeze.yaml").exists());
        assert!(std::fs::read_dir(temp.path().join(".narou")).unwrap().all(|entry| {
            !entry.unwrap().file_name().to_string_lossy().starts_with("freeze.yaml.imported-")
        }));

        *crate::db::DATABASE.lock() = None;
    }

    #[test]
    fn novel_lock_guard_writes_and_clears_lock_yaml() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());

        {
            let _lock = NovelLockGuard::acquire(Some(7)).unwrap();
            let inventory = Inventory::new(temp.path().to_path_buf());
            let locked_ids = load_locked_ids_from_inventory(&inventory).unwrap();
            assert_eq!(locked_ids, std::collections::HashSet::from([7]));
            let raw =
                std::fs::read_to_string(temp.path().join(".narou").join("lock.yaml")).unwrap();
            assert!(raw.contains("7:"));
            assert!(raw.contains(" +"));
            assert!(!raw.contains('T'));
        }

        let inventory = Inventory::new(temp.path().to_path_buf());
        let locked_ids = load_locked_ids_from_inventory(&inventory).unwrap();
        assert!(locked_ids.is_empty());
    }

    #[test]
    fn novel_lock_guard_preserves_other_locked_ids() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("lock.yaml"),
            "3: 2026-04-20T00:00:00+09:00\n",
        )
        .unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());

        {
            let _lock = NovelLockGuard::acquire(Some(7)).unwrap();
            let inventory = Inventory::new(temp.path().to_path_buf());
            let locked_ids = load_locked_ids_from_inventory(&inventory).unwrap();
            assert_eq!(locked_ids, std::collections::HashSet::from([3, 7]));
        }

        let inventory = Inventory::new(temp.path().to_path_buf());
        let locked_ids = load_locked_ids_from_inventory(&inventory).unwrap();
        assert_eq!(locked_ids, std::collections::HashSet::from([3]));
    }

    #[test]
    fn database_parity_get_copy_to_directory_includes_site_for_zero_id() {
    let _legacy = crate::test_support::legacy_yaml_guard();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        let copy_to = temp.path().join("copy-to");
        std::fs::create_dir_all(&copy_to).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("local_setting.yaml"),
            format!(
                "convert.copy-to: \"{}\"\nconvert.copy-to-grouping:\n  - site\n",
                copy_to.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        *crate::db::DATABASE.lock() = None;
        crate::db::init_database().unwrap();
        crate::db::with_database_mut(|db| {
            db.insert(sample_record(0, &[]));
            db.save()
        })
        .unwrap();

        let dir = get_copy_to_directory(None, 0).unwrap().unwrap();
        assert_eq!(dir, copy_to.join("site"));

        *crate::db::DATABASE.lock() = None;
    }

    #[test]
    fn update_auto_convert_uses_convert_multi_device_before_device_setting() {
    let _legacy = crate::test_support::legacy_yaml_guard();
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        std::fs::write(
            temp.path().join(".narou").join("local_setting.yaml"),
            "convert.multi-device: epub\ndevice: text\n",
        )
        .unwrap();

        *crate::db::DATABASE.lock() = None;
        crate::db::init_database().unwrap();

        assert_eq!(resolve_auto_convert_devices().unwrap(), vec![Some(Device::Epub)]);

        *crate::db::DATABASE.lock() = None;
    }

    #[test]
    fn container_and_server_runtime_disable_device_outputs() {
        assert!(device_outputs_disabled_for(true, false));
        assert!(device_outputs_disabled_for(false, true));
        assert!(device_outputs_disabled_for(true, true));
        assert!(!device_outputs_disabled_for(false, false));
    }

    // -----------------------------------------------------------------
    // configure_process_group_command (Unix setsid detach) の検証
    // -----------------------------------------------------------------
    //
    // I-1 (Linux 自動更新失敗) の修正で、Unix 側では setsid(2) を
    // pre_exec で呼んで新セッションリーダー化するようにした。
    // ここでその挙動を 2 点検証する:
    //
    //   (a) 設定済み Command を spawn した子は、自分自身がセッション
    //       リーダーになっている (sid == pid)。
    //   (b) その sid は親プロセス (テストプロセス) の sid と異なる。
    //
    // どちらも POSIX setsid の直後かつ exec 前に true になる性質
    // を直接観測する。Windows では setsid が存在しないためテスト
    // 全体を #[cfg(unix)] で囲み、Windows ビルドには影響しない。
    #[cfg(unix)]
    #[test]
    fn configure_process_group_command_creates_new_session() {
        use std::process::Stdio;

        let parent_sid = unsafe { libc::getsid(0) };
        assert!(parent_sid > 0, "parent must have a session id");

        // 1 行目に "pid sid" を出力して即終了するシェル。
        // `ps -o pid=,sid=` は Linux / macOS / BSD で動作する。
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("ps -o pid=,sid= -p $$")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure_process_group_command(&mut cmd);

        let output = cmd.output().expect("spawn shell with setsid");
        assert!(
            output.status.success(),
            "shell failed: stderr={:?}",
            String::from_utf8_lossy(&output.stderr)
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let line = stdout.lines().next().unwrap_or("").trim();
        let parts: Vec<&str> = line.split_whitespace().collect();
        assert!(
            parts.len() >= 2,
            "expected 'pid sid' in ps output, got: {stdout:?}"
        );
        let pid: i32 = parts[0].parse().expect("pid should parse");
        let sid: i32 = parts[1].parse().expect("sid should parse");

        // (a) setsid 後は自プロセスがセッションリーダー。
        assert_eq!(sid, pid, "child should be its own session leader");
        // (b) 親セッションとは別物。
        assert_ne!(sid, parent_sid, "child session must differ from parent's");
    }

    #[cfg(unix)]
    #[test]
    fn configure_process_group_command_child_survives_parent_session() {
        // setsid 済みプロセスを起動し、それが親テストプロセスのセッションに
        // 居ない (親 kill で連鎖しない) ことを確認する。
        //
        // 具体的には:
        //   - setsid した子プロセスを起動
        //   - 子が /tmp にファイルを作成し、その PID を書く
        //   - テスト本体 (親) は子 PID を読み、kill(pid, 0) で生存確認
        //   - その後、子の存在確認後にファイルを削除
        //
        // 親のセッションが畳まれるシナリオの厳密再現は cgroup 単位など
        // が必要になるが、ここでは「sid が分離された」事実と「子プロセスが
        // 独立した lifecycle を持つ」事実を検証する。
        use std::process::Stdio;
        use std::time::Duration;

        let tmp = tempfile::tempdir().expect("tempdir");
        let marker = tmp.path().join("marker.txt");
        let pidfile = tmp.path().join("pid.txt");

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(
                r#"
                set -e
                echo $$ > "$PIDFILE"
                echo hello > "$MARKER"
                sleep 2
                "#,
            )
            .env("PIDFILE", &pidfile)
            .env("MARKER", &marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_process_group_command(&mut cmd);

        let mut child = cmd.spawn().expect("spawn child");

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        let pid_str = std::fs::read_to_string(&pidfile).expect("pidfile");
        let pid: i32 = pid_str.trim().parse().expect("parse pid");
        assert!(pid > 0);

        let marker_content = std::fs::read_to_string(&marker).expect("marker");
        assert_eq!(marker_content.trim(), "hello");

        // setsid 後は親とは別セッションで実行中のため、wait 前に
        // kill -0 で生存確認できる。
        let alive = unsafe { libc::kill(pid, 0) };
        assert_eq!(
            alive, 0,
            "setsid'd child pid should be observable to parent via kill -0 while running"
        );

        let status = child.wait().expect("wait child");
        assert!(status.success(), "child failed: {status:?}");
    }

    #[test]
    fn aozora_tool_path_requires_existing_binary() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_string_lossy().to_string();
        assert_eq!(canonicalize_aozoraepub3_tool_path(&dir), None);
    }

    #[test]
    fn aozora_tool_path_accepts_lite_binary_when_jar_absent() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("AozoraEpub3_Lite.exe"), b"stub").unwrap();
        let dir = temp.path().to_string_lossy().to_string();

        let resolved = canonicalize_aozoraepub3_tool_path(&dir).expect("lite binary resolved");

        assert_eq!(
            Some(resolved),
            canonicalize_existing_path(temp.path().join("AozoraEpub3_Lite.exe"))
        );
    }

    #[test]
    fn aozora_tool_path_prefers_jar_over_lite_binary() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("AozoraEpub3.jar"), b"stub jar").unwrap();
        std::fs::write(temp.path().join("AozoraEpub3_Lite.exe"), b"stub lite").unwrap();
        let dir = temp.path().to_string_lossy().to_string();

        let resolved = canonicalize_aozoraepub3_tool_path(&dir).expect("jar resolved");

        assert_eq!(
            Some(resolved),
            canonicalize_existing_path(temp.path().join("AozoraEpub3.jar"))
        );
    }

    /// issue #42: 自動変換でも通常の `device` 設定は利用者の
    /// `enable_half_indent_bracket` を上書きしない。端末を明示した
    /// (`convert.multi-device`) 変換のときだけ端末由来の設定を適用する。
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn auto_convert_device_settings_only_apply_to_explicit_devices() {
        use crate::converter::settings::NovelSettings;

        let mut settings = NovelSettings::default();
        settings.enable_half_indent_bracket = false;
        super::apply_auto_convert_device_settings(&mut settings, Some(Device::Mobi), false);
        assert!(
            !settings.enable_half_indent_bracket,
            "通常の自動変換で端末設定が利用者設定を上書きした"
        );

        super::apply_auto_convert_device_settings(&mut settings, Some(Device::Mobi), true);
        assert!(
            settings.enable_half_indent_bracket,
            "端末を明示した Kindle 変換で二分アキが付かない"
        );
    }

    #[test]
    fn lite_preset_dir_uses_the_current_directory_preset() {
        let temp = tempfile::tempdir().unwrap();
        let preset = temp.path().join("preset");
        std::fs::create_dir_all(&preset).unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let found = super::lite_preset_dir().expect("preset directory");
        assert_eq!(
            found.canonicalize().unwrap(),
            preset.canonicalize().unwrap()
        );
    }

    #[test]
    fn embedded_epub_assets_dir_prefers_external_then_preset() {
        let external = PathBuf::from("AozoraEpub3");
        let preset = PathBuf::from("preset");
        assert_eq!(
            super::embedded_epub_assets_dir_from(Some(external.clone()), Some(preset.clone())),
            Some(external)
        );
        assert_eq!(
            super::embedded_epub_assets_dir_from(None, Some(preset.clone())),
            Some(preset)
        );
        assert_eq!(super::embedded_epub_assets_dir_from(None, None), None);
    }

    #[test]
    fn aozora_tool_path_supports_jpackage_app_subdir_over_gui_launcher() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("app");
        let runtime_bin = temp.path().join("runtime").join("bin");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&runtime_bin).unwrap();
        // jpackage MSI places AozoraEpub3.exe (GUI launcher) in root and JAR + assets under app/.
        std::fs::write(temp.path().join("AozoraEpub3.exe"), b"gui launcher").unwrap();
        std::fs::write(app.join("AozoraEpub3.jar"), b"stub jar").unwrap();
        std::fs::write(app.join("chuki_tag.txt"), b"").unwrap();
        let java_name = if cfg!(windows) { "java.exe" } else { "java" };
        std::fs::write(runtime_bin.join(java_name), b"stub java").unwrap();

        let dir = temp.path().to_string_lossy().to_string();
        let tool = canonicalize_aozoraepub3_tool_path(&dir).expect("app jar resolved");
        assert_eq!(Some(tool.clone()), canonicalize_existing_path(app.join("AozoraEpub3.jar")));
        assert_eq!(super::resolve_aozora_assets_dir(temp.path()), canonicalize_existing_path(app));
        assert_eq!(
            super::resolve_bundled_java_for_jar(&tool),
            canonicalize_existing_path(runtime_bin.join(java_name))
        );
    }
}
