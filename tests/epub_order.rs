//! End-to-end EPUB episode ordering: CLI persistence, HTTP API, and the
//! generated EPUB sequence for regular novels and virtual books.
//!
//! Novel 1 carries three sections (markers アルファ/ベータ/ガンマ) and
//! novel 2 one (デルタ) so a virtual `vs_3` yields four episodes whose
//! source positions run 1..=4 in member registration order.

use std::path::Path;
use std::process::Command;

fn write_fixture(root: &Path) {
    std::fs::create_dir_all(root.join(".narou")).unwrap();
    let database = r#"1:
  id: 1
  title: "A その1"
  author: "Author"
  file_title: "[Author] A その1"
  toc_url: "https://mock.test/novel/a1/"
  sitename: "mock.test"
  novel_type: 1
  end: false
  last_update: "2026-01-02T00:00:00Z"
  general_lastup: "2026-01-01T00:00:00Z"
  general_all_no: 3
  length: 10
  tags: ["共通", "その1"]
2:
  id: 2
  title: "A その2"
  author: "Author"
  file_title: "[Author] A その2"
  toc_url: "https://mock.test/novel/a2/"
  sitename: "mock.test"
  novel_type: 1
  end: false
  last_update: "2026-01-02T00:00:00Z"
  general_lastup: "2026-03-04T00:00:00Z"
  general_all_no: 1
  length: 10
  tags: ["共通", "その2"]
"#;
    std::fs::write(root.join(".narou/database.yaml"), database).unwrap();

    write_sections(
        root,
        1,
        "A その1",
        &[
            ("アルファ", "第1話"),
            ("ベータ", "第2話"),
            ("ガンマ", "第3話"),
        ],
    );
    write_sections(root, 2, "A その2", &[("デルタ", "第1話")]);
}

/// (marker, subtitle) ごとに toc.yaml 側の字幕と本文セクションを書く。
fn write_sections(root: &Path, id: i64, title: &str, sections: &[(&str, &str)]) {
    let dir = root
        .join("小説データ")
        .join("mock.test")
        .join(format!("[Author] {title}"));
    std::fs::create_dir_all(dir.join("本文")).unwrap();
    let mut toc = format!(
        "title: \"{title}\"\nauthor: \"Author\"\ntoc_url: \"https://mock.test/novel/a{id}/\"\nsubtitles:\n"
    );
    for (position, (_, subtitle)) in sections.iter().enumerate() {
        let index = position + 1;
        toc.push_str(&format!(
            "- index: '{index}'\n  href: /novel/a{id}/{index}/\n  chapter: ''\n  subchapter: ''\n  subtitle: {subtitle}\n  file_subtitle: {subtitle}\n  subdate: '2026-01-01 00:00:00'\n  download_time: '2026-01-01 00:00:00 +0900'\n"
        ));
    }
    toc.push_str("novel_type: 1\n");
    std::fs::write(dir.join("toc.yaml"), toc).unwrap();
    for (position, (marker, subtitle)) in sections.iter().enumerate() {
        let index = position + 1;
        let section = format!(
            "index: '{index}'\nhref: /novel/a{id}/{index}/\nchapter: ''\nsubchapter: ''\nsubtitle: {subtitle}\nfile_subtitle: {subtitle}\nsubdate: '2026-01-01 00:00:00'\ndownload_time: '2026-01-01 00:00:00 +0900'\nelement:\n  data_type: text\n  introduction: ''\n  postscript: ''\n  body: '本文{marker}'\n"
        );
        std::fs::write(dir.join(format!("本文/{index} {subtitle}.yaml")), section).unwrap();
    }
}

/// 新しく取得した話を既存フィクスチャへ足す (新着の自動追記テスト用)。
fn add_section(root: &Path, id: i64, title: &str, position: usize, marker: &str, subtitle: &str) {
    let dir = root
        .join("小説データ")
        .join("mock.test")
        .join(format!("[Author] {title}"));
    let toc_path = dir.join("toc.yaml");
    let mut toc = std::fs::read_to_string(&toc_path).unwrap();
    toc = toc.replace(
        "novel_type: 1\n",
        &format!(
            "- index: '{position}'\n  href: /novel/a{id}/{position}/\n  chapter: ''\n  subchapter: ''\n  subtitle: {subtitle}\n  file_subtitle: {subtitle}\n  subdate: '2026-01-02 00:00:00'\n  download_time: '2026-01-02 00:00:00 +0900'\nnovel_type: 1\n"
        ),
    );
    std::fs::write(&toc_path, toc).unwrap();
    let section = format!(
        "index: '{position}'\nhref: /novel/a{id}/{position}/\nchapter: ''\nsubchapter: ''\nsubtitle: {subtitle}\nfile_subtitle: {subtitle}\nsubdate: '2026-01-02 00:00:00'\ndownload_time: '2026-01-02 00:00:00 +0900'\nelement:\n  data_type: text\n  introduction: ''\n  postscript: ''\n  body: '本文{marker}'\n"
    );
    std::fs::write(
        dir.join(format!("本文/{position} {subtitle}.yaml")),
        section,
    )
    .unwrap();
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
    command
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NAROU_RS_LEGACY_YAML", "1")
        .env("NAROU_RS_ASSET_BACKEND", "local")
        .env_remove("NAROU_RS_EPUB_ENGINE");
    command
}

