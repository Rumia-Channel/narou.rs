use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use narou_rs::error::Result;
use narou_rs::setting_core::SettingScope;

pub fn cmd_init(aozora_path: Option<&str>, line_height: Option<f64>) -> Result<()> {
    cmd_init_with_options(aozora_path, line_height, true)
}

/// Non-interactive first-boot path for `server` profile. It creates the library
/// structure and bundled site definitions but never prompts for AozoraEpub3
/// paths or line height (the in-process engine needs no external setup).
pub fn cmd_init_headless() -> Result<()> {
    cmd_init_with_options(None, None, false)
}

fn cmd_init_with_options(
    aozora_path: Option<&str>,
    line_height: Option<f64>,
    configure_aozora: bool,
) -> Result<()> {
    let cwd = narou_rs::server_profile::library_root()
        .unwrap_or(std::env::current_dir()?);
    let already_root = find_existing_narou_root(&cwd);
    let root = already_root.clone().unwrap_or(cwd);

    if already_root.is_none() {
        std::fs::create_dir_all(root.join(".narou"))?;
        println!(".narou/ を作成しました");

        let archive_root = root.join("小説データ");
        std::fs::create_dir_all(&archive_root)?;
        println!("小説データ/ を作成しました");

        let user_webnovel_dir = root.join("webnovel");
        std::fs::create_dir_all(&user_webnovel_dir)?;
        let copied = copy_bundled_webnovel_files(&user_webnovel_dir)?;
        if copied == 0 {
            println!("webnovel/ を作成しました");
        } else {
            println!("webnovel/ を作成しました ({} files)", copied);
        }
    } else {
        println!("既に初期化済みです: {}", root.display());
    }

    ensure_dot_narou_files(&root)?;

    if configure_aozora {
        init_aozoraepub3_settings(&root, aozora_path, line_height, already_root.is_some())?;
    } else {
        println!("AozoraEpub3 の設定をスキップしました (server 初回起動)");
    }

    if already_root.is_none() {
        println!("初期化が完了しました！");
    }

    Ok(())
}

fn find_existing_narou_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        if current.join(".narou").is_dir() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn ensure_dot_narou_files(root: &Path) -> Result<usize> {
    let dir = root.join(".narou");
    std::fs::create_dir_all(&dir)?;
    Ok(0)
}

fn copy_bundled_webnovel_files(destination: &Path) -> Result<usize> {
    std::fs::create_dir_all(destination)?;
    let mut copied = 0usize;
    for (filename, yaml) in narou_rs::downloader::site_setting::bundled_site_yaml() {
        let target = destination.join(filename);
        if !target.exists() {
            std::fs::write(&target, yaml)?;
            copied += 1;
        }
    }
    Ok(copied)
}

fn init_aozoraepub3_settings(
    root: &Path,
    aozora_path: Option<&str>,
    line_height: Option<f64>,
    force: bool,
) -> Result<()> {
    let mut settings = narou_rs::db::settings::load_for_root(root, SettingScope::Global)?;

    if !force
        && aozora_path.is_none()
        && line_height.is_none()
        && settings.contains_key("aozoraepub3dir")
    {
        return Ok(());
    }

    println!("AozoraEpub3の設定を行います");
    if !settings.contains_key("aozoraepub3dir") {
        println!("!!!WARNING!!!");
        println!(
            "AozoraEpub3の構成ファイルを書き換えます。narouコマンド用に別途新規インストールしておくことをオススメします"
        );
    }

    let resolved_aozora_path = resolve_init_aozora_path(aozora_path, &settings)?;
    let Some(resolved_aozora_path) = resolved_aozora_path else {
        if aozora_path.is_some() {
            println!("指定されたフォルダにAozoraEpub3がありません。");
        }
        println!("AozoraEpub3 の設定をスキップしました");
        return Ok(());
    };

    let height = match line_height {
        Some(height) => height,
        None if io::stdin().is_terminal() => ask_line_height(&settings)?,
        None => settings
            .get("line-height")
            .and_then(|value| value.as_f64())
            .unwrap_or(1.8),
    };

    settings.insert(
        "aozoraepub3dir".to_string(),
        serde_yaml::Value::String(resolved_aozora_path.clone()),
    );
    settings.insert(
        "line-height".to_string(),
        serde_yaml::to_value(height).unwrap_or(serde_yaml::Value::Null),
    );

    rewrite_aozoraepub3_files(&resolved_aozora_path, height)?;

    narou_rs::db::settings::save_for_root(root, SettingScope::Global, &settings)?;
    println!("グローバル設定を保存しました");

    Ok(())
}

