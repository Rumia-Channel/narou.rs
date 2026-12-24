use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::USER_AGENT;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::application::{
    ApplicationEvent, EventSink, SelfUpdateRequest, SelfUpdateResult, SelfUpdateService,
    SelfUpdateVariant,
};
use crate::setting_core::SettingScope;
use crate::error::{NarouError, Result};
use crate::platform::PlatformFuture;

const PROGRESS_TOPIC: &str = "update";

/// `global_setting.yaml` key that persists the user's self-update variant
/// choice (`gpl` / `standard`). Settable via `narou setting`.
pub const VARIANT_SETTING_KEY: &str = "self-update.variant";

/// Version boundary for the one-time variant prompt: builds at or below this
/// version predate the GPL/standard split, so the update flow asks the user
/// which variant to install. Later builds reuse the saved choice.
const VARIANT_PROMPT_MAX_VERSION: &str = "0.4.0";

/// The variant of the running binary.
pub fn build_variant() -> SelfUpdateVariant {
    if crate::version::EMBEDS_AOZORA_LITE {
        SelfUpdateVariant::Gpl
    } else {
        SelfUpdateVariant::Standard
    }
}

/// Variant preference saved in `global_setting.yaml`, if any.
pub fn saved_variant_preference() -> Option<SelfUpdateVariant> {
    crate::db::settings::value(SettingScope::Global, VARIANT_SETTING_KEY)
        .and_then(|value| value.as_str().and_then(SelfUpdateVariant::from_str_lossy))
}


/// Persist an explicit variant choice so later updates reuse it.
fn persist_variant_preference(variant: SelfUpdateVariant) -> Result<()> {
    crate::db::settings::update(SettingScope::Global, |settings| {
        settings.insert(
            VARIANT_SETTING_KEY.to_string(),
            serde_yaml::Value::String(variant.as_str().to_string()),
        );
        Ok(())
    })
    .map_err(|e| platform_error(format!("{VARIANT_SETTING_KEY} の保存に失敗しました: {e}")))
}

/// Whether the update flow must ask the user which variant to install.
/// True only for builds at or below `VARIANT_PROMPT_MAX_VERSION` that have no
/// stored preference yet — the first release line that predates the
/// GPL/standard asset split. Once `self-update.variant` is set (Web UI
/// settings or `narou setting`), that choice is used without asking again.
pub fn variant_choice_required() -> bool {
    saved_variant_preference().is_none()
        && crate::version::version_at_most(
            &crate::version::create_version_string(),
            VARIANT_PROMPT_MAX_VERSION,
        )
}

/// Effective variant for this update: explicit request > saved preference >
/// the running build's own variant.
fn resolve_variant(request: &SelfUpdateRequest) -> SelfUpdateVariant {
    request
        .variant
        .or_else(saved_variant_preference)
        .unwrap_or_else(build_variant)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NativeSelfUpdateService;

impl SelfUpdateService for NativeSelfUpdateService {
    fn start<'a>(
        &'a self,
        request: SelfUpdateRequest,
        events: Arc<dyn EventSink>,
    ) -> PlatformFuture<'a, Result<SelfUpdateResult>> {
        Box::pin(async move { start_native_update(request, events).await })
    }
}

