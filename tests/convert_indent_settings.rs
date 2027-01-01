//! issue #42: `enable_half_indent_bracket` が端末設定・`default.*` /
//! `force.*` / `setting.ini` のどこから設定しても効くことを、実際の
//! `narou convert` で固定する。
//!
//! 以前は変換時に `device` 設定から `enable_half_indent_bracket` を
//! 上書きしていたため、`device=epub` の環境ではどの設定スコープでも
//! 二分アキが付かなかった。加えて、`setting.ini` の有無を「値が
//! オリジナル設定と同じか」で判定していたため、オリジナル設定と同じ
//! true を明示した場合だけ `default.*` に負けていた。

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .args(args)
        .current_dir(root)
        .env("USERPROFILE", root.join("home"))
        .env("HOME", root.join("home"))
        .env("TMP", root.join("tmp"))
        .env("TEMP", root.join("tmp"))
        .env("NAROU_RS_LEGACY_YAML", "1")
        .env_remove("NAROU_ENV")
        .env_remove("NAROU_RS_WEB_DEVICE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn library() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for relative in [".narou", "home", "tmp"] {
        std::fs::create_dir_all(temp.path().join(relative)).unwrap();
    }
    temp
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const SAMPLE_TEXT: &str = "「かぎ括弧の行です」\n（丸括弧の行です）\n普通の行です\n";

/// `device=epub` でも `default.enable_half_indent_bracket: true` が効くこと。
/// 変換時に端末由来の既定値で上書きされなくなったことを固定する。
#[test]
fn text_conversion_honors_default_half_indent_with_device_configured() {
    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\ndefault.enable_half_indent_bracket: true\n",
    )
    .unwrap();
    std::fs::write(root.join("sample.txt"), SAMPLE_TEXT).unwrap();

    let output = run(
        root,
        &[
            "convert",
            "sample.txt",
            "--no-epub",
            "--no-open",
            "-o",
            "out.txt",
        ],
    );
    assert_success(&output, "convert sample.txt");
    let text = std::fs::read_to_string(root.join("out.txt")).unwrap();
    assert!(
        text.contains("［＃二分アキ］「かぎ括弧の行です」"),
        "default.enable_half_indent_bracket=true が端末設定に負けている:\n{text}"
    );
    assert!(
        text.contains("［＃二分アキ］（丸括弧の行です）"),
        "全角丸括弧に二分アキが付いていない:\n{text}"
    );
}

const DATABASE_YAML: &str = "1:\n  id: 1\n  title: テスト作品\n  author: テスト作者\n  file_title: \"[テスト作者] テスト作品\"\n  toc_url: https://mock.test/novel/n1234ab/\n  sitename: mock.test\n  novel_type: 1\n  end: false\n  last_update: '2026-01-02T00:00:00Z'\n  general_all_no: 1\n  length: 40\n";
const TOC_YAML: &str = "title: テスト作品\nauthor: テスト作者\ntoc_url: https://mock.test/novel/n1234ab/\nsubtitles:\n- index: '1'\n  href: /novel/n1234ab/1/\n  chapter: ''\n  subchapter: ''\n  subtitle: 第一話\n  file_subtitle: 第一話\n  subdate: '2026-01-01 00:00:00'\nnovel_type: 1\n";
const SECTION_YAML: &str = "index: '1'\nhref: /novel/n1234ab/1/\nchapter: ''\nsubchapter: ''\nsubtitle: 第一話\nfile_subtitle: 第一話\nsubdate: '2026-01-01 00:00:00'\ndownload_time: '2026-01-01 00:00:00 +0900'\nelement:\n  data_type: text\n  introduction: ''\n  postscript: ''\n  body: |\n    「かぎ括弧の行です」\n    普通の行です\n";

fn write_managed_novel(root: &Path) -> std::path::PathBuf {
    std::fs::write(root.join(".narou/database.yaml"), DATABASE_YAML).unwrap();
    let novel = root.join("小説データ/mock.test/[テスト作者] テスト作品");
    std::fs::create_dir_all(novel.join("本文")).unwrap();
    std::fs::write(novel.join("toc.yaml"), TOC_YAML).unwrap();
    std::fs::write(novel.join("本文/1 第一話.yaml"), SECTION_YAML).unwrap();
    novel
}

