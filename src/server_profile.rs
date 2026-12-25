//! Native execution profile and server runtime configuration.
//!
//! The local profile is the default and keeps every existing local behaviour
//! (YAML/SQLite selection, local illustrations, browser auto-open). The server
//! profile is the headless VPS/container profile documented in
//! `docs/native-server-vps.md`: SQLite is the management database and S3 is
//! the default content/illustration backend.
//!
//! Environment variables are resolved at startup. Secret values are never
//! formatted here and are not included in diagnostics.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::error::{NarouError, Result};

pub const PROFILE_SETTING: &str = "server-profile";
pub const PROFILE_ENV: &str = "NAROU_RS_PROFILE";
pub const LIBRARY_ENV: &str = "NAROU_RS_LIBRARY";
pub const CONFIG_DIR_ENV: &str = "NAROU_RS_CONFIG_DIR";
pub const BIND_ENV: &str = "NAROU_RS_BIND";
pub const PORT_ENV: &str = "NAROU_RS_PORT";
pub const WS_PORT_ENV: &str = "NAROU_RS_WS_PORT";
pub const CACHE_DIR_ENV: &str = "NAROU_RS_CACHE_DIR";
pub const CACHE_MAX_BYTES_ENV: &str = "NAROU_RS_CACHE_MAX_BYTES";
pub const TMP_DIR_ENV: &str = "NAROU_RS_TMP_DIR";
pub const LOG_LEVEL_ENV: &str = "NAROU_RS_LOG_LEVEL";
pub const DOWNLOAD_PARALLEL_ENV: &str = "NAROU_RS_DOWNLOAD_PARALLEL";
pub const CONVERT_PARALLEL_ENV: &str = "NAROU_RS_CONVERT_PARALLEL";

pub const DEFAULT_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_S3_TIMEOUT_SECONDS: u64 = 60;
pub const DEFAULT_S3_MAX_RETRIES: u32 = 3;
pub const DEFAULT_S3_MAX_CONNECTIONS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeProfile {
    Local,
    Server,
}

impl RuntimeProfile {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "local" | "native" => Some(Self::Local),
            "server" | "vps" | "native-server" => Some(Self::Server),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Server => "server",
        }
    }
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Resolve the effective runtime profile.
///
/// An explicit environment override wins over the stored `server-profile`
/// setting so a container can force the server profile without rewriting the
/// library's local setting file. Unknown values are rejected by
/// [`validate_runtime`] at startup; the tolerant accessor used by storage
/// code treats them as local until validation reports the error.
pub fn profile() -> RuntimeProfile {
    resolve_profile(nonempty_env(PROFILE_ENV), || {
        crate::compat::load_local_setting_string(PROFILE_SETTING)
    })
    .unwrap_or(RuntimeProfile::Local)
}

pub fn try_profile() -> Result<RuntimeProfile> {
    let env = nonempty_env(PROFILE_ENV);
    let setting = || crate::compat::load_local_setting_string(PROFILE_SETTING);
    if let Some(raw) = env.as_deref() {
        return RuntimeProfile::parse(raw).ok_or_else(|| {
            NarouError::Platform(format!(
                "invalid {PROFILE_ENV} value (expected local or server)"
            ))
        });
    }
    if let Some(raw) = setting() {
        return RuntimeProfile::parse(&raw).ok_or_else(|| {
            NarouError::Platform(format!(
                "invalid {PROFILE_SETTING} value (expected local or server)"
            ))
        });
    }
    Ok(RuntimeProfile::Local)
}

fn resolve_profile(
    env: Option<String>,
    setting: impl FnOnce() -> Option<String>,
) -> Option<RuntimeProfile> {
    match env {
        Some(raw) => RuntimeProfile::parse(&raw),
        None => setting()
            .and_then(|raw| RuntimeProfile::parse(&raw))
            .or(Some(RuntimeProfile::Local)),
    }
}

/// True when the process runs with `NAROU_RS_PROFILE=server` or the
/// `server-profile=server` setting. Storage code uses this to choose
/// fail-closed defaults; startup calls [`validate_runtime`] to reject invalid
/// values.
pub fn is_server() -> bool {
    profile() == RuntimeProfile::Server
}

/// Library root override for containers (`NAROU_RS_LIBRARY`).
pub fn library_root() -> Option<PathBuf> {
    nonempty_env(LIBRARY_ENV).map(PathBuf::from)
}

pub fn bind_host_override() -> Option<String> {
    nonempty_env(BIND_ENV)
}

pub fn port_override() -> Result<Option<u16>> {
    parse_u16_env(PORT_ENV)
}

pub fn ws_port_override() -> Result<Option<u16>> {
    parse_u16_env(WS_PORT_ENV)
}

fn parse_u16_env(name: &str) -> Result<Option<u16>> {
    let Some(raw) = nonempty_env(name) else {
        return Ok(None);
    };
    raw.parse::<u16>()
        .map(Some)
        .map_err(|_| NarouError::Platform(format!("{name} must be an integer from 0 to 65535")))
}

