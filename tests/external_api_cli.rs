//! The external API's Bearer tokens and the stdIO MCP server.
//!
//! The CLI stores tokens in the library's `api_tokens` inventory (YAML mode)
//! or in `app_state` (SQLite mode), and the stdIO MCP server answers the
//! same JSON-RPC requests the HTTP endpoint does.
use std::path::Path;
use std::process::{Command, Output};

/// Run the CLI in `root`.
fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .current_dir(root)
        .env_remove("NAROU_RS_LEGACY_YAML")
        .env("USERPROFILE", root.join("home"))
        .env("HOME", root.join("home"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn library(sqlite: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join(".narou")).unwrap();
    if sqlite {
        std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
    }

    let created = run(root, &["api", "create", "テスト"]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let output = stdout(&created);
    assert!(output.contains("トークンを作成しました"), "{output}");
    assert!(output.contains("nrt_"), "{output}");
    // The token itself is shown once, at creation time.
    let token = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("トークン: "))
        .expect("the created token is printed")
        .to_string();

    let listed = stdout(&run(root, &["api", "list"]));
    assert!(listed.contains("テスト"), "{listed}");
    assert!(listed.contains("1 件"), "{listed}");
    // The list shows the fingerprint, not the token itself.
    assert!(!listed.contains(&token), "{listed}");

    let info = stdout(&run(root, &["api", "info"]));
    assert!(info.contains("/api/v1"), "{info}");
    assert!(info.contains("Bearer 認証"), "{info}");
    // v1 の出力は残したまま、v2 のジョブ API と MCP を案内する。
    for expected in [
        "GET  /api/v1/novels",
        "POST /api/v1/mcp",
        "/api/v2",
        "POST /api/v2/jobs",
        "GET  /api/v2/jobs/{id}",
        "POST /api/v2/mcp",
    ] {
        assert!(info.contains(expected), "{expected} is missing from api info:\n{info}");
    }

    // The stored value is the inventory entry (YAML mode) or app_state
    // (SQLite mode); both keep the token so it can be inspected later.
    if sqlite {
        let connection = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
        let stored: String = connection
            .query_row(
                "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='api_tokens'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(stored.contains(&token), "{stored}");
    } else {
        let stored = std::fs::read_to_string(root.join(".narou/api_tokens.yaml")).unwrap();
        assert!(stored.contains(&token), "{stored}");
    }

    // Deleting removes it from the list and from the store. The list prints
    // one indented line per token, and its first field is the id.
    let id = stdout(&run(root, &["api", "list"]))
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find(|field| field.len() > 16 && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .expect("the list shows the token id")
        .to_string();
    let deleted = run(root, &["api", "delete", &id]);
    assert!(
        deleted.status.success(),
        "stdout: {}\nstderr: {}",
        stdout(&deleted),
        String::from_utf8_lossy(&deleted.stderr)
    );
    assert!(stdout(&deleted).contains("削除しました"), "{}", stdout(&deleted));
    let listed = stdout(&run(root, &["api", "list"]));
    assert!(listed.contains("トークンはありません"), "{listed}");
}

#[test]
fn api_tokens_are_managed_in_yaml_mode() {
    library(false);
}

#[test]
fn api_tokens_are_managed_in_sqlite_mode() {
    library(true);
}

#[test]
fn deleting_hyphen_prefixed_token_ids_keeps_other_tokens() {
    use narou_rs::application::api_tokens::ApiToken;

    let ids = ["-AAAAAAAAAAAAAAAAAAAAA", "--AAAAAAAAAAAAAAAAAAAA", "kept"];
    for sqlite in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        if sqlite {
            std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
        }
        let tokens: Vec<_> = ids.iter().map(|id| ApiToken {
            id: (*id).to_string(),
            name: "fixture".to_string(),
            token: format!("nrt_fixture_{id}"),
            created_at: "2026-11-06 00:00:00 +0000".to_string(),
        }).collect();
        std::fs::write(
            root.join(".narou/api_tokens.yaml"),
            serde_yaml::to_string(&tokens).unwrap(),
        ).unwrap();

        for (index, id) in ids[..2].iter().enumerate() {
            let deleted = run(root, &["api", "delete", id]);
            assert!(
                deleted.status.success(),
                "sqlite={sqlite}, id={id}, stdout: {}\nstderr: {}",
                stdout(&deleted),
                String::from_utf8_lossy(&deleted.stderr),
            );
            let stored: String = if sqlite {
                let connection = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
                connection.query_row(
                    "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='api_tokens'",
                    [],
                    |row| row.get(0),
                ).unwrap()
            } else {
                std::fs::read_to_string(root.join(".narou/api_tokens.yaml")).unwrap()
            };
            let remaining: Vec<ApiToken> = serde_yaml::from_str(&stored).unwrap();
            assert_eq!(
                remaining.iter().map(|token| token.id.as_str()).collect::<Vec<_>>(),
                ids[index + 1..],
                "sqlite={sqlite}, deleted={id}",
            );
        }
    }
}

/// The stdIO MCP server answers the same JSON-RPC requests as the HTTP
/// endpoint, and reads the library directly.
#[test]
fn the_stdio_mcp_server_answers_tool_calls() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join(".narou")).unwrap();

    let request = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_novels","arguments":{"format":"json"}}}"#,
        "\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_narou_rs_mcp"))
        .current_dir(root)
        .env_remove("NAROU_RS_LEGACY_YAML")
        .env("USERPROFILE", root.join("home"))
        .env("HOME", root.join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(request.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8_lossy(&output.stdout).into_owned();
    let lines: Vec<&str> = responses.lines().filter(|line| !line.trim().is_empty()).collect();
    // The notification is answered with nothing.
    assert_eq!(lines.len(), 3, "{responses}");

    let initialize: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(initialize["result"]["serverInfo"]["name"], "narou.rs");

    let tools: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"list_novels"), "{names:?}");
    assert!(names.contains(&"get_novel_section"), "{names:?}");

    let call: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(call["result"]["isError"], false);
    assert!(call["result"]["content"][0]["text"].is_string());
}