async fn start_native_update(
    request: SelfUpdateRequest,
    events: Arc<dyn EventSink>,
) -> Result<SelfUpdateResult> {
    if let Some(reason) = crate::version::self_update_unavailable_reason() {
        return Err(platform_error(reason));
    }

    let install_dir = resolve_install_dir().map_err(platform_error)?;
    let updater_path = updater_binary_path(&install_dir);
    if !updater_path.exists() {
        return Err(platform_error(format!(
            "アップデーターが見つかりません: {} — 手動でリリース zip を取得してください",
            updater_path.display()
        )));
    }

    let variant = resolve_variant(&request);
    if let Some(chosen) = request.variant {
        // 明示的な選択は以後の更新でも再利用するよう保存する。
        persist_variant_preference(chosen)?;
    }

    let asset_name = asset_name_for(variant).ok_or_else(|| {
        platform_error(format!(
            "未対応のプラットフォーム ({}/{}) — 手動でアップデートしてください",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;

    emit(
        &events,
        "progressbar.init",
        serde_json::json!({ "topic": PROGRESS_TOPIC }),
    )
    .await;
    emit(
        &events,
        "echo",
        serde_json::json!({
            "body": "アップデート: 最新リリース情報を取得しています...",
            "target_console": "stdout"
        }),
    )
    .await;

    let asset = match fetch_asset_info(&asset_name).await {
        Ok(asset) => asset,
        Err(error) => {
            emit(
                &events,
                "progressbar.clear",
                serde_json::json!({ "topic": PROGRESS_TOPIC }),
            )
            .await;
            return Err(platform_error(format!("リリース情報の取得に失敗しました: {error}")));
        }
    };

    emit(
        &events,
        "echo",
        serde_json::json!({
            "body": format!("アップデート: ダウンロード中 ({asset_name})"),
            "target_console": "stdout"
        }),
    )
    .await;

    let zip_path = install_dir.join(format!("update_download_{asset_name}.tmp"));
    if let Err(error) = download_to_file(&asset.url, &zip_path, &asset, &events).await {
        emit(
            &events,
            "progressbar.clear",
            serde_json::json!({ "topic": PROGRESS_TOPIC }),
        )
        .await;
        let _ = tokio::fs::remove_file(&zip_path).await;
        return Err(platform_error(format!("更新アーカイブのダウンロードに失敗しました: {error}")));
    }
    emit(
        &events,
        "progressbar.clear",
        serde_json::json!({ "topic": PROGRESS_TOPIC }),
    )
    .await;

    let validation_path = zip_path.clone();
    let validation_result = tokio::task::spawn_blocking(move || validate_zip(&validation_path))
        .await
        .map_err(|error| platform_error(format!("zip validation task failed: {error}")))?;
    if let Err(error) = validation_result {
        let _ = tokio::fs::remove_file(&zip_path).await;
        return Err(platform_error(format!("ダウンロードした zip の検証に失敗しました: {error}")));
    }

    let pid = std::process::id();
    let exe_path = std::env::current_exe().map_err(|error| platform_error(format!("実行ファイルのパスを取得できませんでした: {error}")))?;
    let exe_name = exe_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "narou_rs.exe".to_string()
            } else {
                "narou_rs".to_string()
            }
        });
    let restart_args = build_restart_args(&exe_name, crate::compat::inherited_hide_console_requested());
    #[cfg(target_os = "linux")]
    let systemd_service = current_systemd_service();
    #[cfg(not(target_os = "linux"))]
    let systemd_service: Option<()> = None;

    append_update_session_marker(
        &install_dir.join("update.log"),
        &format!(
            "session: parent pid={} handoff={} (setsid alone cannot escape a systemd service cgroup)",
            pid,
            if systemd_service.is_some() { "systemd-run" } else { "detached updater" }
        ),
    );

    emit(
        &events,
        "echo",
        serde_json::json!({
            "body": "アップデート: 適用処理を開始します。本体を再起動します...",
            "target_console": "stdout"
        }),
    )
    .await;

    #[cfg(target_os = "linux")]
    if let Some(service) = systemd_service {
        // systemd's default KillMode=control-group kills ordinary descendants
        // when the Web process exits, even if the updater called setsid().
        // A transient *separate service* survives that shutdown. Run the
        // already installed updater without --restart (supported by old
        // releases), then ask systemd to restart the original service. This
        // also replaces any old process started by Restart=always.
        let command = systemd_update_command(
            &service,
            &updater_path,
            &zip_path,
            &install_dir,
            pid,
        );
        let output = tokio::process::Command::from(command)
            .output()
            .await
            .map_err(|error| platform_error(format!(
                "systemd-run の起動に失敗しました: {error}。サービスの更新権限を確認してください"
            )))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            let _ = tokio::fs::remove_file(&zip_path).await;
            return Err(platform_error(format!(
                "systemd-run によるアップデートの引き渡しに失敗しました: {}。systemd の権限と journalctl を確認してください",
                detail.trim()
            )));
        }
    } else {
        spawn_detached_updater(&updater_path, &zip_path, &install_dir, pid, &restart_args)?;
    }
    #[cfg(not(target_os = "linux"))]
    spawn_detached_updater(&updater_path, &zip_path, &install_dir, pid, &restart_args)?;

    emit(&events, "reboot", Value::String(String::new())).await;

    Ok(SelfUpdateResult { asset_name })
}