/// Setting (`cache.dir`) or environment (`NAROU_RS_CACHE_DIR`) for the
/// cache root. Relative paths are resolved against the process current
/// directory, matching the existing path conventions.
pub fn cache_dir() -> Option<PathBuf> {
    nonempty_env(CACHE_DIR_ENV)
        .or_else(|| crate::compat::load_local_setting_string("cache.dir"))
        .map(PathBuf::from)
}

pub fn cache_max_bytes() -> Result<Option<u64>> {
    if let Some(raw) = nonempty_env(CACHE_MAX_BYTES_ENV) {
        return parse_byte_size(&raw, CACHE_MAX_BYTES_ENV).map(Some);
    }
    if let Some(raw) = crate::compat::load_local_setting_string("cache.max-bytes") {
        return parse_byte_size(&raw, "cache.max-bytes").map(Some);
    }
    Ok(is_server().then_some(DEFAULT_CACHE_MAX_BYTES))
}

static STARTUP_CACHE_MAX_BYTES: OnceLock<Option<u64>> = OnceLock::new();

/// Cache write path uses the value captured at startup so a hot conversion
/// never re-enters setting loading while database locks are held.
pub fn cache_max_bytes_for_writes() -> Option<u64> {
    STARTUP_CACHE_MAX_BYTES
        .get()
        .copied()
        .flatten()
        .or_else(|| {
            nonempty_env(CACHE_MAX_BYTES_ENV)
                .and_then(|raw| parse_byte_size(&raw, CACHE_MAX_BYTES_ENV).ok())
        })
}

pub fn parse_byte_size(raw: &str, label: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NarouError::Platform(format!("{label} is empty")));
    }
    let lower = trimmed.to_ascii_lowercase();
    let (number, multiplier) = if let Some(value) = lower
        .strip_suffix("gib")
        .or_else(|| lower.strip_suffix("gb"))
    {
        (value, 1024u64 * 1024 * 1024)
    } else if let Some(value) = lower
        .strip_suffix("mib")
        .or_else(|| lower.strip_suffix("mb"))
    {
        (value, 1024u64 * 1024)
    } else if let Some(value) = lower
        .strip_suffix("kib")
        .or_else(|| lower.strip_suffix("kb"))
    {
        (value, 1024u64)
    } else if let Some(value) = lower.strip_suffix('b') {
        (value, 1u64)
    } else {
        (lower.as_str(), 1u64)
    };
    let parsed = number
        .trim()
        .parse::<u64>()
        .map_err(|_| NarouError::Platform(format!("{label} must be a byte size")))?;
    parsed
        .checked_mul(multiplier)
        .filter(|value| *value > 0)
        .ok_or_else(|| NarouError::Platform(format!("{label} must be greater than zero")))
}

pub fn temp_dir() -> Option<PathBuf> {
    nonempty_env(TMP_DIR_ENV)
        .or_else(|| crate::compat::load_local_setting_string("tmp.dir"))
        .map(PathBuf::from)
}

pub fn log_level() -> Result<Option<String>> {
    let Some(raw) = nonempty_env(LOG_LEVEL_ENV)
        .or_else(|| crate::compat::load_local_setting_string("logging.level"))
    else {
        return Ok(None);
    };
    let normalized = raw.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "error" | "warn" | "info" | "debug" | "trace" | "off"
    ) {
        Ok(Some(normalized))
    } else {
        Err(NarouError::Platform(
            "invalid log level (expected error, warn, info, debug, trace or off)".into(),
        ))
    }
}

fn parse_positive_usize(raw: &str, label: &str) -> Result<usize> {
    let value = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| NarouError::Platform(format!("{label} must be a positive integer")))?;
    if value == 0 {
        return Err(NarouError::Platform(format!(
            "{label} must be greater than zero"
        )));
    }
    Ok(value)
}

pub fn download_parallel_override() -> Result<Option<usize>> {
    nonempty_env(DOWNLOAD_PARALLEL_ENV)
        .map(|raw| parse_positive_usize(&raw, DOWNLOAD_PARALLEL_ENV))
        .transpose()
}

pub fn convert_parallel_override() -> Result<Option<usize>> {
    nonempty_env(CONVERT_PARALLEL_ENV)
        .map(|raw| parse_positive_usize(&raw, CONVERT_PARALLEL_ENV))
        .transpose()
}

fn stored_positive_setting(name: &str) -> Option<usize> {
    let value = crate::compat::load_local_setting_value(name)?;
    let parsed = match value {
        serde_yaml::Value::Number(number) => number
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())?,
        serde_yaml::Value::String(text) => text.trim().parse::<usize>().ok()?,
        _ => return None,
    };
    (parsed > 0).then_some(parsed)
}