/// Spawn the stdIO MCP server in `root` and return the responses for the
/// given newline-delimited JSON-RPC requests (one response object per line).
fn mcp_session(root: &Path, requests: &str) -> Vec<serde_json::Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_narou_rs_mcp"))
        .current_dir(root)
        .env_remove("NAROU_RS_LEGACY_YAML")
        .env("USERPROFILE", root.join("home"))
        .env("HOME", root.join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(requests.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The stdIO MCP server enqueues jobs into the persistent queue and a later
/// observer process can read the same job back (the v2 submit/poll model
/// works across processes while `narou web` is down).
#[test]
fn the_stdio_mcp_job_tools_share_the_persistent_queue() {
    for sqlite in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        if sqlite {
            std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
        }

        let first = mcp_session(root, concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"create_job","arguments":{"kind":"download","targets":["n123ab"]}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_job_status","arguments":{"job_id":"missing"}}}"#, "\n",
        ));
        let names: Vec<&str> = first[0]["result"]["tools"].as_array().unwrap()
            .iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"create_job"), "{names:?}");
        assert!(names.contains(&"get_job_status"), "{names:?}");

        let created = &first[1];
        assert_eq!(created["result"]["isError"], false, "{created}");
        let created_body: serde_json::Value = serde_json::from_str(
            created["result"]["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(created_body["jobs"][0]["status"], "queued", "{created_body}");
        assert_eq!(created_body["jobs"][0]["target"], "n123ab");
        let job_id = created_body["jobs"][0]["job_id"].as_str().unwrap().to_string();

        // Unknown jobs are tool errors, not JSON-RPC errors.
        assert!(first[2].get("error").is_none(), "{}", first[2]);
        assert_eq!(first[2]["result"]["isError"], true);

        // The job is in the persistent queue, and a second observer process
        // (started after the write) sees the same state.
        let stored = if sqlite {
            let db = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
            db.query_row("SELECT value_yaml FROM app_state WHERE scope='inv' AND key='queue'", [],
                |row| row.get::<_, String>(0)).unwrap()
        } else {
            std::fs::read_to_string(root.join(".narou/queue.yaml")).unwrap()
        };
        assert!(stored.contains(&job_id), "{stored}");

        let status_request = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"get_job_status","arguments":{{"job_id":"{}"}}}}}}"#,
            job_id,
        ) + "\n";
        let second = mcp_session(root, &status_request);
        let status = &second[0];
        assert_eq!(status["result"]["isError"], false, "{status}");
        let status_body: serde_json::Value = serde_json::from_str(
            status["result"]["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(status_body["target"], "n123ab");
        assert_eq!(status_body["kind"], "download");
        assert_eq!(status_body["status"], "pending", "{status_body}");
    }
}