fn spawn_detached_updater(
    updater_path: &Path,
    zip_path: &Path,
    install_dir: &Path,
    pid: u32,
    restart_args: &[String],
) -> Result<()> {
    let mut command = std::process::Command::new(updater_path);
    command
        .arg("--pid")
        .arg(pid.to_string())
        .arg("--zip")
        .arg(zip_path)
        .arg("--install-dir")
        .arg(install_dir)
        .arg("--log")
        .arg(install_dir.join("update.log"))
        .arg("--restart")
        .args(restart_args)
        .current_dir(install_dir)
        // Old updaters also pass this environment variable to the new binary.
        .env(
            "NAROU_RS_RESTART_CWD",
            std::env::current_dir().unwrap_or_else(|_| install_dir.to_path_buf()),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::compat::configure_hidden_console_command(&mut command);
    crate::compat::configure_process_group_command(&mut command);
    command
        .spawn()
        .map_err(|error| platform_error(format!("アップデーターの起動に失敗しました: {error}")))?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
struct SystemdService {
    unit: String,
    user: bool,
}

#[cfg(target_os = "linux")]
fn systemd_service_from_cgroup(contents: &str) -> Option<SystemdService> {
    // cgroup v2: 0::/system.slice/narou.service
    // cgroup v1: 1:name=systemd:/system.slice/narou.service
    // User units also contain user@UID.service: choose the innermost unit.
    for line in contents.lines() {
        let path = line.splitn(3, ':').nth(2)?;
        let components: Vec<&str> = path.split('/').collect();
        let Some(unit) = components
            .iter()
            .rev()
            .find(|part| part.ends_with(".service") && !part.starts_with("user@"))
        else {
            continue;
        };
        return Some(SystemdService {
            unit: (*unit).to_string(),
            user: components
                .iter()
                .any(|part| part.starts_with("user@") && part.ends_with(".service")),
        });
    }
    None
}

#[cfg(target_os = "linux")]
fn current_systemd_service() -> Option<SystemdService> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    systemd_service_from_cgroup(&cgroup)
}

#[cfg(target_os = "linux")]
fn systemd_update_command(
    service: &SystemdService,
    updater_path: &Path,
    zip_path: &Path,
    install_dir: &Path,
    pid: u32,
) -> std::process::Command {
    let mut command = std::process::Command::new("systemd-run");
    if service.user {
        command.arg("--user");
    }
    // Use /bin/sh solely to sequence two argv-safe commands, avoiding a new
    // flag unsupported by the updater shipped with existing release ZIPs.
    // $0 is the unit, $1 is the updater binary, and "$@" forwards its args.
    command
        .arg("--unit")
        .arg(format!("narou-rs-update-{pid}"))
        .arg("--collect")
        .arg("--property=Type=exec")
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg(if service.user {
            r#""$@" && systemctl --user restart "$0""#
        } else {
            r#""$@" && systemctl restart "$0""#
        })
        .arg(&service.unit)
        .arg(updater_path)
        .arg("--pid")
        .arg(pid.to_string())
        .arg("--zip")
        .arg(zip_path)
        .arg("--install-dir")
        .arg(install_dir)
        .arg("--log")
        .arg(install_dir.join("update.log"))
        .current_dir(install_dir);
    command
}

async fn emit(events: &Arc<dyn EventSink>, name: &str, data: Value) {
    let _ = events.publish(ApplicationEvent::new(name, data)).await;
}

fn platform_error(message: impl Into<String>) -> NarouError {
    NarouError::Platform(message.into())
}

fn resolve_install_dir() -> std::result::Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "no parent".to_string())
}

fn updater_binary_path(install_dir: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "narou_rs_updater.exe"
    } else {
        "narou_rs_updater"
    };
    install_dir.join(name)
}

fn append_update_session_marker(path: &Path, message: &str) {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::time::SystemTime;

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let line = format!("[{}.{:03}] {message}\n", now.as_secs(), now.subsec_millis());
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(mut file) => {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
        Err(error) => eprintln!("update.log append failed: {error}"),
    }
}

fn build_restart_args(exe_name: &str, hide_console: bool) -> Vec<String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|arg| arg == "-n" || arg == "--no-browser") {
        args.push("--no-browser".to_string());
    }
    if hide_console && !args.iter().any(|arg| arg == "--hide-console") {
        args.push("--hide-console".to_string());
    }
    let mut full = vec![exe_name.to_string()];
    full.extend(args);
    full
}

