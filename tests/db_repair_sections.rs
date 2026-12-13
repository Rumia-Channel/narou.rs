//! End-to-end regression for `narou db repair-sections`.
//!
//! The fixture reproduces the importer failure shape seen in production: the
//! live canonical body is intact, while a same-generation misnamed duplicate
//! without illustration references makes the TOC generation check reject the
//! section. Repair must keep the resource-rich live copy, park the corrupt
//! duplicate, and make convert/export/import usable again.

use std::path::{Path, PathBuf};

fn run_cli(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("narou_rs must run");
    assert!(
        output.status.success(),
        "narou {} failed with {}\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn database_yaml() -> &'static str {
    r#"1:
  id: 1
  title: "修復作品"
  author: "作者"
  file_title: "修復作品"
  toc_url: "https://example.test/n000001/"
  sitename: "Example"
  novel_type: 1
  end: false
  last_update: "2026-01-02T00:00:00Z"
  general_firstup: "2026-01-01T00:00:00Z"
  general_lastup: "2026-01-02T00:00:00Z"
  tags: []
  is_narou: false
  ncode: "n000001"
  domain: "example.test"
  general_all_no: 1
  length: 100
"#
}

fn toc_yaml() -> &'static str {
    r#"---
title: 修復作品
author: 作者
toc_url: https://example.test/n000001/
story: ''
subtitles:
- index: '1'
  href: ''
  chapter: ''
  subchapter: ''
  subtitle: 第一話
  file_subtitle: 第一話
  subdate: 2026年 01月01日 00時00分
  download_time: 2026-01-02 00:00:00.000000000 +0000
  download_revision: 1
novel_type: 1
"#
}

fn section_yaml(
    file_subtitle: &str,
    download_time: Option<&str>,
    revision: u64,
    body: &str,
) -> String {
    let download_time = download_time
        .map(|time| format!("download_time: {time}\n"))
        .unwrap_or_default();
    let revision = if revision == 0 {
        String::new()
    } else {
        format!("download_revision: {revision}\n")
    };
    let body = body
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect::<String>();
    format!(
        "---\nindex: '1'\nhref: ''\nchapter: ''\nsubtitle: 第一話\nfile_subtitle: {file_subtitle}\nsubdate: 2026-01-01 00:00:00.000000000 +0000\n{download_time}{revision}element:\n  data_type: html\n  introduction: ''\n  postscript: ''\n  body: |-\n{body}"
    )
}

fn intact_body() -> &'static str {
    "<p>本文です。</p>\n<p>[pixivimage:11]</p>\n<p>[pixivimage:12]</p>\n<p>[pixivimage:13]</p>"
}

fn corrupt_body() -> &'static str {
    "<p>本文です。</p>"
}

/// Writes a YAML-backend library whose first section has three copies:
/// - the intact live canonical copy (newer revision format, old generation time);
/// - a cache duplicate without generation metadata;
/// - a close-generation misnamed corrupt copy with no illustration references.
fn prepare_library(root: &Path) -> PathBuf {
    let narou = root.join(".narou");
    std::fs::create_dir_all(&narou).unwrap();
    std::fs::write(narou.join("database.yaml"), database_yaml()).unwrap();

    let novel_dir = root.join("小説データ").join("Example").join("修復作品");
    let sections = novel_dir.join("本文");
    std::fs::create_dir_all(&sections).unwrap();
    std::fs::write(novel_dir.join("toc.yaml"), toc_yaml()).unwrap();
    std::fs::write(
        sections.join("1 第一話.yaml"),
        section_yaml(
            "第一話",
            Some("2026-01-01 00:00:00.000000000 +0000"),
            1,
            intact_body(),
        ),
    )
    .unwrap();
    std::fs::write(
        sections.join("1 別名.yaml"),
        section_yaml(
            "別名",
            Some("2026-01-02 00:00:01.000000000 +0000"),
            1,
            corrupt_body(),
        ),
    )
    .unwrap();
    let cache = sections.join("cache").join("2026.01.01@00.00.00");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        cache.join("1 第一話.yaml"),
        section_yaml("第一話", None, 0, intact_body()),
    )
    .unwrap();
    novel_dir
}

fn repair_backups(novel_dir: &Path) -> Vec<PathBuf> {
    let cache = novel_dir.join("本文").join("cache");
    let mut found = Vec::new();
    if !cache.exists() {
        return found;
    }
    for entry in std::fs::read_dir(cache).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().ends_with(".repair") {
            found.push(entry.path().join("1 別名.yaml"));
        }
    }
    found.sort();
    found
}