struct WebServer(std::process::Child);

impl Drop for WebServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn v2_jobs_execute_and_persist_failure_in_both_backends() {
    use std::time::{Duration, Instant};
    for sqlite in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        std::fs::create_dir_all(root.join("home/.narousetting")).unwrap();
        std::fs::write(root.join("home/.narousetting/global_setting.yaml"),
            "server-ws-port: 0\nserver-bind: 127.0.0.1\n").unwrap();
        if sqlite { std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap(); }
        let created = run(root, &["api", "create", "v2 fixture"]);
        assert!(created.status.success(), "{}", stdout(&created));
        let token = stdout(&created).lines()
            .find_map(|line| line.trim().strip_prefix("トークン: ").map(str::to_string)).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut server = WebServer(Command::new(env!("CARGO_BIN_EXE_narou_rs"))
            .current_dir(root).env("USERPROFILE", root.join("home")).env("HOME", root.join("home"))
            .env_remove("NAROU_RS_LEGACY_YAML")
            .args(["web", "--no-browser", "--port", &port.to_string()])
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()).spawn().unwrap());
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(2)).build().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let ready = Instant::now() + Duration::from_secs(10);
        loop {
            if client.get(format!("{base}/api/v2")).bearer_auth(&token).send()
                .is_ok_and(|response| response.status().is_success()) { break; }
            assert!(server.0.try_wait().unwrap().is_none(), "web server exited");
            assert!(Instant::now() < ready, "web server did not become ready");
            std::thread::sleep(Duration::from_millis(25));
        }
        // An unsupported loopback source fails before any outbound fetch.
        let response = client.post(format!("{base}/api/v2/jobs")).bearer_auth(&token)
            .body(r#"{"kind":"download","targets":["http://127.0.0.1:1/novel"]}"#)
            .send().unwrap();
        assert!(response.status().is_success());
        let queued: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
        let id = queued["jobs"][0]["job_id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let failed = loop {
            let response = client.get(format!("{base}/api/v2/jobs/{id}")).bearer_auth(&token).send().unwrap();
            let status: serde_json::Value = serde_json::from_str(&response.text().unwrap()).unwrap();
            if status["status"] == "failed" { break status; }
            assert!(Instant::now() < deadline, "job did not fail: {status}");
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(!failed["error"].as_str().unwrap().is_empty(), "{failed}");
        assert_eq!(failed["attempts"], 1);
        assert!(failed["results"].as_array().is_none_or(|results| results.is_empty()));
        // Read the actual backing store, not an inactive database left over
        // from a previous storage mode.
        let stored = if sqlite {
            let db = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
            db.query_row("SELECT value_yaml FROM app_state WHERE scope='inv' AND key='queue'", [],
                |row| row.get::<_, String>(0)).unwrap()
        } else {
            std::fs::read_to_string(root.join(".narou/queue.yaml")).unwrap()
        };
        let stored: serde_yaml::Value = serde_yaml::from_str(&stored).unwrap();
        let bucket = failed["raw_status"].as_str().unwrap();
        let entry = stored[bucket].as_sequence().unwrap().iter()
            .find(|entry| entry["job"]["id"].as_str() == Some(id)).unwrap();
        assert_eq!(entry["legacy"]["meta"]["job_error_detail"].as_str(), failed["error"].as_str());
    }
}