fn run(root: &Path, args: &[&str]) -> std::process::Output {
    command(root).args(args).output().expect("run narou_rs")
}

/// `epub-order` 表示から「元 N」の並びだけを抜き出す。
fn displayed_positions(output: &std::process::Output) -> Vec<usize> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let start = line.find("[元 ")? + "[元 ".len();
            let end = line[start..].find(']')? + start;
            line[start..end].trim().parse::<usize>().ok()
        })
        .collect()
}

#[test]
fn cli_displays_reorders_persists_and_resets_epub_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);

    let shown = run(root, &["epub-order", "1"]);
    assert!(
        shown.status.success(),
        "display failed: {}{}",
        String::from_utf8_lossy(&shown.stdout),
        String::from_utf8_lossy(&shown.stderr)
    );
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(displayed_positions(&shown), vec![1, 2, 3], "{stdout}");
    assert!(stdout.contains("取得順"), "{stdout}");
    assert!(
        stdout.contains("第1話") && stdout.contains("第3話"),
        "{stdout}"
    );

    let reordered = run(root, &["epub-order", "1", "3,1,2"]);
    assert!(
        reordered.status.success(),
        "reorder failed: {}{}",
        String::from_utf8_lossy(&reordered.stdout),
        String::from_utf8_lossy(&reordered.stderr)
    );
    assert_eq!(displayed_positions(&reordered), vec![3, 1, 2]);

    // 別プロセスで再表示してもカスタム順が残っている (永続化)。
    let shown = run(root, &["epub-order", "1"]);
    assert!(shown.status.success());
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(displayed_positions(&shown), vec![3, 1, 2], "{stdout}");
    assert!(stdout.contains("カスタム"), "{stdout}");

    let reset = run(root, &["epub-order", "1", "--reset"]);
    assert!(
        reset.status.success(),
        "reset failed: {}{}",
        String::from_utf8_lossy(&reset.stdout),
        String::from_utf8_lossy(&reset.stderr)
    );
    let shown = run(root, &["epub-order", "1"]);
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(displayed_positions(&shown), vec![1, 2, 3], "{stdout}");
    assert!(stdout.contains("取得順"), "{stdout}");
}

#[test]
fn cli_rejects_invalid_order_and_unknown_target() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);

    for order in ["1,2", "4,1,2", "3,3,1", "x,y,z"] {
        let failed = run(root, &["epub-order", "1", order]);
        assert!(
            !failed.status.success(),
            "order {order} must fail: {}",
            String::from_utf8_lossy(&failed.stdout)
        );
    }
    let missing = run(root, &["epub-order", "99"]);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("見つかりません"),
        "unexpected error: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    // 拒否された後も既定順のまま。
    let shown = run(root, &["epub-order", "1"]);
    assert_eq!(displayed_positions(&shown), vec![1, 2, 3]);
}

#[test]
fn new_episodes_append_to_saved_custom_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);

    let reordered = run(root, &["epub-order", "1", "2,1,3"]);
    assert!(
        reordered.status.success(),
        "{}",
        String::from_utf8_lossy(&reordered.stderr)
    );

    add_section(root, 1, "A その1", 4, "デルト", "第4話");

    let shown = run(root, &["epub-order", "1"]);
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(
        displayed_positions(&shown),
        vec![2, 1, 3, 4],
        "a newly arrived episode must join the tail of the custom order: {stdout}"
    );
    assert!(stdout.contains("第4話"), "{stdout}");
}

