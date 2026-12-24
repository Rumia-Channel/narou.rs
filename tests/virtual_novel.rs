//! End-to-end virtual novel registration and combined conversion.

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
  ncode: "n1aaaaa"
  novel_type: 1
  end: false
  last_update: "2026-01-02T00:00:00Z"
  general_lastup: "2026-01-01T00:00:00Z"
  general_all_no: 0
  length: 10
  tags: ["共通", "その1"]
2:
  id: 2
  title: "A その2"
  author: "Author"
  file_title: "[Author] A その2"
  toc_url: "https://mock.test/novel/a2/"
  sitename: "mock.test"
  ncode: "n2aaaaa"
  novel_type: 1
  end: false
  last_update: "2026-01-02T00:00:00Z"
  general_lastup: "2026-03-04T00:00:00Z"
  general_all_no: 1
  length: 10
  tags: ["共通", "その2"]
"#;
    std::fs::write(root.join(".narou/database.yaml"), database).unwrap();

    for (number, body) in [(1, "BODY-1 本文"), (2, "BODY-2 本文")] {
        let dir = root
            .join("小説データ")
            .join("mock.test")
            .join(format!("[Author] A その{number}"));
        std::fs::create_dir_all(dir.join("本文")).unwrap();
        let toc = format!(
            "title: \"A その{number}\"\nauthor: \"Author\"\ntoc_url: \"https://mock.test/novel/a{number}/\"\nsubtitles:\n- index: '1'\n  href: /novel/a{number}/1/\n  chapter: ''\n  subchapter: ''\n  subtitle: 第{number}話\n  file_subtitle: 第{number}話\n  subdate: '2026-01-01 00:00:00'\n  download_time: '2026-01-01 00:00:00 +0900'\nnovel_type: 1\n"
        );
        std::fs::write(dir.join("toc.yaml"), toc).unwrap();
        // The first member represents an archive from narou.rb: only its TOC is stamped.
        let body_stamp = if number == 1 { "" } else { "download_time: '2026-01-01 00:00:00 +0900'\n" };
        let section = format!(
            "index: '1'\nhref: /novel/a{number}/1/\nchapter: ''\nsubchapter: ''\nsubtitle: 第{number}話\nfile_subtitle: 第{number}話\nsubdate: '2026-01-01 00:00:00'\n{body_stamp}element:\n  data_type: text\n  introduction: ''\n  postscript: ''\n  body: '{body}'\n"
        );
        std::fs::write(dir.join(format!("本文/1 第{number}話.yaml")), section).unwrap();
    }
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
    command.current_dir(root)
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

#[test]
fn updating_a_virtual_parent_preserves_records_and_succeeds_without_a_site() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    let added = run(root, &["virtual", "add", "--title", "Combined", "1", "2"]);
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    let path = root.join(".narou/database.yaml");
    let before: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for target in ["3", "vs_3"] {
        let updated = run(root, &["update", "--force", target]);
        assert!(updated.status.success(), "{}", String::from_utf8_lossy(&updated.stderr));
        let after: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after, before, "virtual update must not mutate the parent or members");
    }
}

