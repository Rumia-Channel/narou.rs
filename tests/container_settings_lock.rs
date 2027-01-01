//! Container Web UI disables settings that the effective runtime configuration cannot use.
use std::collections::BTreeMap;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use serde_json::{Value, json};

struct Server {
    child: Child,
    _root: tempfile::TempDir,
    client: Client,
    base: String,
    token: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(container: bool, sqlite: bool, extra_env: &[(&str, &str)]) -> Self {
        Self::start_with_options(container, sqlite, true, extra_env)
    }

    /// `default_paths=false` のときは WS / キャッシュ / 一時ディレクトリの
    /// 既定 env を入れず、系統による巻き込み無効化を個別に検証できる。
    fn start_with_options(
        container: bool,
        sqlite: bool,
        default_paths: bool,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("library");
        let home = root.path().join("home");
        let state = library.join(".narou");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(home.join(".narousetting")).unwrap();
        std::fs::create_dir_all(root.path().join("cache")).unwrap();
        std::fs::create_dir_all(root.path().join("tmp")).unwrap();
        std::fs::write(home.join(".narousetting/global_setting.yaml"), "{}\n").unwrap();
        std::fs::write(state.join("local_setting.yaml"), "{}\n").unwrap();
        std::fs::write(
            state.join("storage-backend"),
            if sqlite { "sqlite" } else { "yaml" },
        )
        .unwrap();
        let records: BTreeMap<i64, Value> = [(1, "Fixture")].into_iter().map(|(id, title)| (id, json!({
            "id": id, "title": title, "author": "Fixture author",
            "file_title": format!("fixture-{id}"), "toc_url": format!("https://example.invalid/{id}/"),
            "sitename": "Fixture", "novel_type": 1, "end": false,
            "last_update": "2026-11-01 00:00:00.000000000 +00:00",
            "use_subdirectory": false, "tags": [], "ncode": format!("fixture{id}"),
            "suspend": false, "is_narou": false
        }))).collect();
        std::fs::write(
            state.join("database.yaml"),
            serde_yaml::to_string(&records).unwrap(),
        )
        .unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log_path = root.path().join("server.log");
        let log = std::fs::File::create(&log_path).unwrap();
        let cache_dir = root.path().join("cache");
        let tmp_dir = root.path().join("tmp");
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for name in [
            "PATH",
            "PATHEXT",
            "SYSTEMROOT",
            "WINDIR",
            "SYSTEMDRIVE",
            "MALLOC_CHECK_",
            "MALLOC_PERTURB_",
        ] {
            if let Some(value) = std::env::var_os(name) {
                env.insert(name.to_string(), value.to_string_lossy().into_owned());
            }
        }
        env.insert("HOME".into(), home.to_string_lossy().into_owned());
        env.insert("USERPROFILE".into(), home.to_string_lossy().into_owned());
        env.insert(
            "NAROU_RS_LEGACY_YAML".into(),
            if sqlite { "0" } else { "1" }.into(),
        );
        env.insert("NAROU_RS_BIND".into(), "127.0.0.1".into());
        env.insert("NAROU_RS_PORT".into(), port.to_string());
        // テスト用の一時キャッシュパスは常に有効な場所を指す (CI の /cache 書込不可に依存しない)。
        env.insert(
            "NAROU_RS_CACHE_DIR".into(),
            cache_dir.to_string_lossy().into_owned(),
        );
        if default_paths {
            env.insert("NAROU_RS_WS_PORT".into(), "0".into());
            env.insert(
                "NAROU_RS_TMP_DIR".into(),
                tmp_dir.to_string_lossy().into_owned(),
            );
        }
        if container {
            env.insert("NAROU_RS_DISABLE_SELF_UPDATE".into(), "1".into());
        }
        for (name, value) in extra_env {
            env.insert((*name).to_string(), (*value).to_string());
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
        command.env_clear();
        for (name, value) in &env {
            command.env(name, value);
        }
        let child = command
            .args(["web", "--no-browser", "--port", &port.to_string()])
            .current_dir(&library)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .unwrap();
        let mut server = Self {
            child,
            _root: root,
            client,
            base: format!("http://127.0.0.1:{port}"),
            token: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if server.client.get(&server.base).send().is_ok() {
                break;
            }
            assert!(
                server.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "server failed: {}",
                std::fs::read_to_string(&log_path).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        server.token = std::fs::read_to_string(state.join("server.pid"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        server
    }

    fn get(&self, path: &str) -> Value {
        let response = self
            .client
            .get(format!("{}{path}", self.base))
            .header("x-narou-internal-token", &self.token)
            .send()
            .unwrap()
            .error_for_status()
            .unwrap();
        serde_json::from_slice(&response.bytes().unwrap()).unwrap()
    }

    fn post(&self, path: &str, body: Value) -> Value {
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .header("x-narou-internal-token", &self.token)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body).unwrap())
            .send()
            .unwrap()
            .error_for_status()
            .unwrap();
        serde_json::from_slice(&response.bytes().unwrap()).unwrap()
    }
}

fn setting<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["settings"]
        .as_array()
        .expect("settings array")
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("{name} must be listed"))
}

fn assert_ineffective(view: &Value, name: &str) -> String {
    let item = setting(view, name);
    assert_eq!(item["ineffective"], true, "{name} must be disabled: {item}");
    let note = item["ineffective_note"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!note.is_empty(), "{name} must include a reason");
    assert!(
        item["ineffective_label"].as_str().is_some(),
        "{name} must include a label"
    );
    note
}

fn assert_editable(view: &Value, name: &str) {
    let item = setting(view, name);
    assert_ne!(
        item["ineffective"], true,
        "{name} must stay editable: {item}"
    );
    assert!(
        item.get("ineffective_label").is_none(),
        "{name} must not be labelled"
    );
}

#[test]
fn container_setting_families_sweep_sibling_settings() {
    // S3 接続情報と cache.dir のみを env で指定し、兄弟設定の個別 env は未設定。
    let server = Server::start_with_options(
        true,
        true,
        false,
        &[
            ("NAROU_RS_PROFILE", "server"),
            ("NAROU_RS_CONTENT_BACKEND", "s3"),
            ("NAROU_RS_ASSET_BACKEND", "s3"),
            ("S3_ENDPOINT", "http://127.0.0.1:9"),
            ("S3_BUCKET", "fixture-bucket"),
            ("S3_REGION", "us-east-1"),
            ("S3_PREFIX", "fixture-prefix"),
            ("S3_ACCESS_KEY_ID", "fixture-key"),
            ("S3_SECRET_ACCESS_KEY", "fixture-secret"),
            ("NAROU_ALLOW_NO_PASSWORD", "1"),
        ],
    );
    let view = server.get("/api/global_setting");
    for name in ["s3.timeout-seconds", "s3.max-retries", "s3.max-connections"] {
        let note = assert_ineffective(&view, name);
        assert_eq!(setting(&view, name)["ineffective_label"], "環境変数で固定");
        assert!(note.contains("S3 バックエンド"), "{name}: {note}");
        assert!(note.contains("S3_ENDPOINT"), "{name}: {note}");
    }
    for name in [
        "cache.max-bytes",
        "tmp.dir",
        "server-profile",
        "server-ws-port",
    ] {
        let note = assert_ineffective(&view, name);
        assert_eq!(setting(&view, name)["ineffective_label"], "環境変数で固定");
        if name == "cache.max-bytes" || name == "tmp.dir" {
            assert!(note.contains("パス・キャッシュ系統"), "{name}: {note}");
            assert!(note.contains("NAROU_RS_CACHE_DIR"), "{name}: {note}");
        } else if name == "server-ws-port" {
            assert!(note.contains("サーバー実行系統"), "{name}: {note}");
            assert!(note.contains("NAROU_RS_PORT"), "{name}: {note}");
        }
    }
    for name in ["s3.timeout-seconds", "cache.max-bytes"] {
        let rejected = server.post("/api/global_setting", json!({"settings": {name: 1}}));
        assert_eq!(rejected["success"], false, "{name}: {rejected}");
        assert!(
            rejected["message"]
                .as_str()
                .unwrap_or_default()
                .contains("現在の環境では変更できません"),
            "{name}: {rejected}"
        );
    }
}

#[test]
fn container_env_locked_settings_are_marked_and_rejected() {
    let server = Server::start(
        true,
        false,
        &[
            ("NAROU_RS_PROFILE", "local"),
            ("NAROU_RS_CACHE_MAX_BYTES", "64MiB"),
            ("NAROU_RS_LOG_LEVEL", "info"),
            ("NAROU_RS_DOWNLOAD_PARALLEL", "2"),
            ("NAROU_RS_CONVERT_PARALLEL", "1"),
            ("NAROU_RS_KEEP_TXT", "0"),
            ("NAROU_RS_SECTION_CACHE", "0"),
            ("NAROU_RS_MIRROR_FILES", "0"),
        ],
    );
    let view = server.get("/api/global_setting");
    for (name, env_name) in [
        ("server-profile", "NAROU_RS_PROFILE"),
        ("server-bind", "NAROU_RS_BIND"),
        ("server-port", "NAROU_RS_PORT"),
        ("server-ws-port", "NAROU_RS_WS_PORT"),
        ("cache.dir", "NAROU_RS_CACHE_DIR"),
        ("cache.max-bytes", "NAROU_RS_CACHE_MAX_BYTES"),
        ("tmp.dir", "NAROU_RS_TMP_DIR"),
        ("logging.level", "NAROU_RS_LOG_LEVEL"),
        ("download.parallel", "NAROU_RS_DOWNLOAD_PARALLEL"),
        ("update.max-parallel-domains", "NAROU_RS_DOWNLOAD_PARALLEL"),
        ("convert.parallel", "NAROU_RS_CONVERT_PARALLEL"),
        ("convert.keep-txt", "NAROU_RS_KEEP_TXT"),
        ("convert.section-cache", "NAROU_RS_SECTION_CACHE"),
        ("sqlite.mirror-files", "NAROU_RS_MIRROR_FILES"),
    ] {
        let note = assert_ineffective(&view, name);
        assert_eq!(setting(&view, name)["ineffective_label"], "環境変数で固定");
        assert!(note.contains(env_name), "{name}: {note}");
    }
    let self_update = assert_ineffective(&view, "self-update.variant");
    assert!(self_update.contains("自動アップデート"), "{self_update}");
    for name in [
        "update.interval",
        "download.interval",
        "webui.theme",
        "over18",
    ] {
        assert_editable(&view, name);
    }
    // YAML 管理なので SQLite 専用設定も無効。
    let mirror_note = assert_ineffective(&view, "sqlite.mirror-files");
    assert!(mirror_note.contains("環境変数") || mirror_note.contains("YAML"));

    let rejected = server.post(
        "/api/global_setting",
        json!({"settings": {"server-port": 9999}}),
    );
    assert_eq!(rejected["success"], false, "{rejected}");
    let message = rejected["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("現在の環境では変更できません"),
        "{message}"
    );
    assert!(message.contains("server-port"), "{message}");

    let mixed = server.post(
        "/api/global_setting",
        json!({"settings": {"server-port": 9999, "update.interval": 3.5}}),
    );
    assert_eq!(
        mixed["success"], false,
        "mixed save must be rejected as a whole"
    );
    let after_reject = server.get("/api/global_setting");
    assert!(setting(&after_reject, "update.interval")["value"].is_null());

    let allowed = server.post(
        "/api/global_setting",
        json!({"settings": {"update.interval": 3.5}}),
    );
    assert_eq!(allowed["success"], true, "{allowed}");
    assert_eq!(
        setting(&server.get("/api/global_setting"), "update.interval")["value"],
        3.5
    );
}

#[test]
fn container_s3_environment_locks_backend_and_local_output_settings() {
    let server = Server::start(
        true,
        true,
        &[
            ("NAROU_RS_CONTENT_BACKEND", "s3"),
            ("NAROU_RS_ASSET_BACKEND", "s3"),
            ("S3_ENDPOINT", "http://127.0.0.1:9"),
            ("S3_BUCKET", "fixture-bucket"),
            ("S3_REGION", "us-east-1"),
            ("S3_PREFIX", "fixture-prefix"),
            ("S3_ACCESS_KEY_ID", "fixture-key"),
            ("S3_SECRET_ACCESS_KEY", "fixture-secret"),
            ("NAROU_ALLOW_NO_PASSWORD", "1"),
        ],
    );
    let view = server.get("/api/global_setting");
    for (name, variable) in [
        ("s3.content-backend", "NAROU_RS_CONTENT_BACKEND"),
        ("s3.asset-backend", "NAROU_RS_ASSET_BACKEND"),
        ("s3.endpoint", "S3_ENDPOINT"),
        ("s3.bucket", "S3_BUCKET"),
        ("s3.region", "S3_REGION"),
        ("s3.prefix", "S3_PREFIX"),
        ("s3.access-key-id", "S3_ACCESS_KEY_ID"),
        ("s3.secret-access-key", "S3_SECRET_ACCESS_KEY"),
    ] {
        let note = assert_ineffective(&view, name);
        assert_eq!(setting(&view, name)["ineffective_label"], "環境変数で固定");
        assert!(note.contains(variable), "{name}: {note}");
    }
    for name in [
        "convert.copy-to",
        "convert.copy-zip-to",
        "convert.copy-to-grouping",
        "device",
        "convert.multi-device",
        "convert.make-zip",
        "convert.add-dc-subject-to-epub",
        "convert.dc-subject-exclude-tags",
        "convert.no-open",
        "send.without-freeze",
        "send.backup-bookmark",
        "hotentry",
        "hotentry.auto-mail",
        "difftool",
        "difftool.arg",
        "download.browser-token",
        "download.relay-sites",
        "color-parser",
        "server-digest-auth.enable",
    ] {
        assert_ineffective(&view, name);
    }
    for name in [
        "update.interval",
        "download.interval",
        "convert.keep-txt",
        "convert.section-cache",
        "convert.rotate-image",
        "convert.image-compress",
        "convert.epub-font",
        "convert.filename-to-ncode",
        "webui.theme",
        "over18",
        "mail.attachment-filename-pattern",
        "external-api.allowed-origins",
    ] {
        assert_editable(&view, name);
    }

    for name in [
        "s3.asset-backend",
        "convert.copy-to",
        "device",
        "server-basic-auth.require-for-external-bind",
    ] {
        let value = match name {
            "s3.asset-backend" => json!("local"),
            "convert.copy-to" => json!("/tmp/out"),
            "server-basic-auth.require-for-external-bind" => json!(true),
            _ => json!("epub"),
        };
        let rejected = server.post("/api/global_setting", json!({"settings": {name: value}}));
        assert_eq!(rejected["success"], false, "{name}: {rejected}");
    }
}

#[test]
fn container_without_s3_disables_s3_settings_and_browser_epub() {
    let server = Server::start(
        true,
        true,
        &[
            ("NAROU_RS_CONTENT_BACKEND", "sqlite"),
            ("NAROU_RS_ASSET_BACKEND", "local"),
        ],
    );
    let view = server.get("/api/global_setting");
    for name in ["s3.content-backend", "s3.asset-backend"] {
        let note = assert_ineffective(&view, name);
        assert!(note.contains("環境変数"), "{name}: {note}");
    }
    for name in [
        "s3.endpoint",
        "s3.bucket",
        "s3.region",
        "s3.prefix",
        "s3.access-key-id",
        "s3.secret-access-key",
    ] {
        let note = assert_ineffective(&view, name);
        assert!(note.contains("S3 バックエンド"), "{name}: {note}");
    }
    let browser = assert_ineffective(&view, "convert.browser-epub");
    assert!(browser.contains("S3 バックエンド"), "{browser}");
    // ローカル保存のコンテナでもコンテナ由来の制限は有効。
    for name in [
        "convert.copy-to",
        "device",
        "convert.multi-device",
        "download.browser-token",
    ] {
        assert_ineffective(&view, name);
    }
    for name in [
        "sqlite.mirror-files",
        "narou-compat",
        "update.max-parallel-domains",
    ] {
        assert_editable(&view, name);
    }
    let rejected = server.post(
        "/api/global_setting",
        json!({"settings": {"s3.endpoint": "https://example.invalid"}}),
    );
    assert_eq!(rejected["success"], false, "{rejected}");
}

#[test]
fn local_native_keeps_local_settings_editable_and_shadows_parallel_setting() {
    let server = Server::start(false, true, &[]);
    let view = server.get("/api/global_setting");
    for name in [
        "device",
        "convert.copy-to",
        "convert.multi-device",
        "send.without-freeze",
        "hotentry",
        "difftool",
        "download.browser-token",
        "convert.epub-engine",
        "s3.endpoint",
        "update.max-parallel-domains",
    ] {
        assert_editable(&view, name);
    }
    for name in [
        "download.relay-sites",
        "color-parser",
        "server-digest-auth.enable",
        "convert.browser-epub",
    ] {
        assert_ineffective(&view, name);
    }
    // 非コンテナではローカル設定を変更できる。
    let allowed = server.post(
        "/api/global_setting",
        json!({"settings": {"device": "epub"}}),
    );
    assert_eq!(allowed["success"], true, "{allowed}");
    // download.parallel を保存すると update.max-parallel-domains は遮蔽される。
    let simultaneous = server.post(
        "/api/global_setting",
        json!({"settings": {"download.parallel": 3, "update.max-parallel-domains": 8}}),
    );
    assert_eq!(simultaneous["success"], false, "{simultaneous}");
    let saved = server.post(
        "/api/global_setting",
        json!({"settings": {"download.parallel": 3}}),
    );
    assert_eq!(saved["success"], true, "{saved}");
    let after = server.get("/api/global_setting");
    let note = assert_ineffective(&after, "update.max-parallel-domains");
    assert!(note.contains("download.parallel"), "{note}");
    let rejected = server.post(
        "/api/global_setting",
        json!({"settings": {"update.max-parallel-domains": 8}}),
    );
    assert_eq!(rejected["success"], false, "{rejected}");
    // 同じリクエストで download.parallel を外せば update.max-parallel-domains を変更できる。
    let cleared = server.post(
        "/api/global_setting",
        json!({"settings": {"download.parallel": null, "update.max-parallel-domains": 8}}),
    );
    assert_eq!(cleared["success"], true, "{cleared}");
    let editable = server.get("/api/global_setting");
    assert_editable(&editable, "download.parallel");
    assert_editable(&editable, "update.max-parallel-domains");
}