fn resolve_init_aozora_path(
    aozora_path: Option<&str>,
    settings: &std::collections::HashMap<String, serde_yaml::Value>,
) -> Result<Option<String>> {
    match aozora_path {
        Some(":keep") => Ok(settings
            .get("aozoraepub3dir")
            .and_then(|value| value.as_str())
            .and_then(validate_aozoraepub3_path)),
        Some(path) => Ok(validate_aozoraepub3_path(path)),
        None if io::stdin().is_terminal() => ask_aozoraepub3_path(settings),
        None => Ok(settings
            .get("aozoraepub3dir")
            .and_then(|value| value.as_str())
            .and_then(validate_aozoraepub3_path)),
    }
}

fn ask_aozoraepub3_path(
    settings: &std::collections::HashMap<String, serde_yaml::Value>,
) -> Result<Option<String>> {
    let current_path = settings
        .get("aozoraepub3dir")
        .and_then(|value| value.as_str());
    println!();
    println!("AozoraEpub3のあるフォルダを入力して下さい:");
    if let Some(current_path) = current_path {
        println!("(未入力でスキップ、:keep で現在と同じ場所を指定)");
        println!("(現在の場所:{})", current_path);
    } else {
        println!("(未入力でスキップ)");
    }

    loop {
        print!(">");
        io::stdout().flush()?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            return Ok(None);
        }
        let input = input.trim();
        if input.is_empty() {
            return Ok(None);
        }
        if input == ":keep" {
            if let Some(path) = current_path.and_then(validate_aozoraepub3_path) {
                return Ok(Some(path));
            }
        } else if let Some(path) = validate_aozoraepub3_path(input) {
            return Ok(Some(path));
        }
        println!("入力されたフォルダにAozoraEpub3がありません。もう一度入力して下さい:");
    }
}

fn ask_line_height(settings: &std::collections::HashMap<String, serde_yaml::Value>) -> Result<f64> {
    let default = settings
        .get("line-height")
        .and_then(|value| value.as_f64())
        .unwrap_or(1.8);

    println!();
    println!("行間の調整を行います。小説の行の高さを設定して下さい(単位 em):");
    println!("1em = 1文字分の高さ");
    println!("行の高さ＝1文字分の高さ＋行間の高さ");
    println!("オススメは 1.8");
    println!(
        "(未入力で {} を採用)",
        narou_rs::converter::settings::format_line_height(default)
    );

    loop {
        print!(">");
        io::stdout().flush()?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            return Ok(default);
        }
        let input = input.trim();
        if input.is_empty() {
            return Ok(default);
        }
        match input.parse::<f64>() {
            Ok(value) => return Ok(value),
            Err(_) => println!("数値を入力して下さい:"),
        }
    }
}

fn validate_aozoraepub3_path(path: &str) -> Option<String> {
    let trimmed = normalize_path_string(path);
    if trimmed.is_empty() || is_disallowed_aozora_path(&trimmed) {
        return None;
    }
    let candidate = PathBuf::from(&trimmed);
    let candidate = if candidate.is_absolute() {
        candidate
    } else {
        std::env::current_dir().ok()?.join(candidate)
    };
    let canonical = std::fs::canonicalize(&candidate).ok()?;
    for dir_candidate in [canonical.clone(), canonical.join("app")] {
        let Ok(canonical_target) = std::fs::canonicalize(&dir_candidate) else {
            continue;
        };
        if !canonical_target.starts_with(&canonical) {
            continue;
        }
        let jar_path = canonical_target.join("AozoraEpub3.jar");
        if !jar_path.is_file() {
            continue;
        }
        if let Some(parent) = jar_path.parent()
            && let Ok(jar_parent) = std::fs::canonicalize(parent)
            && jar_parent == canonical_target
        {
            return Some(canonical_target.display().to_string());
        }
    }
    None
}