#[test]
fn virtual_novel_registers_hides_members_and_combines_text_in_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);

    let added = run(
        root,
        &[
            "virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1",
            "2",
        ],
    );
    assert!(
        added.status.success(),
        "virtual add failed: {}{}",
        String::from_utf8_lossy(&added.stdout),
        String::from_utf8_lossy(&added.stderr)
    );
    assert!(String::from_utf8_lossy(&added.stdout).contains("vs_3"));

    // Member tags are merged (deduplicated) and the newest member update date
    // becomes the virtual novel's latest-update date.
    let database: serde_yaml::Value = serde_yaml::from_str(
        &std::fs::read_to_string(root.join(".narou/database.yaml")).unwrap(),
    )
    .unwrap();
    let virtual_record = database
        .as_mapping()
        .and_then(|mapping| {
            mapping
                .iter()
                .find(|(key, _)| key.as_i64() == Some(3))
                .map(|(_, value)| value)
        })
        .expect("virtual record 3");
    let tags: Vec<&str> = virtual_record["tags"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|tag| tag.as_str())
        .collect();
    assert_eq!(tags.iter().filter(|tag| **tag == "共通").count(), 1);
    assert!(tags.contains(&"vs_3"));
    assert!(tags.contains(&"その1") && tags.contains(&"その2"));
    assert!(
        virtual_record["general_lastup"]
            .as_str()
            .is_some_and(|date| date.contains("2026-03-04")),
        "virtual general_lastup must be the newest member date: {:?}",
        virtual_record["general_lastup"]
    );
    assert_eq!(
        virtual_record["general_all_no"].as_i64(),
        Some(2),
        "member section counts must be summed when general_all_no is unset"
    );

    // Member rows are hidden from the regular list while they belong to the
    // virtual novel; the virtual row itself is a normal row.
    let listed = run(root, &["list"]);
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.lines().any(|line| line.trim() == "3"),
        "virtual row must be listed: {listed}"
    );
    assert!(
        !listed.lines().any(|line| line.trim() == "1" || line.trim() == "2"),
        "member rows must be hidden: {listed}"
    );

    // The virtual novel is hideable through the shared hidden-tag mechanism.
    let hidden = run(root, &["hidden", "add", "--tag", "vs_3"]);
    assert!(hidden.status.success());
    let listed = String::from_utf8_lossy(&run(root, &["list"]).stdout).into_owned();
    assert!(!listed.lines().any(|line| line.trim() == "3"), "hidden virtual row leaked: {listed}");
    let shown = String::from_utf8_lossy(&run(root, &["list", "--show-hidden"]).stdout).into_owned();
    assert!(shown.lines().any(|line| line.trim() == "3"), "--show-hidden must show it: {shown}");

    let converted = run(root, &["convert", "vs_3", "--no-epub"]);
    assert!(
        converted.status.success(),
        "convert failed: {}{}",
        String::from_utf8_lossy(&converted.stdout),
        String::from_utf8_lossy(&converted.stderr)
    );
    let output = root
        .join("小説データ/mock.test/XXX/[Author] XXX.txt");
    let text = std::fs::read_to_string(&output)
        .unwrap_or_else(|error| panic!("missing {}: {error}", output.display()));
    let first = text.find("ＢＯＤＹ－一").expect("first body");
    let second = text.find("ＢＯＤＹ－二").expect("second body");
    assert!(first < second, "members must stay in registration order");
    assert!(text.contains("Ａ その１") && text.contains("Ａ その２"));
}

#[test]
fn virtual_conversion_uses_ncode_filename_when_enabled() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    let added = run(
        root,
        &[
            "virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1",
            "2",
        ],
    );
    assert!(added.status.success());
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "convert.filename-to-ncode: true\n",
    )
    .unwrap();

    let converted = run(root, &["convert", "vs_3", "--no-epub"]);
    assert!(
        converted.status.success(),
        "convert failed: {}{}",
        String::from_utf8_lossy(&converted.stdout),
        String::from_utf8_lossy(&converted.stderr)
    );
    let output = root
        .join("小説データ/mock.test/XXX/narou_rs_vs_3.txt");
    assert!(
        output.is_file(),
        "convert.filename-to-ncode のファイル名になっていない: {}",
        output.display()
    );
}