#[test]
fn cli_reorders_virtual_novel_episodes_across_members() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);

    let added = run(
        root,
        &[
            "virtual",
            "add",
            "--title",
            "XXX",
            "--author",
            "Author",
            "--site",
            "mock.test",
            "1",
            "2",
        ],
    );
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    let shown = run(root, &["epub-order", "vs_3"]);
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(displayed_positions(&shown), vec![1, 2, 3, 4], "{stdout}");
    // メンバーが複数いるので出自の作品が併記される。
    assert!(
        stdout.contains("A その1") && stdout.contains("A その2"),
        "{stdout}"
    );

    // メンバー 2 の話 (元位置 4) を先頭へ。
    let reordered = run(root, &["epub-order", "vs_3", "4,1,2,3"]);
    assert!(
        reordered.status.success(),
        "virtual reorder failed: {}{}",
        String::from_utf8_lossy(&reordered.stdout),
        String::from_utf8_lossy(&reordered.stderr)
    );
    assert_eq!(displayed_positions(&reordered), vec![4, 1, 2, 3]);

    let shown = run(root, &["epub-order", "vs_3"]);
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert_eq!(displayed_positions(&shown), vec![4, 1, 2, 3], "{stdout}");
    assert!(stdout.contains("カスタム"), "{stdout}");
}