fn rewrite_aozoraepub3_files(aozora_path: &str, line_height: f64) -> Result<()> {
    let preset_dir = preset_dir()?;
    let aozora_dir = narou_rs::compat::resolve_aozora_assets_dir(Path::new(aozora_path))
        .unwrap_or_else(|| PathBuf::from(aozora_path));

    let custom_chuki_tag = narou_rs::preset::read_chuki_tag(&preset_dir).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "narou custom chuki tag not found",
        )
    })?;
    let chuki_tag_path = aozora_dir.join("chuki_tag.txt");
    let mut chuki_tag = std::fs::read_to_string(&chuki_tag_path)?;
    let embedded_mark = "### Narou.rb embedded custom chuki ###";
    if let (Some(start), Some(end)) = (
        chuki_tag.find(embedded_mark),
        chuki_tag.rfind(embedded_mark),
    ) {
        if start != end {
            let end = end + embedded_mark.len();
            chuki_tag.replace_range(start..end, &custom_chuki_tag);
        } else {
            chuki_tag.push('\n');
            chuki_tag.push_str(&custom_chuki_tag);
        }
    } else {
        chuki_tag.push('\n');
        chuki_tag.push_str(&custom_chuki_tag);
    }
    std::fs::write(&chuki_tag_path, chuki_tag)?;

    // インストール先の INI は「利用者設定 → 同梱の既定値 → 埋め込みの既定値」
    // の順で決める。利用者設定 (`preset/AozoraEpub3.ini`) は配布物に含まれない
    // ので、セルフアップデートで編集内容が消えない (issue #45)。
    let ini_target = aozora_dir.join("AozoraEpub3.ini");
    match narou_rs::preset::ini_candidates(&preset_dir).first() {
        Some(source) => {
            std::fs::copy(source, &ini_target)?;
        }
        None => {
            std::fs::write(&ini_target, narou_rs::preset::DEFAULT_INI)?;
        }
    }

    // AozoraEpub3 はテンプレート配置によってカスタム CSS の書き込み先が変わる。
    // 1.1.1 以降の改造版 (電書協レイアウト) は `template/item/style_custom/font.css`
    // でないと CSS (行高・二分アキなど) が EPUB に反映されないため、配置を
    // 判定して正しいファイルへ書く (issue #42)。
    let template_kind = narou_rs::converter::dakuten_font::detect_template_kind(&aozora_dir)
        .unwrap_or(narou_rs::converter::dakuten_font::AozoraTemplateKind::Legacy);
    narou_rs::converter::dakuten_font::install_normal_css(&aozora_dir, template_kind, line_height)?;

    println!("AozoraEpub3 の構成ファイルを書き換えました");
    Ok(())
}

fn preset_dir() -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.join("preset"));
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest_dir.join("preset"));
    candidates.push(manifest_dir.join("sample").join("narou").join("preset"));

    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "narou preset directory not found",
            )
            .into()
        })
}

fn normalize_path_string(path: &str) -> String {
    path.trim().trim_matches('"').to_string()
}