/// GitHub Releases から取得した更新 zip の情報。
///
/// URL は GitHub API が返した `browser_download_url` だけを使い、
/// 呼び出し元 (Web API) からの任意 URL 指定は受け付けない。`sha256` は
/// Release asset の `digest` で、ダウンロード後に照合する。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReleaseAsset {
    url: String,
    sha256: String,
    size: Option<u64>,
}

async fn fetch_asset_info(asset_name: &str) -> std::result::Result<ReleaseAsset, String> {
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?
        .get("https://api.github.com/repos/Rumia-Channel/narou.rs/releases/latest")
        .header(USER_AGENT, "narou.rs")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("GitHub API status {}", response.status()));
    }
    let json: Value = serde_json::from_str(
        &response.text().await.map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let asset = json["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|asset| asset["name"].as_str() == Some(asset_name)))
        .ok_or_else(|| {
            format!(
                "アセット {asset_name} が見つかりません (タグ {})",
                json["tag_name"].as_str().unwrap_or("?")
            )
        })?;
    parse_release_asset(asset)
}

/// Release asset JSON を検証して更新情報にする。
///
/// HTTPS かつ GitHub の配信ホストであること、sha256 digest が必ず存在する
/// ことを要求する (digest が無い古いリリースは安全側で更新を中止する)。
fn parse_release_asset(asset: &Value) -> std::result::Result<ReleaseAsset, String> {
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or_else(|| "リリースのダウンロード URL が見つかりません".to_string())?;
    let parsed = url::Url::parse(url).map_err(|error| format!("更新 URL が不正です: {error}"))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("github.com") {
        return Err(format!(
            "更新 URL は https://github.com/ のリリース資産だけを許可します: {url}"
        ));
    }
    let digest = asset["digest"]
        .as_str()
        .ok_or_else(|| "リリース資産に sha256 digest がありません (安全のため自動更新を中止します)".to_string())?;
    let digest = digest
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("未対応の digest 形式です: {digest}"))?
        .to_ascii_lowercase();
    if digest.len() != 64 || !digest.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("sha256 digest が不正です: {digest}"));
    }
    Ok(ReleaseAsset {
        url: url.to_string(),
        sha256: digest,
        size: asset["size"].as_u64(),
    })
}

async fn download_to_file(
    url: &str,
    dest: &Path,
    expected: &ReleaseAsset,
    events: &Arc<dyn EventSink>,
) -> std::result::Result<(), String> {
    use tokio::io::AsyncWriteExt;

    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(60 * 30))
        .build()
        .map_err(|error| error.to_string())?
        .get(url)
        .header(USER_AGENT, "narou.rs")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP status {}", response.status()));
    }
    let total = response.content_length().or(expected.size);
    let mut response = response;
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut last_percent = -1i64;
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        file.write_all(&chunk).await.map_err(|error| error.to_string())?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if let Some(total) = total.filter(|total| *total > 0) {
            let percent = (downloaded.saturating_mul(100) / total) as i64;
            if percent != last_percent {
                emit(
                    events,
                    "progressbar.step",
                    serde_json::json!({
                        "percent": percent as f64,
                        "topic": PROGRESS_TOPIC,
                        "target_console": "stdout"
                    }),
                )
                .await;
                last_percent = percent;
            }
        }
    }
    file.flush().await.map_err(|error| error.to_string())?;
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(&expected.sha256) {
        return Err(format!(
            "更新ファイルの sha256 が一致しません (期待 {}, 実際 {})。自動更新を中止しました",
            expected.sha256, actual
        ));
    }
    if let Some(size) = expected.size
        && downloaded != size
    {
        return Err(format!(
            "更新ファイルのサイズが一致しません (期待 {size} バイト, 実際 {downloaded} バイト)"
        ));
    }
    Ok(())
}