#[test]
fn external_api_list_finds_virtual_novel_by_member_ncode_in_both_storage_modes() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    for sqlite in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_fixture(root);
        std::fs::create_dir_all(root.join("home/.narousetting")).unwrap();
        std::fs::write(
            root.join("home/.narousetting/global_setting.yaml"),
            "server-ws-port: 0\nserver-bind: 127.0.0.1\n",
        ).unwrap();
        if sqlite {
            std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
        }
        let run_mode = |args: &[&str]| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
            command.current_dir(root)
                .env("HOME", root.join("home"))
                .env("USERPROFILE", root.join("home"))
                .env("NAROU_RS_ASSET_BACKEND", "local")
                .env_remove("NAROU_RS_EPUB_ENGINE")
                .env_remove("NAROU_RS_LEGACY_YAML");
            if !sqlite { command.env("NAROU_RS_LEGACY_YAML", "1"); }
            command.args(args).output().expect("run narou_rs")
        };
        let added = run_mode(&["virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1", "2"]);
        assert!(added.status.success(), "sqlite={sqlite}: {}{}", String::from_utf8_lossy(&added.stdout), String::from_utf8_lossy(&added.stderr));
        let configured = run_mode(&["setting", "external-api.require-token=false", "server-ws-port=0"]);
        assert!(configured.status.success(), "sqlite={sqlite}: {}", String::from_utf8_lossy(&configured.stderr));
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let log_path = root.join("server.log");
        let log = std::fs::File::create(&log_path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_narou_rs"));
        command.args(["web", "--port", &port.to_string(), "--no-browser"])
            .current_dir(root)
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("NAROU_RS_ASSET_BACKEND", "local")
            .env_remove("NAROU_RS_EPUB_ENGINE")
            .env_remove("NAROU_RS_LEGACY_YAML")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if !sqlite { command.env("NAROU_RS_LEGACY_YAML", "1"); }
        let _server = Server(command.spawn().unwrap());
        let client = reqwest::blocking::Client::builder().no_proxy().timeout(Duration::from_secs(30)).build().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !client.get(&base).send().is_ok_and(|response| response.status().is_success()) {
            assert!(Instant::now() < deadline, "sqlite={sqlite}: {}", std::fs::read_to_string(&log_path).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(50));
        }
        let list = |query: &str| -> serde_json::Value {
            let response = client.get(format!("{base}/api/v1/novels?{query}")).send().unwrap();
            assert!(response.status().is_success(), "sqlite={sqlite} {query}: {}", response.status());
            serde_json::from_str(&response.text().unwrap()).unwrap()
        };
        let grouped_all = list("limit=100");
        let ids: Vec<i64> = grouped_all["data"].as_array().unwrap().iter().map(|row| row["id"].as_i64().unwrap()).collect();
        assert!(ids.contains(&3), "sqlite={sqlite}: {grouped_all}");
        assert!(!ids.contains(&1) && !ids.contains(&2), "sqlite={sqlite}: {grouped_all}");
        for ncode in ["n1aaaaa", "N2AAAAA"] {
            let grouped = list(&format!("ncode={ncode}"));
            assert_eq!(grouped["records_filtered"], 1, "sqlite={sqlite} {ncode}: {grouped}");
            let rows = grouped["data"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "sqlite={sqlite} {ncode}: {grouped}");
            assert_eq!(rows[0]["id"], 3, "sqlite={sqlite} {ncode}: {grouped}");
            assert_eq!(rows[0]["title"], "XXX", "sqlite={sqlite} {ncode}: {grouped}");
            assert_eq!(rows[0]["ncode"], "vs_3", "sqlite={sqlite} {ncode}: {grouped}");
            assert_eq!(rows[0]["virtual_novel"]["members"].as_array().unwrap().len(), 2, "sqlite={sqlite} {ncode}: {grouped}");
        }
        let own = list("ncode=vs_3");
        assert_eq!(own["records_filtered"], 1, "sqlite={sqlite}: {own}");
        assert_eq!(own["data"][0]["id"], 3, "sqlite={sqlite}: {own}");
        let expanded = list("ncode=n1aaaaa&virtual=expand");
        assert_eq!(expanded["records_filtered"], 1, "sqlite={sqlite}: {expanded}");
        assert_eq!(expanded["data"][0]["id"], 1, "sqlite={sqlite}: {expanded}");
        assert_eq!(expanded["data"][0]["title"], "A その1", "sqlite={sqlite}: {expanded}");
        let excluded = list("ncode=n1aaaaa&virtual=exclude");
        assert_eq!(excluded["records_filtered"], 0, "sqlite={sqlite}: {excluded}");
        assert!(excluded["data"].as_array().unwrap().is_empty(), "sqlite={sqlite}: {excluded}");
        let missing = list("ncode=n9999zz");
        assert_eq!(missing["records_filtered"], 0, "sqlite={sqlite}: {missing}");
    }
}