/// issue #81: 通常版 (非 GPL) で組み込み EPUB エンジンを指定したとき、
/// ファイル不足だけを示す曖昧なエラーではなく GPL 版への案内を返す。
#[cfg(not(feature = "lite"))]
#[test]
fn standard_build_lite_engine_reports_gpl_upgrade_guidance() {
    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    write_managed_novel(root);

    let output = run(root, &["convert", "1", "--no-open"]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("EPUB の組み込みエンジン (AozoraEpub3_Lite) はこのビルドに含まれていません"),
        "{combined}"
    );
    assert!(combined.contains("GPL 版"), "{combined}");
    assert!(combined.contains("self-update.variant=gpl"), "{combined}");
    assert!(combined.contains("convert.epub-engine=external"), "{combined}");
}

/// issue #42 (追記): グローバル設定に `aozoraepub3dir` があり、ローカル設定で
/// `convert.epub-engine: lite` を指定した場合は、ローカルの lite を優先する。
///
/// 以前は `convert.epub-engine` をグローバルからしか読んでいなかったため、
/// 外部 AozoraEpub3 の場所が設定されていると lite 指定が無視されていた。
#[cfg(feature = "lite")]
#[test]
fn local_lite_engine_wins_over_global_aozora_install() {
    let temp = library();
    let root = temp.path();
    std::fs::create_dir_all(root.join("home/.narousetting")).unwrap();
    let aozora = root.join("AozoraEpub3");
    std::fs::create_dir_all(&aozora).unwrap();
    std::fs::write(aozora.join("AozoraEpub3.jar"), b"not a jar").unwrap();
    std::fs::write(
        root.join("home/.narousetting/global_setting.yaml"),
        format!(
            "aozoraepub3dir: {}\nconvert.epub-engine: external\n",
            aozora.display()
        ),
    )
    .unwrap();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);

    let output = run(root, &["convert", "1", "--no-open"]);
    assert_success(&output, "convert 1 (local lite)");
    assert!(
        std::fs::read_dir(&novel)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "epub")),
        "ローカルの convert.epub-engine: lite が外部設定に負けている"
    );
}

/// 対象がテキストファイル扱いに落ちず、小説として分類・解決されて変換まで
/// 完了したことを確認する。issue #66 の失敗はこの手前 (分類の `metadata`) で
/// 起きていた: os error 123 がそのままエラー表示され、変換処理に入らずに
/// 終わっていた。
fn assert_converted_as_novel(output: &Output, target: &str, novel: &Path, output_name: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains("os error") && !stderr.contains("os error"),
        "対象の分類で IO エラーが表示された:\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        !stdout.contains(&format!("{target} は存在しません")),
        "対象が小説として解決されていない:\nstdout: {stdout}"
    );
    assert_success(output, &format!("convert {target}"));
    let text = std::fs::read_to_string(novel.join(output_name))
        .unwrap_or_else(|error| panic!("{target} が小説として変換されていない: {error}\nstdout: {stdout}"));
    assert!(text.contains("普通の行です"), "{text}");
}

/// 実在するサイト定義 (`ncode.syosetu.com`) の URL で登録された作品を作る。
/// URL は `ncode.syosetu.com.yaml` の `url:` で `toc_url` に解決される。
fn write_syosetu_novel(root: &Path) -> std::path::PathBuf {
    let toc_url = "https://ncode.syosetu.com/n1234ab/";
    std::fs::write(
        root.join(".narou/database.yaml"),
        DATABASE_YAML.replace("https://mock.test/novel/n1234ab/", toc_url)
            .replace("sitename: mock.test", "sitename: ncode.syosetu.com"),
    )
    .unwrap();
    let novel = root.join("小説データ/ncode.syosetu.com/[テスト作者] テスト作品");
    std::fs::create_dir_all(novel.join("本文")).unwrap();
    std::fs::write(novel.join("toc.yaml"), TOC_YAML.replace("mock.test", "ncode.syosetu.com")).unwrap();
    std::fs::write(novel.join("本文/1 第一話.yaml"), SECTION_YAML).unwrap();
    novel
}

/// issue #66: 実在するサイト定義 (`ncode.syosetu.com`) の URL を対象にした
/// `narou convert` が、ファイルシステムへの問い合わせで失敗せず小説として
/// 変換できること。以前は `std::fs::metadata("https://...")` が Windows で
/// os error 123 (`ERROR_INVALID_NAME`) を返し、変換前にエラー表示されていた。
#[test]
fn url_target_is_converted_as_a_novel_not_a_file() {
    let temp = library();
    let root = temp.path();
    let novel = write_syosetu_novel(root);

    let target = "https://ncode.syosetu.com/n1234ab/";
    let output = run(root, &["convert", target, "--no-epub", "--no-open", "-o", "url.txt"]);
    assert_converted_as_novel(&output, target, &novel, "url.txt");
}