fn validate_zip(path: &Path) -> std::result::Result<(), String> {
    let file = std::fs::File::open(path).map_err(|error| format!("open: {error}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| format!("zip: {error}"))?;
    let exe_name = if cfg!(windows) {
        "narou/narou_rs.exe"
    } else {
        "narou/narou_rs"
    };
    let updater_name = if cfg!(windows) {
        "narou/narou_rs_updater.exe.new"
    } else {
        "narou/narou_rs_updater.new"
    };
    let mut has_exe = false;
    let mut has_updater = false;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|error| error.to_string())?;
        // zip 9 は entry 名が復号できないと Err を返す。リリース資産の
        // 名前が壊れていたら更新は続行しない (fail closed)。
        let name = entry.name().map_err(|error| format!("zip: {error}"))?;
        has_exe |= name.as_ref() == exe_name;
        has_updater |= name.as_ref() == updater_name;
    }
    if !has_exe {
        return Err(format!("{exe_name} が含まれていません"));
    }
    if !has_updater {
        return Err(format!(
            "{updater_name} が含まれていません — このリリースは自動更新非対応です"
        ));
    }
    Ok(())
}

/// Release asset name for the given variant on this platform.
/// GPL builds download `narou_rs_<key>-GPL.zip`; standard builds use the
/// unsuffixed name.
pub fn asset_name_for(variant: SelfUpdateVariant) -> Option<String> {
    let key = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "win_x64",
        ("windows", "aarch64") => "win_arm64",
        ("macos", "x86_64") => "mac_x64",
        ("macos", "aarch64") => "mac_arm64",
        ("linux", "x86_64") => "linux_x64",
        ("linux", "aarch64") => "linux_arm64",
        ("linux", "arm") => "linux_armv6",
        ("linux", "armv7") => "linux_armv7",
        _ => return None,
    };
    let suffix = match variant {
        SelfUpdateVariant::Gpl => "-GPL",
        SelfUpdateVariant::Standard => "",
    };
    Some(format!("narou_rs_{key}{suffix}.zip"))
}