fn is_disallowed_aozora_path(path: &str) -> bool {
    if !cfg!(windows) {
        return false;
    }
    path.starts_with("\\\\?\\")
        || path.starts_with("\\\\")
        || path
            .as_bytes()
            .get(1)
            .copied()
            .filter(|byte| *byte == b':')
            .map(|_| {
                let rest = &path[2..];
                rest.is_empty() || !(rest.starts_with('\\') || rest.starts_with('/'))
            })
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{
        copy_bundled_webnovel_files, ensure_dot_narou_files, rewrite_aozoraepub3_files,
        validate_aozoraepub3_path,
    };

    #[test]
    fn init_seeds_compiled_site_definitions_without_overwriting_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("webnovel");
        std::fs::create_dir_all(&destination).unwrap();
        let existing = "name: Custom\nversion: 0.1\n";
        std::fs::write(destination.join("syosetu.org.yaml"), existing).unwrap();

        let bundled = narou_rs::downloader::site_setting::bundled_site_yaml();
        assert_eq!(
            copy_bundled_webnovel_files(&destination).unwrap(),
            bundled.len() - 1
        );
        for (name, yaml) in bundled {
            let written = std::fs::read_to_string(destination.join(name)).unwrap();
            if *name == "syosetu.org.yaml" {
                assert_eq!(written, existing, "既存の利用者定義を上書きしない");
            } else {
                assert_eq!(written, *yaml, "{name} は埋め込み同梱定義から作る");
            }
        }
        assert_eq!(copy_bundled_webnovel_files(&destination).unwrap(), 0);
    }

    #[test]
    fn ensure_dot_narou_files_keeps_inventory_files_lazy() {
        let temp = tempfile::tempdir().unwrap();
        let narou_dir = temp.path().join(".narou");

        assert_eq!(ensure_dot_narou_files(temp.path()).unwrap(), 0);
        assert!(narou_dir.is_dir());
        for name in [
            "local_setting.yaml",
            "database.yaml",
            "database_index.yaml",
            "alias.yaml",
            "freeze.yaml",
            "lock.yaml",
            "tag_colors.yaml",
            "latest_convert.yaml",
            "queue.yaml",
            "notepad.txt",
        ] {
            assert!(!narou_dir.join(name).exists(), "{name} should stay lazy");
        }
    }

    #[test]
    fn rewrite_aozoraepub3_files_writes_expected_support_files() {
        let temp = tempfile::tempdir().unwrap();
        let aozora_dir = temp.path();
        std::fs::write(aozora_dir.join("AozoraEpub3.jar"), "").unwrap();
        std::fs::write(aozora_dir.join("chuki_tag.txt"), "base\n").unwrap();
        // 元祖レイアウト (template/OPS/css/) の判定マーカー。
        let legacy_css = aozora_dir.join("template/OPS/css/vertical_font.css");
        std::fs::create_dir_all(legacy_css.parent().unwrap()).unwrap();
        std::fs::write(&legacy_css, "base\n").unwrap();

        rewrite_aozoraepub3_files(aozora_dir.to_str().unwrap(), 1.8).unwrap();

        let chuki = std::fs::read_to_string(aozora_dir.join("chuki_tag.txt")).unwrap();
        assert!(chuki.contains("### Narou.rb embedded custom chuki ###"));
        assert!(chuki.contains("custom_parameter_block"));

        assert!(aozora_dir.join("AozoraEpub3.ini").exists());

        let vertical = std::fs::read_to_string(
            aozora_dir
                .join("template")
                .join("OPS")
                .join("css_custom")
                .join("vertical_font.css"),
        )
        .unwrap();
        assert!(vertical.contains("line-height: 1.8em !important;"));
        assert!(vertical.contains(".half_em_space"));
    }

    /// 1.1.1 以降の改造版 (電書協レイアウト) ではカスタム CSS を
    /// `template/item/style_custom/font.css` に置かないと EPUB に反映されない。
    /// 古い OPS パスへ書くと二分アキが効かないままになる (issue #42)。
    #[test]
    fn rewrite_aozoraepub3_files_uses_denshokyo_custom_css_path() {
        let temp = tempfile::tempdir().unwrap();
        let aozora_dir = temp.path();
        std::fs::write(aozora_dir.join("AozoraEpub3.jar"), "").unwrap();
        std::fs::write(aozora_dir.join("chuki_tag.txt"), "base\n").unwrap();
        let denshokyo_css = aozora_dir.join("template/item/style/font.css");
        std::fs::create_dir_all(denshokyo_css.parent().unwrap()).unwrap();
        std::fs::write(&denshokyo_css, "base\n").unwrap();

        rewrite_aozoraepub3_files(aozora_dir.to_str().unwrap(), 1.7).unwrap();

        let custom =
            std::fs::read_to_string(aozora_dir.join("template/item/style_custom/font.css"))
                .unwrap();
        assert!(custom.contains("line-height: 1.7em !important;"));
        assert!(
            custom.contains(".vrtl .half_em_space"),
            "電書協レイアウト用の二分アキ CSS が無い"
        );
        assert!(
            !aozora_dir
                .join("template/OPS/css_custom/vertical_font.css")
                .exists(),
            "電書協レイアウトで旧 OPS パスへ書いてしまっている"
        );
    }

    #[test]
    fn rewrite_aozoraepub3_files_replaces_existing_embedded_block() {
        let temp = tempfile::tempdir().unwrap();
        let aozora_dir = temp.path();
        std::fs::write(aozora_dir.join("AozoraEpub3.jar"), "").unwrap();
        std::fs::write(
            aozora_dir.join("chuki_tag.txt"),
            "before\n### Narou.rb embedded custom chuki ###\nold\n### Narou.rb embedded custom chuki ###\nafter\n",
        )
        .unwrap();

        rewrite_aozoraepub3_files(aozora_dir.to_str().unwrap(), 1.6).unwrap();

        let chuki = std::fs::read_to_string(aozora_dir.join("chuki_tag.txt")).unwrap();
        assert!(!chuki.contains("\nold\n"));
        assert_eq!(
            chuki
                .matches("### Narou.rb embedded custom chuki ###")
                .count(),
            2
        );
        assert!(chuki.contains("before\n"));
        assert!(chuki.contains("\nafter\n"));
    }

    #[test]
    fn preset_dir_prefers_repo_root_preset_directory() {
        let path = super::preset_dir().unwrap();
        let expected = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("preset");
        assert_eq!(path, expected);
        assert!(path.join("AozoraEpub3.ini.default").exists());
        assert!(path.join("custom_chuki_tag.txt.default").exists());
        assert!(path.join("vertical_font.css").exists());
        assert!(path.join("denshokyo_font.css").exists());
        assert!(path.join("denshokyo_font_with_dakuten.css").exists());
    }

    #[test]
    fn validate_aozoraepub3_path_accepts_existing_absolute_directory() {
        let temp = tempfile::tempdir().unwrap();
        let aozora_dir = temp.path().join("Aozora");
        std::fs::create_dir_all(&aozora_dir).unwrap();
        std::fs::write(aozora_dir.join("AozoraEpub3.jar"), "").unwrap();

        let validated = validate_aozoraepub3_path(aozora_dir.to_str().unwrap()).unwrap();

        assert_eq!(
            std::path::PathBuf::from(validated),
            std::fs::canonicalize(aozora_dir).unwrap()
        );
    }

    #[test]
    fn validate_aozoraepub3_path_accepts_existing_relative_directory() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let aozora_dir = temp.path().join("Aozora");
        std::fs::create_dir_all(&aozora_dir).unwrap();
        std::fs::write(aozora_dir.join("AozoraEpub3.jar"), "").unwrap();

        let validated = validate_aozoraepub3_path("Aozora").unwrap();

        assert_eq!(
            std::path::PathBuf::from(validated),
            std::fs::canonicalize(aozora_dir).unwrap()
        );
    }

    #[test]
    fn validate_aozoraepub3_path_accepts_jpackage_app_layout() {
        let temp = tempfile::tempdir().unwrap();
        let install_dir = temp.path().join("AozoraEpub3");
        let app_dir = install_dir.join("app");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(install_dir.join("AozoraEpub3.exe"), "").unwrap();
        std::fs::write(app_dir.join("AozoraEpub3.jar"), "").unwrap();

        let validated = validate_aozoraepub3_path(install_dir.to_str().unwrap()).unwrap();
        assert_eq!(
            std::path::PathBuf::from(validated),
            std::fs::canonicalize(&app_dir).unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    fn validate_aozoraepub3_path_rejects_unc_and_drive_relative_paths() {
        assert!(validate_aozoraepub3_path(r"\\server\share\Aozora").is_none());
        assert!(validate_aozoraepub3_path(r"\\?\C:\Aozora").is_none());
        assert!(validate_aozoraepub3_path(r"C:relative\Aozora").is_none());
        assert!(validate_aozoraepub3_path("C:").is_none());
    }
}