#[cfg(feature = "lite")]
#[test]
fn combined_epub_preserves_each_members_images_and_virtual_settings() {
    use std::collections::BTreeSet;
    use std::io::Read;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "convert.epub-engine: lite\ndevice: epub\n",
    ).unwrap();
    let colors = [[240, 0, 0], [0, 0, 240]];
    for (number, color) in (1..=2).zip(colors) {
        let dir = root.join("小説データ/mock.test").join(format!("[Author] A その{number}"));
        std::fs::create_dir_all(dir.join("挿絵")).unwrap();
        image::RgbImage::from_pixel(64, 96, image::Rgb(color))
            .save(dir.join("挿絵/001.png")).unwrap();
        let section_path = dir.join(format!("本文/1 第{number}話.yaml"));
        let mut section: narou_rs::downloader::SectionFile =
            serde_yaml::from_str(&std::fs::read_to_string(&section_path).unwrap()).unwrap();
        section.element.body.push_str("\n［＃挿絵（挿絵/001.png）入る］\n");
        std::fs::write(section_path, serde_yaml::to_string(&section).unwrap()).unwrap();
    }
    let added = run(root, &[
        "virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1", "2",
    ]);
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    let combined_dir = root.join("小説データ/mock.test/XXX");
    std::fs::create_dir_all(&combined_dir).unwrap();
    std::fs::write(combined_dir.join("setting.ini"), "enable_yokogaki=true\n").unwrap();

    let converted = run(root, &["convert", "vs_3"]);
    assert!(converted.status.success(), "{}{}", String::from_utf8_lossy(&converted.stdout), String::from_utf8_lossy(&converted.stderr));
    let mut archive = zip::ZipArchive::new(std::fs::File::open(
        combined_dir.join("[Author] XXX.epub"),
    ).unwrap()).unwrap();
    let mut embedded_colors = BTreeSet::new();
    let mut package = String::new();
    let mut text = String::new();
    for position in 0..archive.len() {
        let mut entry = archive.by_index(position).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        let name = entry.name().unwrap();
        if name.starts_with("item/image/") {
            let pixels = image::load_from_memory(&bytes).unwrap().to_rgb8();
            embedded_colors.insert(pixels.get_pixel(0, 0).0);
        } else if name.ends_with(".opf") {
            package = String::from_utf8(bytes).unwrap();
        } else if name.ends_with(".xhtml") {
            text.push_str(&String::from_utf8(bytes).unwrap());
        }
    }
    assert_eq!(embedded_colors, BTreeSet::from(colors), "same-named images must retain both members' pixels");
    assert!(package.contains("page-progression-direction=\"ltr\""), "{package}");
    assert!(text.contains("ＢＯＤＹ－一") && text.contains("ＢＯＤＹ－二"), "{text}");
}