/// Asset name matching this build's own variant (used when no explicit or
/// saved choice exists).
pub fn current_asset_name() -> Option<String> {
    asset_name_for(build_variant())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restores `USERPROFILE` / `HOME` so the isolated global settings
    /// directory does not leak into other tests.
    struct HomeDirGuard {
        userprofile: Option<std::ffi::OsString>,
        home: Option<std::ffi::OsString>,
    }

    impl HomeDirGuard {
        fn set(root: &Path) -> Self {
            let userprofile = std::env::var_os("USERPROFILE");
            let home = std::env::var_os("HOME");
            // SAFETY: the caller holds the shared global state guard.
            unsafe {
                std::env::set_var("USERPROFILE", root);
                std::env::set_var("HOME", root);
            }
            Self { userprofile, home }
        }
    }

    impl Drop for HomeDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.userprofile {
                    Some(value) => std::env::set_var("USERPROFILE", value),
                    None => std::env::remove_var("USERPROFILE"),
                }
                match &self.home {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }

    /// `self-update.variant` is the single source for the update variant: the
    /// settings UI and `narou setting` write it, the update flow reads it, and
    /// an explicit request still wins over it.
    #[test]
    fn saved_variant_preference_drives_the_update_variant() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        let _cwd_guard = crate::test_support::set_current_dir_for_test(temp.path());
        let _legacy = crate::test_support::legacy_yaml_guard();
        let _home = HomeDirGuard::set(temp.path());

        assert_eq!(saved_variant_preference(), None);
        crate::db::settings::update(SettingScope::Global, |settings| {
            settings.insert(
                VARIANT_SETTING_KEY.to_string(),
                serde_yaml::Value::String("gpl".to_string()),
            );
            Ok(())
        })
        .unwrap();

        assert_eq!(saved_variant_preference(), Some(SelfUpdateVariant::Gpl));
        assert!(
            !variant_choice_required(),
            "a stored preference must not be asked for again"
        );
        assert_eq!(
            resolve_variant(&SelfUpdateRequest::default()),
            SelfUpdateVariant::Gpl
        );
        assert_eq!(
            resolve_variant(&SelfUpdateRequest {
                variant: Some(SelfUpdateVariant::Standard),
            }),
            SelfUpdateVariant::Standard
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_cgroup_identifies_innermost_service_and_manager() {
        assert_eq!(
            systemd_service_from_cgroup("0::/system.slice/narou.service\n"),
            Some(SystemdService {
                unit: "narou.service".to_string(),
                user: false,
            })
        );
        assert_eq!(
            systemd_service_from_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/narou.service\n"
            ),
            Some(SystemdService {
                unit: "narou.service".to_string(),
                user: true,
            })
        );
        assert_eq!(
            systemd_service_from_cgroup("0::/user.slice/user-1000.slice/session-1.scope\n"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_handoff_uses_transient_unit_and_legacy_updater_arguments() {
        let service = SystemdService {
            unit: "narou.service".to_string(),
            user: false,
        };
        let command = systemd_update_command(
            &service,
            Path::new("/opt/narou/narou_rs_updater"),
            Path::new("/opt/narou/update.zip"),
            Path::new("/opt/narou"),
            1234,
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--unit".to_string()));
        assert!(args.contains(&"narou-rs-update-1234".to_string()));
        assert!(args.contains(&"--property=Type=exec".to_string()));
        assert!(args.contains(&r#""$@" && systemctl restart "$0""#.to_string()));
        assert!(!args.contains(&"--restart".to_string()));
        assert_eq!(args.last().unwrap(), "/opt/narou/update.log");
    }

    #[test]
    fn asset_name_for_appends_gpl_suffix() {
        if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
            assert_eq!(
                asset_name_for(SelfUpdateVariant::Standard).as_deref(),
                Some("narou_rs_win_x64.zip")
            );
            assert_eq!(
                asset_name_for(SelfUpdateVariant::Gpl).as_deref(),
                Some("narou_rs_win_x64-GPL.zip")
            );
        }
        if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
            assert_eq!(
                asset_name_for(SelfUpdateVariant::Standard).as_deref(),
                Some("narou_rs_linux_x64.zip")
            );
            assert_eq!(
                asset_name_for(SelfUpdateVariant::Gpl).as_deref(),
                Some("narou_rs_linux_x64-GPL.zip")
            );
        }
    }

    #[test]
    fn current_asset_name_matches_build_variant() {
        let expected = asset_name_for(build_variant());
        assert_eq!(current_asset_name(), expected);
    }

    #[test]
    fn variant_round_trips_through_str() {
        assert_eq!(
            SelfUpdateVariant::from_str_lossy("GPL"),
            Some(SelfUpdateVariant::Gpl)
        );
        assert_eq!(
            SelfUpdateVariant::from_str_lossy(" standard "),
            Some(SelfUpdateVariant::Standard)
        );
        assert_eq!(SelfUpdateVariant::from_str_lossy("bogus"), None);
    }

    #[test]
    fn parse_release_asset_accepts_https_github_asset_with_sha256_digest() {
        let digest = "a".repeat(64);
        let asset = serde_json::json!({
            "name": "narou_rs_win_x64.zip",
            "size": 123,
            "digest": format!("sha256:{digest}"),
            "browser_download_url": "https://github.com/Rumia-Channel/narou.rs/releases/download/v0.4.16/narou_rs_win_x64.zip"
        });
        let parsed = parse_release_asset(&asset).unwrap();
        assert_eq!(parsed.sha256, digest);
        assert_eq!(parsed.size, Some(123));
        assert_eq!(
            parsed.url,
            "https://github.com/Rumia-Channel/narou.rs/releases/download/v0.4.16/narou_rs_win_x64.zip"
        );
    }

    #[test]
    fn parse_release_asset_rejects_non_https_or_non_github_urls() {
        let digest = format!("sha256:{}", "b".repeat(64));
        for url in [
            "http://github.com/Rumia-Channel/narou.rs/releases/download/v1/x.zip",
            "https://example.com/x.zip",
            "https://objects.githubusercontent.com/x.zip",
        ] {
            let asset = serde_json::json!({
                "digest": digest,
                "browser_download_url": url,
            });
            assert!(
                parse_release_asset(&asset).is_err(),
                "URL should be rejected: {url}"
            );
        }
    }

    #[test]
    fn parse_release_asset_rejects_missing_or_malformed_digest() {
        let base = "https://github.com/Rumia-Channel/narou.rs/releases/download/v1/x.zip";
        let missing = serde_json::json!({ "browser_download_url": base });
        assert!(parse_release_asset(&missing).is_err());
        let malformed = serde_json::json!({
            "digest": "sha256:not-hex",
            "browser_download_url": base,
        });
        assert!(parse_release_asset(&malformed).is_err());
        let unsupported = serde_json::json!({
            "digest": "md5:deadbeef",
            "browser_download_url": base,
        });
        assert!(parse_release_asset(&unsupported).is_err());
    }
}