/// issue #66: Windows のファイル名として不正な文字 (`?`, `:`) を含む作品名を
/// 対象にしても、os error 123 で打ち切られず、作品名として解決されて変換できること。
/// `narou.rb` も `narou convert` で作品名 (database の `title`) を解決する。
/// Windows 以外ではこのエラー自体が起きないため skip。
#[cfg(windows)]
#[test]
fn windows_invalid_filename_target_is_converted_as_a_novel() {
    assert_eq!(
        std::fs::metadata("テスト?副題").unwrap_err().raw_os_error(),
        Some(123),
        "前提: Windows では `?` を含む名前で os error 123 が返る"
    );
    for (title, output_name) in [("テスト?副題", "title-q.txt"), ("テスト: 副題", "title-colon.txt")] {
        let temp = library();
        let root = temp.path();
        let novel = write_managed_novel(root);
        std::fs::write(
            root.join(".narou/database.yaml"),
            DATABASE_YAML.replace("title: テスト作品", &format!("title: '{title}'")),
        )
        .unwrap();

        let output = run(root, &["convert", title, "--no-epub", "--no-open", "-o", output_name]);
        assert_converted_as_novel(&output, title, &novel, output_name);
    }
}

/// 小説の `setting.ini` にオリジナル設定と同じ値 (`true`) を書いた場合も、
/// `default.enable_half_indent_bracket: false` より優先されること。
#[test]
fn per_novel_setting_ini_overrides_default_scope_for_half_indent() {
    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\ndefault.enable_half_indent_bracket: false\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);
    std::fs::write(
        novel.join("setting.ini"),
        "enable_half_indent_bracket = true\n",
    )
    .unwrap();

    let output = run(
        root,
        &["convert", "1", "--no-epub", "--no-open", "-o", "out.txt"],
    );
    assert_success(&output, "convert 1");
    let text = std::fs::read_to_string(novel.join("out.txt")).unwrap();
    assert!(
        text.contains("［＃二分アキ］「かぎ括弧の行です」"),
        "setting.ini の enable_half_indent_bracket=true が default.* に負けている:\n{text}"
    );

    // setting.ini の項目を外すと default.* = false が使われる。
    std::fs::write(novel.join("setting.ini"), "").unwrap();
    let output = run(
        root,
        &["convert", "1", "--no-epub", "--no-open", "-o", "out.txt"],
    );
    assert_success(&output, "convert 1 (without setting.ini)");
    let text = std::fs::read_to_string(novel.join("out.txt")).unwrap();
    assert!(
        !text.contains("［＃二分アキ］"),
        "default.enable_half_indent_bracket=false が効いていない:\n{text}"
    );
}

/// issue #42: 組み込み EPUB エンジン (GPL 版) でも narou カスタム CSS
/// (`.vrtl .half_em_space`) が EPUB に入り、二分アキが実際に描画されること。
///
/// CSS を同梱しないと `<span class="half_em_space"></span>` は空要素のままで
/// 見た目に何も起きないため、テキストに注記があるだけでは不十分。
#[cfg(feature = "lite")]
#[test]
fn lite_epub_includes_half_indent_css_and_markup() {
    use std::io::Read;

    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\ndefault.enable_half_indent_bracket: true\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);

    let output = run(root, &["convert", "1", "--no-open"]);
    assert_success(&output, "convert 1 (epub)");

    let epub_path = std::fs::read_dir(&novel)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "epub"))
        .expect("EPUB output");
    let file = std::fs::File::open(&epub_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut css = String::new();
    let mut xhtml = String::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let name = entry.name().unwrap().to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        if name.ends_with("style/vertical_font.css") {
            css = String::from_utf8(bytes).unwrap();
        } else if name.ends_with(".xhtml") {
            let text = String::from_utf8(bytes).unwrap();
            if text.contains("かぎ括弧") {
                xhtml = text;
            }
        }
    }

    assert!(
        css.contains(".vrtl .half_em_space"),
        "EPUB に二分アキの CSS が同梱されていない:\n{css}"
    );
    assert!(
        xhtml.contains("<span class=\"half_em_space\"></span>「かぎ括弧の行です」"),
        "EPUB に二分アキの span が入っていない:\n{xhtml}"
    );
}

#[cfg(feature = "lite")]
fn epub_entry_names(novel: &Path) -> Vec<String> {
    use std::io::Read;
    let epub = std::fs::read_dir(novel)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "epub"))
        .expect("EPUB output");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(epub).unwrap()).unwrap();
    let mut names = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        names.push(entry.name().unwrap().to_string());
    }
    names.sort();
    names
}

