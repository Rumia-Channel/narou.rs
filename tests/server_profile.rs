//! Native server profile, health endpoints, and environment configuration.

use std::sync::Mutex;

use axum::http::{StatusCode, header};
use narou_rs::server_profile::{self, RuntimeProfile};
use narou_rs::web::health;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&'static str, &str)]) -> Self {
        let names: Vec<&'static str> = pairs
            .iter()
            .map(|(name, _)| *name)
            .chain([
                "NAROU_RS_LIBRARY",
                "NAROU_RS_CONFIG_DIR",
                "NAROU_RS_PROFILE",
                "NAROU_WEB_USER",
                "NAROU_WEB_PASSWORD",
                "NAROU_WEB_PASSWORD_FILE",
                "NAROU_ALLOW_NO_PASSWORD",
                "NAROU_RS_BIND",
                "NAROU_RS_PORT",
                "NAROU_RS_WS_PORT",
                "NAROU_RS_S3_TIMEOUT_SECONDS",
                "NAROU_RS_S3_MAX_RETRIES",
                "NAROU_RS_S3_MAX_CONNECTIONS",
            ])
            .collect();
        let saved = names
            .into_iter()
            .map(|name| (name, std::env::var_os(name)))
            .collect::<Vec<_>>();
        for name in saved.iter().map(|(name, _)| *name) {
            unsafe { std::env::remove_var(name) };
        }
        for (name, value) in pairs {
            unsafe { std::env::set_var(name, value) };
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

fn setup_library() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
    temp
}

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn healthz_is_lightweight_and_readyz_separates_liveness() {
    health::mark_not_ready();
    let response = health::healthz().await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let value = body_json(response).await;
    assert_eq!(value["status"], "ok");

    health::mark_ready();
    let response = health::readyz().await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let value = body_json(response).await;
    assert_eq!(value["status"], "ready");
    assert_eq!(value["service"], "narou_rs");
    health::mark_not_ready();
}

#[test]
fn version_reports_build_and_profile_without_secrets() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = EnvGuard::set(&[("NAROU_RS_PROFILE", "server")]);
    let response = futures::executor::block_on(health::version());
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let value = futures::executor::block_on(body_json(response));
    assert_eq!(value["name"], "narou.rs");
    assert!(value["version"].as_str().is_some());
    assert_eq!(value["profile"], "server");
    assert!(value["build_variant"].as_str().is_some());
    assert!(value["os"].as_str().is_some());
    assert!(value["arch"].as_str().is_some());
    let text = value.to_string();
    for forbidden in [
        "S3_SECRET",
        "secret-access-key",
        "password",
        "X-Amz-Signature",
    ] {
        assert!(
            !text.contains(forbidden),
            "version leaked {forbidden}: {text}"
        );
    }
}

#[test]
fn profile_parsing_and_environment_override_are_fail_closed() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _lib = setup_library();
    let root = _lib.path().to_string_lossy().to_string();
    let _guard = EnvGuard::set(&[("NAROU_RS_LIBRARY", root.as_str())]);
    assert_eq!(
        server_profile::try_profile().unwrap(),
        RuntimeProfile::Local
    );

    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", root.as_str()),
        ("NAROU_RS_PROFILE", "server"),
    ]);
    assert!(server_profile::is_server());
    assert_eq!(
        server_profile::try_profile().unwrap(),
        RuntimeProfile::Server
    );

    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", root.as_str()),
        ("NAROU_RS_PROFILE", "cloudflare"),
    ]);
    assert!(server_profile::validate_runtime().is_err());
}

#[test]
fn container_address_and_port_overrides_are_validated() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = EnvGuard::set(&[
        ("NAROU_RS_BIND", "0.0.0.0"),
        ("NAROU_RS_PORT", "18080"),
        ("NAROU_RS_WS_PORT", "0"),
        ("NAROU_RS_S3_TIMEOUT_SECONDS", "30"),
        ("NAROU_RS_S3_MAX_RETRIES", "2"),
        ("NAROU_RS_S3_MAX_CONNECTIONS", "3"),
    ]);
    assert_eq!(
        server_profile::bind_host_override().as_deref(),
        Some("0.0.0.0")
    );
    assert_eq!(server_profile::port_override().unwrap(), Some(18080));
    assert_eq!(server_profile::ws_port_override().unwrap(), Some(0));
    server_profile::validate_runtime().unwrap();

    let _guard = EnvGuard::set(&[("NAROU_RS_PORT", "not-a-port")]);
    assert!(server_profile::validate_runtime().is_err());
}

