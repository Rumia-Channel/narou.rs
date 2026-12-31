//! Container Web UI locks settings overridden by environment variables.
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
    fn start() -> Self {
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
        std::fs::write(state.join("storage-backend"), "yaml").unwrap();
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
        command.env_clear();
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
                command.env(name, value);
            }
        }
        let child = command
            .args(["web", "--no-browser", "--port", &port.to_string()])
            .current_dir(&library)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("NAROU_RS_LEGACY_YAML", "1")
            .env("NAROU_RS_DISABLE_SELF_UPDATE", "1")
            .env("NAROU_RS_PROFILE", "local")
            .env("NAROU_RS_BIND", "127.0.0.1")
            .env("NAROU_RS_PORT", port.to_string())
            .env("NAROU_RS_WS_PORT", "0")
            .env("NAROU_RS_CACHE_DIR", &cache_dir)
            .env("NAROU_RS_CACHE_MAX_BYTES", "64MiB")
            .env("NAROU_RS_TMP_DIR", &tmp_dir)
            .env("NAROU_RS_LOG_LEVEL", "info")
            .env("NAROU_RS_DOWNLOAD_PARALLEL", "2")
            .env("NAROU_RS_CONVERT_PARALLEL", "1")
            .env("NAROU_RS_KEEP_TXT", "0")
            .env("NAROU_RS_SECTION_CACHE", "0")
            .env("NAROU_RS_MIRROR_FILES", "0")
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

#[test]
fn container_locks_env_overridden_settings_and_rejects_changes() {
    let server = Server::start();
    let view = server.get("/api/global_setting");
    let items = view["settings"].as_array().expect("settings array");
    let find = |name: &str| {
        items
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("{name} must be listed"))
    };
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
        ("convert.parallel", "NAROU_RS_CONVERT_PARALLEL"),
        ("convert.keep-txt", "NAROU_RS_KEEP_TXT"),
        ("convert.section-cache", "NAROU_RS_SECTION_CACHE"),
        ("sqlite.mirror-files", "NAROU_RS_MIRROR_FILES"),
    ] {
        let item = find(name);
        assert_eq!(item["ineffective"], true, "{name} must be disabled: {item}");
        assert_eq!(item["ineffective_label"], "コンテナでは変更不可");
        let note = item["ineffective_note"].as_str().unwrap_or_default();
        assert!(note.contains(env_name), "{name}: {note}");
    }
    let self_update = find("self-update.variant");
    assert_eq!(self_update["ineffective"], true);
    assert!(
        self_update["ineffective_note"]
            .as_str()
            .unwrap()
            .contains("自動アップデート")
    );
    for name in [
        "update.interval",
        "download.interval",
        "webui.theme",
        "over18",
    ] {
        let item = find(name);
        assert_ne!(item["ineffective"], true, "{name} must stay editable");
        assert!(
            item.get("ineffective_label").is_none(),
            "{name} must not be labelled"
        );
    }

    let rejected = server.post(
        "/api/global_setting",
        json!({"settings": {"server-port": 9999}}),
    );
    assert_eq!(rejected["success"], false, "{rejected}");
    let message = rejected["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("コンテナ環境では変更できません"),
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
    let interval = after_reject["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "update.interval")
        .unwrap();
    assert!(
        interval["value"].is_null(),
        "rejected save must not persist other values: {interval}"
    );

    let allowed = server.post(
        "/api/global_setting",
        json!({"settings": {"update.interval": 3.5}}),
    );
    assert_eq!(allowed["success"], true, "{allowed}");
    let after_save = server.get("/api/global_setting");
    let interval = after_save["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "update.interval")
        .unwrap();
    assert_eq!(interval["value"], 3.5, "{interval}");
}