#[test]
fn repair_sections_applies_in_sqlite_mode() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let novel_dir = prepare_library(root);
    narou_rs::native::sqlite::state::write_mode(
        &root.join(".narou"),
        narou_rs::native::sqlite::state::StorageMode::Sqlite,
    )
    .unwrap();

    let dry_run = run_cli(root, &["db", "repair-sections", "1", "--dry-run"]);
    assert!(dry_run.contains("修復予定: 1 件"), "{dry_run}");
    let repaired = run_cli(root, &["db", "repair-sections", "1"]);
    assert!(repaired.contains("修復しました: 1 件"), "{repaired}");
    assert!(!novel_dir.join("本文").join("1 別名.yaml").exists());

    let converted = run_cli(root, &["convert", "1"]);
    assert!(
        converted.contains("変換処理完了: 1/1件が正常に変換されました"),
        "{converted}"
    );
    assert!(
        !converted.contains("section generation changed"),
        "{converted}"
    );
}

#[test]
fn repair_sections_restores_convert_export_and_import() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let novel_dir = prepare_library(root);
    let canonical = novel_dir.join("本文").join("1 第一話.yaml");
    let toc = novel_dir.join("toc.yaml");
    let canonical_before = std::fs::read(&canonical).unwrap();
    let toc_before = std::fs::read(&toc).unwrap();

    let damaged_archive = root.join("damaged-export.zip");
    let damaged_archive_arg = damaged_archive.to_string_lossy().into_owned();
    let damaged_export = run_cli(root, &["export", "1", "-o", &damaged_archive_arg]);
    assert!(
        damaged_export.contains("本文セクションの世代に不整合"),
        "export must point at repair before copying a damaged library: {damaged_export}"
    );
    assert!(
        damaged_export.contains("narou db repair-sections 1"),
        "{damaged_export}"
    );

    let dry_run = run_cli(root, &["db", "repair-sections", "1", "--dry-run"]);
    assert!(dry_run.contains("世代不一致"), "{dry_run}");
    assert!(dry_run.contains("修復予定: 1 件"), "{dry_run}");
    assert!(
        dry_run.contains("--dry-run のため変更していません"),
        "{dry_run}"
    );
    assert_eq!(std::fs::read(&canonical).unwrap(), canonical_before);
    assert_eq!(std::fs::read(&toc).unwrap(), toc_before);
    assert!(repair_backups(&novel_dir).is_empty());

    let repaired = run_cli(root, &["db", "repair-sections", "1"]);
    assert!(repaired.contains("修復しました: 1 件"), "{repaired}");
    assert!(!novel_dir.join("本文").join("1 別名.yaml").exists());
    let backups = repair_backups(&novel_dir);
    assert_eq!(backups.len(), 1, "the corrupt duplicate must be parked");
    assert!(
        !std::fs::read_to_string(&backups[0])
            .unwrap()
            .contains("[pixivimage:11]"),
        "the intact canonical copy must not be parked"
    );

    let tree = std::fs::read_dir(novel_dir.join("本文"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    assert!(
        canonical.exists(),
        "canonical missing after repair; 本文 contains: {tree}\n{repaired}"
    );
    let canonical_yaml: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&canonical).unwrap()).unwrap();
    assert_eq!(canonical_yaml["download_revision"].as_u64(), Some(1));
    assert!(
        canonical_yaml["download_time"]
            .as_str()
            .unwrap()
            .starts_with("2026-01-01 00:00:00")
    );
    let body = canonical_yaml["element"]["body"].as_str().unwrap();
    assert!(body.contains("[pixivimage:11]"), "{body}");

    let toc_yaml: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&toc).unwrap()).unwrap();
    let entry = &toc_yaml["subtitles"][0];
    assert_eq!(entry["file_subtitle"].as_str(), Some("第一話"));
    assert_eq!(entry["download_revision"].as_u64(), Some(1));
    assert_eq!(
        entry["download_time"].as_str(),
        canonical_yaml["download_time"].as_str()
    );

    // The generation guard that originally failed must now let conversion read
    // the section. Lite is enabled in this test build, so no external EPUB
    // converter or network access is needed.
    let converted = run_cli(root, &["convert", "1"]);
    assert!(
        converted.contains("変換処理完了: 1/1件が正常に変換されました"),
        "{converted}"
    );
    assert!(
        !converted.contains("section generation changed"),
        "{converted}"
    );

    let archive = root.join("repair-export.zip");
    let archive_arg = archive.to_string_lossy().into_owned();
    let exported = run_cli(root, &["export", "1", "-o", &archive_arg]);
    assert!(archive.exists(), "{exported}");
    assert!(
        !exported.contains("本文セクションの世代に不整合"),
        "a repaired library must not keep the export warning: {exported}"
    );

    let import_temp = tempfile::tempdir().unwrap();
    let import_root = import_temp.path();
    std::fs::create_dir_all(import_root.join(".narou")).unwrap();
    let imported = run_cli(import_root, &["import", &archive_arg]);
    assert!(!imported.trim().is_empty(), "import should report a result");
    let imported_convert = run_cli(import_root, &["convert", "修復作品"]);
    assert!(
        imported_convert.contains("変換処理完了: 1/1件が正常に変換されました"),
        "{imported_convert}"
    );
    assert!(
        !imported_convert.contains("section generation changed"),
        "{imported_convert}"
    );
}