#[test]
fn http_epub_order_get_post_and_stale_conflict() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    let configured = run(root, &["setting", "server-ws-port=0"]);
    assert!(
        configured.status.success(),
        "{}",
        String::from_utf8_lossy(&configured.stderr)
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log_path = root.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let _server = Server(
        command(root)
            .args(["web", "--port", &port.to_string(), "--no-browser"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap(),
    );
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !client
        .get(&base)
        .send()
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            Instant::now() < deadline,
            "{}",
            std::fs::read_to_string(&log_path).unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let cookie = format!(
        "narou_ui_token={}",
        std::fs::read_to_string(root.join(".narou/ui_token"))
            .unwrap()
            .trim()
    );

    let response = client
        .get(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .send()
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let view: serde_json::Value = serde_json::from_slice(&response.bytes().unwrap()).unwrap();
    assert_eq!(view["id"], 1);
    assert_eq!(view["custom"], false);
    let positions: Vec<i64> = view["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|episode| episode["position"].as_i64().unwrap())
        .collect();
    assert_eq!(positions, vec![1, 2, 3], "{view}");
    let revision = view["revision"].as_str().unwrap().to_string();
    assert!(!revision.is_empty(), "{view}");

    let dates = || {
        let response = client.get(format!("{base}/api/read/v1/novels/1"))
            .header("Cookie", &cookie).send().unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let novel: serde_json::Value = serde_json::from_slice(&response.bytes().unwrap()).unwrap();
        let date = |key: &str| chrono::DateTime::parse_from_rfc3339(novel[key].as_str().unwrap()).unwrap();
        (date("general_lastup"), date("last_update"))
    };
    let before = dates();

    // UI トークン無しの GET は拒否される。
    let denied = client
        .get(format!("{base}/api/novels/1/epub_order"))
        .send()
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);

    let updated = client
        .post(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_vec(&serde_json::json!({"revision": revision, "order": [3, 1, 2]}))
                .unwrap(),
        )
        .send()
        .unwrap();
    assert_eq!(updated.status(), reqwest::StatusCode::OK);
    let view: serde_json::Value = serde_json::from_slice(&updated.bytes().unwrap()).unwrap();
    assert_eq!(view["custom"], true);
    let positions: Vec<i64> = view["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|episode| episode["position"].as_i64().unwrap())
        .collect();
    assert_eq!(positions, vec![3, 1, 2], "{view}");

    let changed = dates();
    assert_eq!(changed.0, before.0);
    assert!(changed.1 > before.1);

    // 更新済みのリビジョンはもう使えない (楽観排他 → 409)。
    let stale = client
        .post(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_vec(&serde_json::json!({"revision": revision, "order": [1, 2, 3]}))
                .unwrap(),
        )
        .send()
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);

    // 不正な順序は 400。
    let fresh = client
        .get(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .send()
        .unwrap();
    let fresh_view: serde_json::Value = serde_json::from_slice(&fresh.bytes().unwrap()).unwrap();
    let fresh_revision = fresh_view["revision"].as_str().unwrap().to_string();
    let invalid = client
        .post(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_vec(&serde_json::json!({"revision": fresh_revision, "order": [1, 2]}))
                .unwrap(),
        )
        .send()
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
    let unchanged = client.post(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie).header("Origin", &base).header("Content-Type", "application/json")
        .body(serde_json::json!({"revision": fresh_revision, "order": [3, 1, 2]}).to_string())
        .send().unwrap();
    assert_eq!(unchanged.status(), reqwest::StatusCode::OK);
    assert_eq!(dates(), changed);

    let reset = client
        .post(format!("{base}/api/novels/1/epub_order"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_vec(&serde_json::json!({"revision": fresh_revision, "reset": true}))
                .unwrap(),
        )
        .send()
        .unwrap();
    assert_eq!(reset.status(), reqwest::StatusCode::OK);
    let restored = dates();
    assert_eq!(restored.0, before.0);
    assert!(restored.1 > changed.1);
    let view: serde_json::Value = serde_json::from_slice(&reset.bytes().unwrap()).unwrap();
    assert_eq!(view["custom"], false);

    // サーバーが保存した順序を CLI からも見える (共有永続化)。
    let shown = run(root, &["epub-order", "1"]);
    assert_eq!(displayed_positions(&shown), vec![1, 2, 3]);
}

/// EPUB 内の本文 xhtml を書庫順に連結して、各マーカーの出現位置を返す。
#[cfg(feature = "lite")]
fn epub_marker_positions(path: &Path, markers: &[&str]) -> Vec<usize> {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut names: Vec<String> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for position in 0..archive.len() {
        let mut entry = archive.by_index(position).unwrap();
        let name = entry.name().unwrap().to_string();
        if name.ends_with(".xhtml") {
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            names.push(name);
            texts.push(text);
        }
    }
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by(|a, b| names[*a].cmp(&names[*b]));
    let text: String = order.iter().map(|&i| texts[i].as_str()).collect();
    markers
        .iter()
        .map(|marker| {
            text.find(marker)
                .unwrap_or_else(|| panic!("{marker} not found in {text}"))
        })
        .collect()
}

#[cfg(feature = "lite")]
#[test]
fn custom_order_and_reset_change_generated_epub() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "convert.epub-engine: lite\ndevice: epub\n",
    )
    .unwrap();

    let reordered = run(root, &["epub-order", "1", "3,1,2"]);
    assert!(
        reordered.status.success(),
        "{}",
        String::from_utf8_lossy(&reordered.stderr)
    );
    let converted = run(root, &["convert", "1"]);
    assert!(
        converted.status.success(),
        "convert failed: {}{}",
        String::from_utf8_lossy(&converted.stdout),
        String::from_utf8_lossy(&converted.stderr)
    );
    let epub = root.join("小説データ/mock.test/[Author] A その1/[Author] A その1.epub");
    let positions = epub_marker_positions(&epub, &["ガンマ", "アルファ", "ベータ"]);
    assert!(
        positions[0] < positions[1] && positions[1] < positions[2],
        "{positions:?}"
    );

    let reset = run(root, &["epub-order", "1", "--reset"]);
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    let converted = run(root, &["convert", "1"]);
    assert!(
        converted.status.success(),
        "{}",
        String::from_utf8_lossy(&converted.stderr)
    );
    let positions = epub_marker_positions(&epub, &["アルファ", "ベータ", "ガンマ"]);
    assert!(
        positions[0] < positions[1] && positions[1] < positions[2],
        "{positions:?}"
    );
}

#[cfg(feature = "lite")]
#[test]
fn virtual_epub_follows_custom_member_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "convert.epub-engine: lite\ndevice: epub\n",
    )
    .unwrap();
    let added = run(
        root,
        &[
            "virtual",
            "add",
            "--title",
            "XXX",
            "--author",
            "Author",
            "--site",
            "mock.test",
            "1",
            "2",
        ],
    );
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    // メンバー 1 の途中にメンバー 2 の話を挟む。
    let reordered = run(root, &["epub-order", "vs_3", "2,4,1,3"]);
    assert!(
        reordered.status.success(),
        "{}",
        String::from_utf8_lossy(&reordered.stderr)
    );
    let converted = run(root, &["convert", "vs_3"]);
    assert!(
        converted.status.success(),
        "convert failed: {}{}",
        String::from_utf8_lossy(&converted.stdout),
        String::from_utf8_lossy(&converted.stderr)
    );
    let epub = root.join("小説データ/mock.test/XXX/[Author] XXX.epub");
    let positions = epub_marker_positions(&epub, &["ベータ", "デルタ", "アルファ", "ガンマ"]);
    assert!(
        positions[0] < positions[1] && positions[1] < positions[2] && positions[2] < positions[3],
        "{positions:?}"
    );
}