/// Effective upper bound for parallel domain downloads/updates. Existing
/// `update.max-parallel-domains` stays authoritative for local libraries;
/// `download.parallel` and `NAROU_RS_DOWNLOAD_PARALLEL` can override it.
pub fn effective_download_parallel() -> usize {
    if let Ok(Some(value)) = download_parallel_override() {
        return value.clamp(1, 256);
    }
    if let Some(value) = stored_positive_setting("download.parallel") {
        return value.clamp(1, 256);
    }
    if let Some(value) = stored_positive_setting("update.max-parallel-domains") {
        return value.clamp(1, 256);
    }
    if is_server() { 2 } else { 4 }
}

/// Effective conversion parallelism. The native server queue runs at most
/// one conversion in the secondary lane unless the operator opts into more
/// through the environment/setting; callers clamp to their own worker count.
pub fn effective_convert_parallel() -> usize {
    if let Ok(Some(value)) = convert_parallel_override() {
        return value.clamp(1, 16);
    }
    stored_positive_setting("convert.parallel")
        .unwrap_or(1)
        .clamp(1, 16)
}

/// Apply environment-only process settings (temp directory) and create the
/// configured cache/temp directories. Called once at startup before any
/// worker thread uses tempdirs.
pub fn apply_process_environment() -> Result<()> {
    if let Some(dir) = temp_dir() {
        std::fs::create_dir_all(&dir).map_err(|error| {
            NarouError::Platform(format!(
                "cannot create temporary directory {}: {error}",
                dir.display()
            ))
        })?;
        // Rust 2024 marks set_var unsafe because it races with concurrent
        // environment reads; startup runs this before spawning worker threads.
        unsafe {
            std::env::set_var("TMPDIR", &dir);
            std::env::set_var("TEMP", &dir);
            std::env::set_var("TMP", &dir);
        }
    }
    if let Some(dir) = cache_dir() {
        std::fs::create_dir_all(&dir).map_err(|error| {
            NarouError::Platform(format!(
                "cannot create cache directory {}: {error}",
                dir.display()
            ))
        })?;
    }
    if let Some(dir) = nonempty_env(CONFIG_DIR_ENV) {
        std::fs::create_dir_all(&dir).map_err(|error| {
            NarouError::Platform(format!("cannot create config directory {dir}: {error}"))
        })?;
    }
    if let Some(bytes) = cache_max_bytes()?
        && bytes == 0
    {
        return Err(NarouError::Platform(
            "cache.max-bytes must be greater than zero".into(),
        ));
    }
    let _ = STARTUP_CACHE_MAX_BYTES.set(cache_max_bytes()?);
    Ok(())
}

/// Validate all profile-level values that must fail before listeners bind.
pub fn validate_runtime() -> Result<RuntimeProfile> {
    let profile = try_profile()?;
    if let Some(port) = port_override()?
        && port == 0
    {
        return Err(NarouError::Platform(format!(
            "{PORT_ENV} must be greater than zero"
        )));
    }
    let _ = ws_port_override()?;
    let _ = log_level()?;
    let _ = download_parallel_override()?;
    let _ = convert_parallel_override()?;
    let _ = cache_max_bytes()?;
    Ok(profile)
}

/// Value of `server-profile` default shown in the setting UI.
pub fn default_profile_setting() -> &'static str {
    "local"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_aliases_parse_and_unknown_is_rejected() {
        assert_eq!(RuntimeProfile::parse("local"), Some(RuntimeProfile::Local));
        assert_eq!(
            RuntimeProfile::parse(" SERVER "),
            Some(RuntimeProfile::Server)
        );
        assert_eq!(RuntimeProfile::parse("vps"), Some(RuntimeProfile::Server));
        assert_eq!(RuntimeProfile::parse("cloudflare"), None);
        assert_eq!(RuntimeProfile::parse(""), Some(RuntimeProfile::Local));
    }

    #[test]
    fn explicit_environment_wins_over_stored_setting() {
        assert_eq!(
            resolve_profile(Some("server".into()), || Some("local".into())),
            Some(RuntimeProfile::Server)
        );
        assert_eq!(
            resolve_profile(None, || Some("server".into())),
            Some(RuntimeProfile::Server)
        );
        assert_eq!(resolve_profile(None, || None), Some(RuntimeProfile::Local));
    }

    #[test]
    fn byte_sizes_accept_binary_and_decimal_suffixes() {
        assert_eq!(parse_byte_size("512", "test").unwrap(), 512);
        assert_eq!(parse_byte_size("2KiB", "test").unwrap(), 2048);
        assert_eq!(parse_byte_size("3mb", "test").unwrap(), 3 * 1024 * 1024);
        assert_eq!(parse_byte_size("1GiB", "test").unwrap(), 1024 * 1024 * 1024);
        assert!(parse_byte_size("0", "test").is_err());
        assert!(parse_byte_size("nope", "test").is_err());
    }
}