#[cfg(feature = "lite")]
#[test]
fn web_virtual_downloads_generate_epub_and_refresh_changed_members() {
    use std::io::{Cursor, Read};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn text(bytes: &[u8]) -> String {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut text = String::new();
        for position in 0..archive.len() {
            let mut entry = archive.by_index(position).unwrap();
            if entry.name().unwrap().ends_with(".xhtml") {
                entry.read_to_string(&mut text).unwrap();
            }
        }
        text
    }
    fn epub(response: reqwest::blocking::Response) -> Vec<u8> {
        let status = response.status();
        let bytes = response.bytes().unwrap();
        assert_eq!(status, reqwest::StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
        bytes.to_vec()
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    std::fs::write(root.join(".narou/local_setting.yaml"), "convert.epub-engine: lite\ndevice: epub\n").unwrap();
    let configured = run(root, &["setting", "external-api.require-token=false", "server-ws-port=0"]);
    assert!(configured.status.success(), "{}", String::from_utf8_lossy(&configured.stderr));
    let added = run(root, &["virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1", "2"]);
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let log_path = root.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let _server = Server(Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .args(["web", "--port", &port.to_string(), "--no-browser"])
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("NAROU_RS_LEGACY_YAML", "1")
        .env("NAROU_RS_ASSET_BACKEND", "local")
        .env_remove("NAROU_RS_EPUB_ENGINE")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn().unwrap());
    let client = reqwest::blocking::Client::builder().no_proxy().timeout(Duration::from_secs(30)).build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !client.get(&base).send().is_ok_and(|response| response.status().is_success()) {
        assert!(Instant::now() < deadline, "{}", std::fs::read_to_string(&log_path).unwrap());
        std::thread::sleep(Duration::from_millis(50));
    }
    let cookie = format!("narou_ui_token={}", std::fs::read_to_string(root.join(".narou/ui_token")).unwrap().trim());
    let first = epub(client.get(format!("{base}/novels/3/download")).header("Cookie", &cookie).send().unwrap());
    let first_text = text(&first);
    assert!(first_text.contains("ＢＯＤＹ－一") && first_text.contains("ＢＯＤＹ－二"), "{first_text}");
    let section_path = root.join("小説データ/mock.test/[Author] A その1/本文/1 第1話.yaml");
    let mut section: narou_rs::downloader::SectionFile =
        serde_yaml::from_str(&std::fs::read_to_string(&section_path).unwrap()).unwrap();
    section.element.body.push_str("\nUPDATED 本文\n");
    std::fs::write(section_path, serde_yaml::to_string(&section).unwrap()).unwrap();
    let updated = epub(client.get(format!("{base}/api/v1/novels/3/epub")).send().unwrap());
    assert!(text(&updated).contains("ＵＰＤＡＴＥＤ"), "a saved virtual EPUB must not conceal member changes");
    std::fs::remove_file(root.join("小説データ/mock.test/XXX/[Author] XXX.epub")).unwrap();
    let converted = client.post(format!("{base}/api/virtual_novels/3/convert"))
        .header("Cookie", &cookie).header("Origin", &base).send().unwrap();
    assert_eq!(converted.status(), reqwest::StatusCode::OK);
    let result: serde_json::Value = serde_json::from_slice(&converted.bytes().unwrap()).unwrap();
    assert_eq!(result["filename"], "[Author] XXX.epub");
    assert!(text(&std::fs::read(root.join("小説データ/mock.test/XXX/[Author] XXX.epub")).unwrap()).contains("ＵＰＤＡＴＥＤ"));
}

/// 既存のフィクスチャへ小説を 1 件足す (バーチャル小説のメンバー追加テスト用)。
fn add_fixture_novel(root: &Path, id: i64, title: &str, tag: &str, body: &str, lastup: &str) {
    let database_path = root.join(".narou/database.yaml");
    let mut database = std::fs::read_to_string(&database_path).unwrap();
    database.push_str(&format!(
        "{id}:\n  id: {id}\n  title: \"{title}\"\n  author: \"Author\"\n  file_title: \"[Author] {title}\"\n  toc_url: \"https://mock.test/novel/a{id}/\"\n  sitename: \"mock.test\"\n  novel_type: 1\n  end: false\n  last_update: \"2026-01-02T00:00:00Z\"\n  general_lastup: \"{lastup}\"\n  general_all_no: 0\n  length: 10\n  tags: [\"{tag}\"]\n"
    ));
    std::fs::write(&database_path, database).unwrap();

    let dir = root
        .join("小説データ")
        .join("mock.test")
        .join(format!("[Author] {title}"));
    std::fs::create_dir_all(dir.join("本文")).unwrap();
    let toc = format!(
        "title: \"{title}\"\nauthor: \"Author\"\ntoc_url: \"https://mock.test/novel/a{id}/\"\nsubtitles:\n- index: '1'\n  href: /novel/a{id}/1/\n  chapter: ''\n  subchapter: ''\n  subtitle: 第1話\n  file_subtitle: 第1話\n  subdate: '2026-01-01 00:00:00'\n  download_time: '2026-01-01 00:00:00 +0900'\nnovel_type: 1\n"
    );
    std::fs::write(dir.join("toc.yaml"), toc).unwrap();
    let section = format!(
        "index: '1'\nhref: /novel/a{id}/1/\nchapter: ''\nsubchapter: ''\nsubtitle: 第1話\nfile_subtitle: 第1話\nsubdate: '2026-01-01 00:00:00'\ndownload_time: '2026-01-01 00:00:00 +0900'\nelement:\n  data_type: text\n  introduction: ''\n  postscript: ''\n  body: '{body}'\n"
    );
    std::fs::write(dir.join("本文/1 第1話.yaml"), section).unwrap();
}

#[test]
fn appending_members_extends_the_virtual_novel_and_refreshes_its_record() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    add_fixture_novel(root, 3, "A その3", "その3", "BODY-3 本文", "2026-04-05T00:00:00Z");

    let added = run(
        root,
        &[
            "virtual", "add", "--title", "XXX", "--author", "Author", "--site", "mock.test", "1",
            "2",
        ],
    );
    assert!(
        added.status.success(),
        "virtual add failed: {}{}",
        String::from_utf8_lossy(&added.stdout),
        String::from_utf8_lossy(&added.stderr)
    );
    assert!(
        String::from_utf8_lossy(&added.stdout).contains("vs_4"),
        "the virtual novel must take the next free id"
    );

    // 既にこのバーチャル小説のメンバーの作品は追加できない (構成も変わらない)。
    let duplicated = run(root, &["virtual", "append", "vs_4", "1"]);
    assert!(
        !duplicated.status.success(),
        "a member of the same virtual novel must be rejected"
    );
    assert!(
        String::from_utf8_lossy(&duplicated.stderr).contains("既にバーチャル小説"),
        "unexpected error: {}",
        String::from_utf8_lossy(&duplicated.stderr)
    );

    let appended = run(root, &["virtual", "append", "vs_4", "3"]);
    assert!(
        appended.status.success(),
        "virtual append failed: {}{}",
        String::from_utf8_lossy(&appended.stdout),
        String::from_utf8_lossy(&appended.stderr)
    );

    let listed = String::from_utf8_lossy(&run(root, &["virtual", "list"]).stdout).into_owned();
    let first = listed.find("ID:1").expect("member 1");
    let second = listed.find("ID:2").expect("member 2");
    let third = listed.find("ID:3").expect("member 3");
    assert!(
        first < second && second < third,
        "appended members must stay at the end: {listed}"
    );

    let database: serde_yaml::Value = serde_yaml::from_str(
        &std::fs::read_to_string(root.join(".narou/database.yaml")).unwrap(),
    )
    .unwrap();
    let virtual_record = database
        .as_mapping()
        .and_then(|mapping| {
            mapping
                .iter()
                .find(|(key, _)| key.as_i64() == Some(4))
                .map(|(_, value)| value)
        })
        .expect("virtual record 4");
    let tags: Vec<&str> = virtual_record["tags"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|tag| tag.as_str())
        .collect();
    assert!(
        tags.contains(&"その3"),
        "appended member tags must be merged: {tags:?}"
    );
    assert!(tags.contains(&"vs_4"));
    assert_eq!(
        virtual_record["general_all_no"].as_i64(),
        Some(3),
        "episode counts must be summed after appending"
    );
    assert!(
        virtual_record["general_lastup"]
            .as_str()
            .is_some_and(|date| date.contains("2026-04-05")),
        "the newest member date must be used: {:?}",
        virtual_record["general_lastup"]
    );

    // 追加したメンバーは通常の一覧から隠れる。
    let listed = String::from_utf8_lossy(&run(root, &["list"]).stdout).into_owned();
    assert!(
        !listed.lines().any(|line| line.trim() == "3"),
        "an appended member must be hidden from the list: {listed}"
    );

    // 結合 EPUB は登録順の末尾へ追加される。
    let converted = run(root, &["convert", "vs_4", "--no-epub"]);
    assert!(
        converted.status.success(),
        "convert failed: {}{}",
        String::from_utf8_lossy(&converted.stdout),
        String::from_utf8_lossy(&converted.stderr)
    );
    let output = root.join("小説データ/mock.test/XXX/[Author] XXX.txt");
    let text = std::fs::read_to_string(&output)
        .unwrap_or_else(|error| panic!("missing {}: {error}", output.display()));
    let second_body = text.find("ＢＯＤＹ－二").expect("second body");
    let third_body = text.find("ＢＯＤＹ－三").expect("third body");
    assert!(second_body < third_body, "the appended member must be last");
}

#[test]
fn failed_sqlite_virtual_removal_preserves_membership_and_parent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write_fixture(root);
    std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
    let added = command(root).env_remove("NAROU_RS_LEGACY_YAML")
        .args(["virtual", "add", "--title", "Atomic", "1"]).output().unwrap();
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    let connection = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
    let before: String = connection.query_row(
        "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='virtual_novel_members'",
        [], |row| row.get(0),
    ).unwrap();
    connection.execute_batch(
        "CREATE TRIGGER fail_virtual_remove BEFORE DELETE ON novels WHEN OLD.id=3 BEGIN SELECT RAISE(ABORT,'virtual deletion fixture'); END;"
    ).unwrap();
    let removed = command(root).env_remove("NAROU_RS_LEGACY_YAML")
        .args(["virtual", "remove", "vs_3"]).output().unwrap();
    assert!(!removed.status.success());
    let after: String = connection.query_row(
        "SELECT value_yaml FROM app_state WHERE scope='inv' AND key='virtual_novel_members'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(after, before, "a failed removal must not detach the surviving parent");
    let ids: Vec<i64> = connection.prepare("SELECT id FROM novels ORDER BY id").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(ids, [1, 2, 3]);
}

#[test]
fn corrupt_membership_is_not_reported_as_an_empty_library() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path());
    std::fs::write(temp.path().join(".narou/virtual_novel_members.yaml"), "3: [1,").unwrap();
    let listed = run(temp.path(), &["virtual", "list"]);
    assert!(!listed.status.success(), "corrupt membership must be reported, not silently hidden");
}