#[test]
fn byte_limits_and_parallel_overrides_parse_strictly() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = EnvGuard::set(&[
        ("NAROU_RS_CACHE_MAX_BYTES", "128MiB"),
        ("NAROU_RS_DOWNLOAD_PARALLEL", "2"),
        ("NAROU_RS_CONVERT_PARALLEL", "1"),
    ]);
    assert_eq!(
        server_profile::cache_max_bytes().unwrap(),
        Some(128 * 1024 * 1024)
    );
    assert_eq!(
        server_profile::download_parallel_override().unwrap(),
        Some(2)
    );
    assert_eq!(
        server_profile::convert_parallel_override().unwrap(),
        Some(1)
    );

    let _guard = EnvGuard::set(&[("NAROU_RS_DOWNLOAD_PARALLEL", "0")]);
    assert!(server_profile::validate_runtime().is_err());
}

#[test]
fn library_and_config_directory_environment_are_honored() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let library = setup_library();
    let config = tempfile::tempdir().unwrap();
    let lib_text = library.path().to_string_lossy().to_string();
    let cfg_text = config.path().to_string_lossy().to_string();
    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", lib_text.as_str()),
        ("NAROU_RS_CONFIG_DIR", cfg_text.as_str()),
    ]);
    assert!(narou_rs::db::narou_root_exists());
    let inventory = narou_rs::db::inventory::Inventory::with_default_root().unwrap();
    assert_eq!(inventory.root_dir(), library.path());

    let mut global = std::collections::HashMap::new();
    global.insert(
        "server-bind".to_string(),
        serde_yaml::Value::String("127.0.0.1".to_string()),
    );
    narou_rs::db::settings::save_for_root(
        library.path(),
        narou_rs::setting_core::SettingScope::Global,
        &global,
    )
    .unwrap();
    assert!(config.path().join("global_setting.yaml").is_file());
}

#[test]
fn basic_auth_environment_supplies_credentials_and_explicit_opt_out() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let library = setup_library();
    let config = tempfile::tempdir().unwrap();
    let lib_text = library.path().to_string_lossy().to_string();
    let cfg_text = config.path().to_string_lossy().to_string();
    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", lib_text.as_str()),
        ("NAROU_RS_CONFIG_DIR", cfg_text.as_str()),
        ("NAROU_WEB_USER", "alice"),
        ("NAROU_WEB_PASSWORD", "correct horse battery staple"),
    ]);
    let security = narou_rs::web::server_security::ServerSecurity::load("0.0.0.0").unwrap();
    assert!(security.basic_auth_header.is_some());
    assert!(security.require_basic_auth_for_external_bind);
    let settings = narou_rs::db::settings::load_for_root(
        library.path(),
        narou_rs::setting_core::SettingScope::Global,
    )
    .unwrap();
    assert!(!settings.contains_key("server-basic-auth.password"));

    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", lib_text.as_str()),
        ("NAROU_RS_CONFIG_DIR", cfg_text.as_str()),
        ("NAROU_ALLOW_NO_PASSWORD", "1"),
    ]);
    let security = narou_rs::web::server_security::ServerSecurity::load("0.0.0.0").unwrap();
    assert!(security.basic_auth_header.is_none());
    assert!(!security.require_basic_auth_for_external_bind);
}

#[test]
fn password_file_is_supported_without_embedding_secret_in_settings() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let library = setup_library();
    let config = tempfile::tempdir().unwrap();
    let secret = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        secret.path(),
        "file-password
",
    )
    .unwrap();
    let lib_text = library.path().to_string_lossy().to_string();
    let cfg_text = config.path().to_string_lossy().to_string();
    let secret_text = secret.path().to_string_lossy().to_string();
    let _guard = EnvGuard::set(&[
        ("NAROU_RS_LIBRARY", lib_text.as_str()),
        ("NAROU_RS_CONFIG_DIR", cfg_text.as_str()),
        ("NAROU_WEB_PASSWORD_FILE", secret_text.as_str()),
    ]);
    use base64::Engine as _;
    let security = narou_rs::web::server_security::ServerSecurity::load("0.0.0.0").unwrap();
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:file-password")
    );
    assert_eq!(
        security.basic_auth_header.as_deref(),
        Some(expected.as_str())
    );
}

#[tokio::test]
async fn health_and_version_handlers_return_valid_json() {
    let response = health::healthz().await;
    let value = body_json(response).await;
    assert_eq!(value["status"], "ok");
    let response = health::version().await;
    let value = body_json(response).await;
    assert_eq!(value["name"], "narou.rs");
}