#[cfg(feature = "lite")]
fn epub_style_css(novel: &Path) -> String {
    use std::io::Read;
    let epub = std::fs::read_dir(novel)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "epub"))
        .expect("EPUB output");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(epub).unwrap()).unwrap();
    let mut css = String::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        if entry.name().unwrap().starts_with("item/style/") {
            entry.read_to_string(&mut css).unwrap();
        }
    }
    css
}

/// issue #45: 利用者が作る `preset/AozoraEpub3.ini` を置くと、組み込み
/// エンジンの実際の EPUB 出力が変わること。`TitlePage=0` は扉ページを
/// 生成しないため、ZIP のエントリ構成で確認できる。
#[cfg(feature = "lite")]
#[test]
fn lite_preset_ini_is_read_by_the_real_binary() {
    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);

    let first = run(root, &["convert", "1", "--no-open"]);
    assert_success(&first, "convert 1 (no preset)");
    let without_preset = epub_entry_names(&novel);

    std::fs::create_dir_all(root.join("preset")).unwrap();
    std::fs::write(
        root.join("preset/AozoraEpub3.ini"),
        "TitlePage=0\n",
    )
    .unwrap();
    let second = run(root, &["convert", "1", "--no-open"]);
    assert_success(&second, "convert 1 (preset TitlePage=0)");
    let with_preset = epub_entry_names(&novel);

    assert_ne!(
        without_preset, with_preset,
        "preset/AozoraEpub3.ini が組み込みエンジンに反映されていない"
    );
}

/// 旧来の `aozoraepub3dir` に置いたカスタム INI が組み込みエンジンにも効くこと。
/// CLI と Web UI で資産解決順を揃えるための回帰テスト。
#[cfg(feature = "lite")]
#[test]
fn builtin_epub_engine_prefers_aozoraepub3dir_ini() {
    let temp = library();
    let root = temp.path();
    let external = root.join("AozoraEpub3");
    std::fs::create_dir_all(&external).unwrap();
    std::fs::create_dir_all(external.join("gaiji")).unwrap();
    std::fs::write(external.join("chuki_tag.txt"), "").unwrap();
    std::fs::create_dir_all(root.join("home/.narousetting")).unwrap();
    std::fs::write(
        root.join("home/.narousetting/global_setting.yaml"),
        format!("aozoraepub3dir: {}\n", external.display()),
    )
    .unwrap();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);

    let first = run(root, &["convert", "1", "--no-open"]);
    assert_success(&first, "convert 1 (external dir without INI)");
    let without_ini = epub_style_css(&novel);

    std::fs::write(external.join("AozoraEpub3.ini"), "LineHeight=2.1\n").unwrap();
    let second = run(root, &["convert", "1", "--no-open"]);
    assert_success(&second, "convert 1 (external dir with INI)");
    let with_ini = epub_style_css(&novel);

    assert_ne!(
        without_ini, with_ini,
        "aozoraepub3dir の AozoraEpub3.ini が組み込みエンジンに反映されていない"
    );
    assert!(with_ini.contains("2.1"), "LineHeight=2.1 が CSS に反映されていない");
}

/// issue #45: `preset/` の設定は「利用者の設定 (`AozoraEpub3.ini`) → 同梱の
/// 既定値 (`AozoraEpub3.ini.default`)」の順で解決される。利用者の設定は
/// 配布物に含まれないため、セルフアップデートで内容が消えない。
#[cfg(feature = "lite")]
#[test]
fn lite_preset_user_ini_wins_over_the_bundled_default_ini() {
    let temp = library();
    let root = temp.path();
    std::fs::write(
        root.join(".narou/local_setting.yaml"),
        "device: epub\nconvert.epub-engine: lite\n",
    )
    .unwrap();
    let novel = write_managed_novel(root);

    std::fs::create_dir_all(root.join("preset")).unwrap();
    // `TitlePageWrite` も指定する (INI の既定値だけでは扉ページが生成されない)。
    std::fs::write(
        root.join("preset/AozoraEpub3.ini.default"),
        "TitlePage=0\nTitlePageWrite=1\n",
    )
    .unwrap();
    let default_run = run(root, &["convert", "1", "--no-open"]);
    assert_success(&default_run, "convert 1 (bundled default ini)");
    let with_default = epub_entry_names(&novel);

    std::fs::write(
        root.join("preset/AozoraEpub3.ini"),
        "TitlePage=2\nTitlePageWrite=1\n",
    )
    .unwrap();
    let user_run = run(root, &["convert", "1", "--no-open"]);
    assert_success(&user_run, "convert 1 (user ini)");
    let with_user = epub_entry_names(&novel);

    assert_ne!(
        with_default, with_user,
        "preset/AozoraEpub3.ini が同梱の既定値より優先されていない"
    );
}