fn write_legacy_zero_virtual(root: &Path) -> std::path::PathBuf {
    use sha2::Digest;
    write_fixture(root);
    let database_path = root.join(".narou/database.yaml");
    let mut records: std::collections::BTreeMap<i64, narou_rs::db::NovelRecord> =
        serde_yaml::from_str(&std::fs::read_to_string(&database_path).unwrap()).unwrap();
    let mut parent = records[&1].clone();
    parent.id = 0;
    parent.title = "Portable parent".into();
    parent.file_title = "Portable parent".into();
    parent.ncode = Some("vs_0".into());
    parent.toc_url = "https://narou.rs/virtual/vs_0".into();
    parent.tags = vec!["vs_0".into(), "user-tag".into()];
    let keys = narou_rs::platform::NovelObjectKeys::new(&parent.sitename, &parent.file_title, parent.use_subdirectory).unwrap();
    let prefix = keys.prefix().as_ref();
    let gate_path = root.join("小説データ/.objects/.narou-transfer/.gate")
        .join(hex::encode(sha2::Sha256::digest(prefix.as_bytes())));
    std::fs::create_dir_all(gate_path.parent().unwrap()).unwrap();
    std::fs::write(&gate_path, serde_json::to_vec(&serde_json::json!({
        "prefix": prefix, "origin_url_fold": parent.toc_url,
        "epoch": 0, "owner": null, "updated_at": 0, "readers": {}, "content_revision": 0,
    })).unwrap()).unwrap();
    records.insert(0, parent);
    std::fs::write(database_path, serde_yaml::to_string(&records).unwrap()).unwrap();
    std::fs::write(root.join(".narou/virtual_novel_members.yaml"), "0: [1, 2]\n").unwrap();
    gate_path
}

#[test]
fn legacy_zero_virtual_export_rebinds_origin_and_converges_across_processes() {
    for sqlite in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let gate_path = write_legacy_zero_virtual(root);
        if sqlite { std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap(); }
        let export = |name: &str| {
            let mut process = command(root);
            if sqlite { process.env_remove("NAROU_RS_LEGACY_YAML"); }
            process.args(["export", "vs_0", "-o", name]).output().unwrap()
        };
        let first = export("first.zip");
        assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
        let stored = || -> String {
            if sqlite {
                rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap()
                    .query_row("SELECT toc_url FROM novels WHERE id=0", [], |row| row.get(0)).unwrap()
            } else {
                let records: std::collections::BTreeMap<i64, narou_rs::db::NovelRecord> =
                    serde_yaml::from_str(&std::fs::read_to_string(root.join(".narou/database.yaml")).unwrap()).unwrap();
                records[&0].toc_url.clone()
            }
        };
        let portable = stored();
        assert!(narou_rs::virtual_novel::is_portable_toc_url(&portable));
        let second = export("second.zip");
        assert!(second.status.success(), "{}", String::from_utf8_lossy(&second.stderr));
        assert_eq!(stored(), portable);
        let gate: serde_json::Value = serde_json::from_slice(&std::fs::read(&gate_path).unwrap()).unwrap();
        if sqlite {
            assert_eq!(gate["migrated"], true);
            assert_eq!(gate["origin_url_fold"].as_str(), Some("https://narou.rs/virtual/vs_0"));
        } else {
            assert_eq!(gate["origin_url_fold"].as_str(), Some(portable.as_str()));
        }
        if sqlite {
            let origin: String = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap()
                .query_row("SELECT origin_url_fold FROM novel_access_gates WHERE prefix=?1", [gate["prefix"].as_str().unwrap()], |row| row.get(0)).unwrap();
            assert_eq!(origin, portable);
        }
        let mut remove = command(root);
        if sqlite { remove.env_remove("NAROU_RS_LEGACY_YAML"); }
        let removed = remove.args(["virtual", "remove", "vs_0"]).output().unwrap();
        assert!(removed.status.success(), "{}", String::from_utf8_lossy(&removed.stderr));
        let memberships = if sqlite {
            let connection = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
            let (origin, epoch): (String, i64) = connection.query_row(
                "SELECT origin_url_fold,epoch FROM novel_access_gates WHERE prefix=?1",
                [gate["prefix"].as_str().unwrap()], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(origin, portable);
            assert!(epoch > 0);
            let ids: Vec<i64> = connection.prepare("SELECT id FROM novels ORDER BY id").unwrap()
                .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
            assert_eq!(ids, [1, 2]);
            connection.query_row("SELECT value_yaml FROM app_state WHERE scope='inv' AND key='virtual_novel_members'", [], |row| row.get::<_, String>(0)).unwrap()
        } else {
            let retained: serde_json::Value = serde_json::from_slice(&std::fs::read(&gate_path).unwrap()).unwrap();
            assert_eq!(retained["origin_url_fold"].as_str(), Some(portable.as_str()));
            assert!(retained["epoch"].as_u64().unwrap() > 0);
            let records: std::collections::BTreeMap<i64, narou_rs::db::NovelRecord> =
                serde_yaml::from_str(&std::fs::read_to_string(root.join(".narou/database.yaml")).unwrap()).unwrap();
            assert_eq!(records.keys().copied().collect::<Vec<_>>(), [1, 2]);
            std::fs::read_to_string(root.join(".narou/virtual_novel_members.yaml")).unwrap()
        };
        let memberships: narou_rs::virtual_novel::VirtualNovelMembers = serde_yaml::from_str(&memberships).unwrap();
        assert!(memberships.get(0).is_none());
    }
}
