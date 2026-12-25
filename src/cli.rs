use std::collections::HashMap;
use std::io::IsTerminal;

use clap::Parser;

/// narou.rb の COMMAND_LIST と同じ順序。ショートカットはこの順で優先度が
/// 決まる (先に並ぶコマンドほど優先)。Rust 拡張コマンドは末尾に置く。
const COMMAND_NAMES: &[&str] = &[
    "download", "update", "list", "convert", "diff", "setting", "alias", "inspect", "send",
    "folder", "browser", "remove", "freeze", "tag", "web", "mail", "backup", "csv", "clean", "log",
    "trace", "help", "version", "init",
    // Rust 拡張 (narou.rb に無いコマンド)。narou.rb コマンドのショートカットを
    // 奪わないよう末尾に置く。
    "db", "illust",
];

/// narou.rb の `Command::Shortcuts` と同じ規則でショートカットを構築する。
/// COMMAND_LIST の先頭ほど優先度が高いので、逆順に insert して先頭側で
/// 上書きされるようにする。
fn build_shortcuts() -> HashMap<String, &'static str> {
    let mut map = HashMap::new();
    for &name in COMMAND_NAMES.iter().rev() {
        if let Some(c) = name.chars().next() {
            map.insert(c.to_string(), name);
        }
        if name.len() >= 2 {
            map.insert(name[..2].to_string(), name);
        }
    }
    map
}

pub struct GlobalFlags {
    pub no_color: bool,
    pub multiple: bool,
    pub show_time: bool,
    pub backtrace: bool,
    pub user_agent: Option<String>,
}

pub fn preprocess_args(args: &mut Vec<String>) -> GlobalFlags {
    let mut flags = GlobalFlags {
        no_color: false,
        multiple: false,
        show_time: false,
        backtrace: false,
        user_agent: None,
    };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].clone();
        if arg == "--no-color" {
            flags.no_color = true;
            args.remove(i);
        } else if arg == "--multiple" {
            flags.multiple = true;
            args.remove(i);
        } else if arg == "--time" {
            flags.show_time = true;
            args.remove(i);
        } else if arg == "--backtrace" {
            flags.backtrace = true;
            args.remove(i);
        } else if arg == "--user-agent" {
            if i + 1 < args.len() {
                flags.user_agent = Some(args[i + 1].clone());
                args.remove(i);
                args.remove(i);
            } else {
                i += 1;
            }
        } else if arg.starts_with("--user-agent=") {
            flags.user_agent = arg.strip_prefix("--user-agent=").map(|v| v.to_string());
            args.remove(i);
        } else if arg == "-h" || arg == "--help" {
            if i > 0 {
                resolve_command_shortcut(args, i);
                let cmd_name = args[i].clone();
                if crate::commands::help::display_command_help(&cmd_name) {
                    std::process::exit(0);
                }
            }
            args.clear();
            args.push("help".to_string());
            break;
        } else if arg == "-v" || arg == "--version" {
            args[i] = "version".to_string();
            break;
        } else if !arg.starts_with('-') {
            resolve_command_shortcut(args, i);
            break;
        } else {
            i += 1;
        }
    }

    if args.is_empty() {
        args.push("help".to_string());
    }

    // narou.rb `take_command_name`: .narou が無いディレクトリでは
    // help/version/init 以外のコマンド名を help に置き換え、トップレベルの
    // help を表示して正常終了する。ただし Native Server プロファイルの
    // `web` は例外: 初回起動で空ライブラリを自動作成するため、コマンドを
    // そのまま渡す (run_web_server が server プロファイルを確認して初期化)。
    if !narou_rs::db::narou_root_exists()
        && !is_server_bootstrap_command(args, narou_rs::server_profile::is_server())
        && let Some(name) = args.first()
        && !matches!(name.as_str(), "help" | "version" | "init")
    {
        args[0] = "help".to_string();
    }

    let args_before_double_dash = args_before_double_dash(args);
    if args_before_double_dash.len() > 1
        && args_before_double_dash[1..]
            .iter()
            .any(|a| a == "-h" || a == "--help")
    {
        let cmd_name = args[0].clone();
        if crate::commands::help::display_command_help(&cmd_name) {
            std::process::exit(0);
        }
    }

    if flags.multiple {
        apply_multiple(args);
    }

    if args.first().is_some_and(|arg| arg == "diff") {
        expand_diff_short_number_options(args);
    }

    if !flags.no_color {
        flags.no_color = load_global_no_color();
    }

    flags
}

/// Server profile may start `web` in an uninitialized directory so its
/// documented first-boot bootstrap can create the empty library. Every other
/// command (and all local-profile commands) keep narou.rb's help replacement.
fn is_server_bootstrap_command(args: &[String], server_profile: bool) -> bool {
    server_profile && args.first().is_some_and(|name| name == "web")
}

pub fn parse_error_message(error: &clap::Error) -> Option<String> {
    use clap::error::{ContextKind, ErrorKind};
    match error.kind() {
        ErrorKind::InvalidSubcommand => Some("不明なコマンドです。narou help を確認してください".to_string()),
        ErrorKind::UnknownArgument => error.get(ContextKind::InvalidArg)
            .map(|argument| format!("不明なオプションです(invalid option: {argument})")),
        _ => None,
    }
}

fn resolve_command_shortcut(args: &mut [String], cmd_index: usize) {
    let shortcuts = build_shortcuts();
    if let Some(resolved) = shortcuts.get(&args[cmd_index].to_lowercase()) {
        args[cmd_index] = resolved.to_string();
    }
}

fn apply_multiple(args: &mut Vec<String>) {
    let delimiter = load_multiple_delimiter();
    let cmd_index = match args.iter().position(|a| !a.starts_with('-')) {
        Some(idx) => idx,
        None => return,
    };
    let rest: Vec<String> = args.drain((cmd_index + 1)..).collect();
    for arg in &rest {
        // Ruby の String#split(delimiter) と同じく前後空白と空要素を保持する。
        // ただし末尾の空文字だけは Ruby 側で抑制されるため捨てる。
        // 区切り文字が空文字列のときは文字単位に分割される (Ruby 準拠)。
        if delimiter.is_empty() {
            args.extend(arg.chars().map(|ch| ch.to_string()));
            continue;
        }
        let mut parts: Vec<&str> = arg.split(delimiter.as_str()).collect();
        while parts.last().is_some_and(|part| part.is_empty()) {
            parts.pop();
        }
        args.extend(parts.iter().map(|part| part.to_string()));
    }
}

fn expand_diff_short_number_options(args: &mut Vec<String>) {
    let mut expanded = Vec::with_capacity(args.len());
    for (index, arg) in args.iter().enumerate() {
        if index > 0
            && arg.starts_with('-')
            && arg.len() > 1
            && arg[1..].chars().all(|ch| ch.is_ascii_digit())
        {
            expanded.push("-n".to_string());
            expanded.push(arg[1..].to_string());
        } else {
            expanded.push(arg.clone());
        }
    }
    *args = expanded;
}

fn load_multiple_delimiter() -> String {
    load_local_setting_value("multiple-delimiter").unwrap_or_else(|| ",".to_string())
}

fn load_global_no_color() -> bool {
    narou_rs::db::settings::bool_value(narou_rs::setting_core::SettingScope::Global, "no-color")
        .unwrap_or(false)
}

fn args_before_double_dash(args: &[String]) -> &[String] {
    match args.iter().position(|arg| arg == "--") {
        Some(index) => &args[..index],
        None => args,
    }
}

pub fn inject_default_args(args: &mut Vec<String>) {
    // narou.rb `proc_default_arguments` は「コマンド名以外の argv が完全に空」
    // のときだけ default_args.<command> を適用する。オプションだけでも argv が
    // 残っていれば適用しない。
    if args.len() != 1 {
        return;
    }
    let cmd_name = &args[0];
    if cmd_name.starts_with('-') {
        return;
    }
    if !is_terminal_stdin() {
        return;
    }

    let default_args = load_default_args(cmd_name);
    if !default_args.is_empty() {
        args.extend(default_args);
    }
}

pub fn inject_command_defaults(args: &mut Vec<String>) {
    if args.is_empty() {
        return;
    }

    match args[0].as_str() {
        "convert" => inject_convert_defaults(args),
        "log" => inject_log_defaults(args),
        _ => {}
    }
}

fn load_default_args(cmd_name: &str) -> Vec<String> {
    let key = format!("default_args.{}", cmd_name);
    load_local_setting_value(&key)
        .map(|s| s.split_whitespace().map(|w| w.to_string()).collect())
        .unwrap_or_default()
}

fn load_local_setting_value(key: &str) -> Option<String> {
    load_local_setting_raw_value(key).and_then(|value| match value {
        serde_yaml::Value::String(s) => Some(s),
        serde_yaml::Value::Number(v) => Some(v.to_string()),
        serde_yaml::Value::Bool(v) => Some(v.to_string()),
        _ => None,
    })
}

fn load_local_setting_bool(key: &str) -> Option<bool> {
    load_local_setting_raw_value(key)
        .and_then(|value| narou_rs::setting_core::setting_bool_value(&value))
}

fn load_local_setting_raw_value(key: &str) -> Option<serde_yaml::Value> {
    narou_rs::db::settings::value(narou_rs::setting_core::SettingScope::Local, key)
}

fn inject_log_defaults(args: &mut Vec<String>) {
    let mut defaults = Vec::new();

    if !has_option(args, "-n", "--num")
        && let Some(value) = load_local_setting_value("log.num")
    {
        defaults.push("--num".to_string());
        defaults.push(value);
    }
    if !has_option(args, "-t", "--tail") && load_local_setting_bool("log.tail").unwrap_or(false) {
        defaults.push("--tail".to_string());
    }
    if !has_option(args, "-c", "--source-convert")
        && load_local_setting_bool("log.source-convert").unwrap_or(false)
    {
        defaults.push("--source-convert".to_string());
    }

    for token in defaults.into_iter().rev() {
        args.insert(1, token);
    }
}

fn inject_convert_defaults(args: &mut Vec<String>) {
    if !has_option(args, "-i", "--inspect")
        && load_local_setting_bool("convert.inspect").unwrap_or(false)
    {
        args.insert(1, "--inspect".to_string());
    }
    if !has_option(args, "", "--no-epub")
        && load_local_setting_bool("convert.no-epub").unwrap_or(false)
    {
        args.insert(1, "--no-epub".to_string());
    }
    if !has_option(args, "", "--no-mobi")
        && load_local_setting_bool("convert.no-mobi").unwrap_or(false)
    {
        args.insert(1, "--no-mobi".to_string());
    }
    if !has_option(args, "", "--no-strip")
        && load_local_setting_bool("convert.no-strip").unwrap_or(false)
    {
        args.insert(1, "--no-strip".to_string());
    }
    if !has_option(args, "", "--no-zip")
        && load_local_setting_bool("convert.no-zip").unwrap_or(false)
    {
        args.insert(1, "--no-zip".to_string());
    }
    if !has_option(args, "", "--make-zip")
        && load_local_setting_bool("convert.make-zip").unwrap_or(false)
    {
        args.insert(1, "--make-zip".to_string());
    }
    if !has_option(args, "", "--no-open")
        && load_local_setting_bool("convert.no-open").unwrap_or(false)
    {
        args.insert(1, "--no-open".to_string());
    }
}

fn has_option(args: &[String], short: &str, long: &str) -> bool {
    let long_prefix = format!("{}=", long);
    args.iter()
        .skip(1)
        .any(|arg| arg == short || arg == long || arg.starts_with(&long_prefix))
}

fn is_terminal_stdin() -> bool {
    std::io::stdin().is_terminal()
}

#[cfg(test)]
#[allow(unknown_lints, clippy::items_after_test_module)]
// The CLI command definitions follow the pre-existing test module in this
// legacy layout file; moving them would create a large formatting-only diff.
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// upstream `Command::COMMAND_LIST` の並び順 (ショートカットの優先度)。
    /// 先に並ぶコマンドほど優先される。
    const NAROU_RB_COMMAND_LIST: &[&str] = &[
        "download", "update", "list", "convert", "diff", "setting", "alias", "inspect", "send",
        "folder", "browser", "remove", "freeze", "tag", "web", "mail", "backup", "csv", "clean",
        "log", "trace", "help", "version", "init",
    ];

    #[test]
    fn command_order_matches_narou_rb() {
        // v0.4.0 では先頭に Rust 拡張の `db` が入り、`narou d` が db に解決されていた。
        assert_eq!(
            &COMMAND_NAMES[..NAROU_RB_COMMAND_LIST.len()],
            NAROU_RB_COMMAND_LIST
        );
        assert!(COMMAND_NAMES.len() > NAROU_RB_COMMAND_LIST.len());
    }

    #[test]
    fn shortcuts_resolve_like_narou_rb() {
        let shortcuts = build_shortcuts();
        // 1文字が衝突する組は upstream と同じ優先順で解決する。
        for (key, command) in [
            ("d", "download"),
            ("do", "download"),
            ("f", "folder"),
            ("fr", "freeze"),
            ("b", "browser"),
            ("c", "convert"),
            ("i", "inspect"),
            ("s", "setting"),
            ("se", "setting"),
            ("m", "mail"),
            ("a", "alias"),
        ] {
            assert_eq!(shortcuts.get(key).copied(), Some(command), "{key}");
        }
        // 3文字以上はショートカットにしない (`dl` 等は clap 側でエラーになる)。
        assert!(shortcuts.keys().all(|key| key.chars().count() <= 2));
    }

    #[test]
    fn extensions_do_not_take_single_letter_shortcuts() {
        let shortcuts = build_shortcuts();
        for extension in ["db", "illust"] {
            for (key, command) in &shortcuts {
                if *command == extension {
                    assert_eq!(key.chars().count(), 2, "{extension} took {key}");
                }
            }
        }
    }

    /// `.narou` を持つ一時ディレクトリに cwd を移してから `f` を実行する。
    /// preprocess_args は narou.rb の `Narou.already_init?` 相当として .narou の
    /// 有無を見るため、通常のコマンド解釈のテストには初期化済みディレクトリが
    /// 必要になる。
    fn with_initialized_dir(f: impl FnOnce()) {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-init-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            f();
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shortcut_resolves_through_global_flags() {
        // グローバルフラグが先頭にあってもコマンド位置の短縮を解決する。
        with_initialized_dir(|| {
            let mut args = vec!["--no-color".to_string(), "d".to_string(), "0".to_string()];
            let flags = preprocess_args(&mut args);
            assert!(flags.no_color);
            assert_eq!(args, vec!["download".to_string(), "0".to_string()]);
        });
    }

    #[test]
    fn uninitialized_dir_replaces_command_with_help() {
        // narou.rb take_command_name: .narou が無いディレクトリでは
        // help/version/init 以外のコマンド名を help に置き換える。
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-uninit-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            let mut args = vec!["l".to_string(), "0".to_string()];
            let _flags = preprocess_args(&mut args);
            assert_eq!(args, vec!["help".to_string(), "0".to_string()]);

            for allowed in ["help", "version", "init"] {
                let mut args = vec![allowed.to_string()];
                let _flags = preprocess_args(&mut args);
                assert_eq!(args[0], allowed);
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn server_profile_web_is_allowed_before_library_initialization() {
        // First-boot containers have no .narou yet. Only server-profile web
        // may proceed so run_web_server can create the empty library; local
        // CLI behaviour keeps the narou.rb help replacement.
        let web = vec!["web".to_string(), "--no-browser".to_string()];
        let list = vec!["list".to_string()];
        assert!(is_server_bootstrap_command(&web, true));
        assert!(!is_server_bootstrap_command(&web, false));
        assert!(!is_server_bootstrap_command(&list, true));
    }

    #[test]
    fn version_flag_becomes_version_command() {
        let mut args = vec!["--version".to_string()];
        let _flags = preprocess_args(&mut args);
        assert_eq!(args, vec!["version".to_string()]);
    }

    #[test]
    fn version_command_keeps_more_option() {
        let mut args = vec!["--version".to_string(), "--more".to_string()];
        let _flags = preprocess_args(&mut args);
        assert_eq!(args[0], "version");
        assert!(args.iter().any(|arg| arg == "--more"));
    }

    #[test]
    fn diff_short_number_option_is_expanded() {
        let mut args = vec![
            "diff".to_string(),
            "1".to_string(),
            "-2".to_string(),
            "--no-tool".to_string(),
        ];
        expand_diff_short_number_options(&mut args);
        assert_eq!(
            args,
            vec![
                "diff".to_string(),
                "1".to_string(),
                "-n".to_string(),
                "2".to_string(),
                "--no-tool".to_string(),
            ]
        );
    }

    #[test]
    fn convert_no_open_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-no-open-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert("convert.no-open".to_string(), serde_yaml::Value::Bool(true));
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--no-open", "1"]);
    }

    #[test]
    fn convert_no_epub_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-no-epub-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert("convert.no-epub".to_string(), serde_yaml::Value::Bool(true));
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--no-epub", "1"]);
    }

    #[test]
    fn convert_no_mobi_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-no-mobi-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert("convert.no-mobi".to_string(), serde_yaml::Value::Bool(true));
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--no-mobi", "1"]);
    }

    #[test]
    fn convert_no_strip_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-no-strip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert(
            "convert.no-strip".to_string(),
            serde_yaml::Value::Bool(true),
        );
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--no-strip", "1"]);
    }

    #[test]
    fn convert_no_zip_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-no-zip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert("convert.no-zip".to_string(), serde_yaml::Value::Bool(true));
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--no-zip", "1"]);
    }

    #[test]
    fn convert_make_zip_is_injected_from_local_setting() {
        let root = std::env::temp_dir().join(format!(
            "narou-rs-cli-make-zip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        let inventory = narou_rs::db::inventory::Inventory::new(root.clone());
        let mut settings = HashMap::new();
        settings.insert(
            "convert.make-zip".to_string(),
            serde_yaml::Value::Bool(true),
        );
        inventory
            .save(
                "local_setting",
                narou_rs::db::inventory::InventoryScope::Local,
                &settings,
            )
            .unwrap();

        let mut args = vec!["convert".to_string(), "1".to_string()];
        {
            let _guard = crate::test_support::set_current_dir_for_test(&root);
            inject_command_defaults(&mut args);
        }

        let _ = std::fs::remove_dir_all(root);

        assert_eq!(args, vec!["convert", "--make-zip", "1"]);
    }

    #[test]
    fn web_hide_console_flag_is_parsed() {
        let cli = Cli::try_parse_from(["narou", "web", "--hide-console", "--no-browser"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Web {
                no_browser: true,
                hide_console: true,
                ..
            }
        ));
    }

    #[test]
    fn download_targets_after_double_dash_are_not_treated_as_help() {
        with_initialized_dir(|| {
            let mut args = vec!["download".to_string(), "--".to_string(), "-h".to_string()];
            let _flags = preprocess_args(&mut args);
            assert_eq!(args, vec!["download", "--", "-h"]);

            let cli = Cli::try_parse_from(["narou", "download", "--", "-h"]).unwrap();
            assert!(matches!(
                cli.command,
                Commands::Download { targets, .. } if targets == vec!["-h".to_string()]
            ));
        });
    }
}

#[derive(Parser, Debug)]
#[command(name = "narou", about = "narou.rs - A Rust port of narou.rb")]
pub struct Cli {
    #[arg(long, global = true)]
    pub user_agent: Option<String>,
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(clap::Subcommand, Debug)]
pub enum Commands {
    /// SQLite 管理データベースの保守・検証を行います。
    Db {
        #[command(subcommand)]
        action: crate::commands::db::DbAction,
    },
    Init {
        #[arg(short = 'p', long = "path")]
        aozora_path: Option<String>,
        #[arg(short = 'l', long = "line-height")]
        line_height: Option<f64>,
    },
    Web {
        #[arg(short, long)]
        port: Option<u16>,
        #[arg(short, long, default_value_t = false)]
        no_browser: bool,
        #[arg(long, default_value_t = false)]
        hide_console: bool,
    },
    Download {
        targets: Vec<String>,
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(short = 'n', long)]
        no_convert: bool,
        #[arg(short = 'z', long)]
        freeze: bool,
        #[arg(short = 'r', long)]
        remove: bool,
        #[arg(short = 'm', long)]
        mail: bool,
    },
    Mail {
        targets: Vec<String>,
        #[arg(short = 'f', long)]
        force: bool,
    },
    Send {
        args: Vec<String>,
        #[arg(short = 'w', long = "without-freeze")]
        without_freeze: bool,
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(short = 'b', long = "backup-bookmark")]
        backup_bookmark: bool,
        #[arg(short = 'r', long = "restore-bookmark")]
        restore_bookmark: bool,
    },
    Backup {
        targets: Vec<String>,
    },
    Update {
        ids: Option<Vec<String>>,
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(short = 'n', long)]
        no_convert: bool,
        #[arg(short = 'a', long)]
        convert_only_new_arrival: bool,
        #[arg(long)]
        gl: Option<Option<String>>,
        #[arg(short = 's', long = "sort-by")]
        sort_by: Option<String>,
        #[arg(short = 'i', long)]
        ignore_all: bool,
    },
    Convert {
        #[arg(short = 'o', long = "output")]
        output: Option<String>,
        #[arg(short = 'e', long = "enc")]
        encoding: Option<String>,
        #[arg(long = "no-epub")]
        no_epub: bool,
        #[arg(long = "no-mobi")]
        no_mobi: bool,
        #[arg(long = "no-strip")]
        no_strip: bool,
        #[arg(long = "no-zip")]
        no_zip: bool,
        #[arg(long = "make-zip")]
        make_zip: bool,
        #[arg(long = "ignore-default")]
        ignore_default: bool,
        #[arg(long = "ignore-force")]
        ignore_force: bool,
        #[arg(short = 'i', long)]
        inspect: bool,
        #[arg(short = 'v', long)]
        verbose: bool,
        #[arg(long = "no-open")]
        no_open: bool,
        targets: Vec<String>,
    },
    Diff {
        target: Option<String>,
        view_diff_version: Option<String>,
        #[arg(short = 'n', long = "number")]
        number: Option<usize>,
        #[arg(short = 'l', long)]
        list: bool,
        #[arg(short = 'c', long = "clean")]
        clean: bool,
        #[arg(long = "all-clean")]
        all_clean: bool,
        #[arg(long)]
        no_tool: bool,
        /// SQLite のバージョン履歴を一覧表示します
        #[arg(long = "history")]
        history: bool,
        /// 指定したバージョンの差分を表示します
        #[arg(long = "show")]
        show: Option<i64>,
        /// 指定したバージョンを最新状態として復元します
        #[arg(long = "restore")]
        restore: Option<i64>,
        /// 指定したバージョンの本文を現在のデータへマージします
        #[arg(long = "merge-from")]
        merge_from: Option<i64>,
        /// --merge-from でマージする話番号をカンマ区切りで限定します
        #[arg(long = "merge-sections")]
        merge_sections: Option<String>,
    },
    List {
        limit: Option<usize>,
        #[arg(short = 'l', long)]
        latest: bool,
        #[arg(long = "gl")]
        general_lastup: bool,
        #[arg(short = 'r', long)]
        reverse: bool,
        #[arg(short = 'u', long)]
        url: bool,
        #[arg(short = 'k', long)]
        kind: bool,
        #[arg(short = 's', long)]
        site: bool,
        #[arg(short = 'a', long)]
        author: bool,
        #[arg(short = 'f', long = "filter")]
        filter: Option<String>,
        #[arg(short = 'g', long = "grep")]
        grep: Option<String>,
        #[arg(short = 't', long = "tag", num_args = 0..=1)]
        tag: Option<Option<String>>,
        #[arg(short = 'e', long)]
        echo: bool,
        #[arg(long = "sort-by", value_name = "KEY")]
        sort_by: Option<String>,
        #[arg(long, hide = true)]
        frozen: bool,
        /// `narou hidden` で非表示にした作品・タグも表示します
        #[arg(long = "show-hidden")]
        show_hidden: bool,
    },
    Tag {
        #[arg(short = 'a', long = "add")]
        add: Option<String>,
        #[arg(short = 'd', long = "delete", alias = "remove")]
        delete: Option<String>,
        #[arg(short = 'c', long = "color")]
        color: Option<String>,
        #[arg(long = "clear")]
        clear: bool,
        #[arg(long = "no-overwrite-color", hide = true)]
        no_overwrite_color: bool,
        targets: Vec<String>,
    },
    Freeze {
        targets: Vec<String>,
        #[arg(short, long)]
        list: bool,
        #[arg(long)]
        on: bool,
        #[arg(long)]
        off: bool,
    },
    Remove {
        targets: Vec<String>,
        #[arg(short = 'y', long)]
        yes: bool,
        #[arg(short = 'w', long = "with-file")]
        with_file: bool,
        #[arg(long = "all-ss")]
        all_ss: bool,
    },
    Setting {
        args: Vec<String>,
        #[arg(short, long)]
        list: bool,
        #[arg(short, long)]
        all: bool,
        #[arg(long)]
        burn: bool,
    },
    Alias {
        args: Vec<String>,
        #[arg(short = 'l', long)]
        list: bool,
    },
    Folder {
        targets: Vec<String>,
        #[arg(short = 'n', long = "no-open")]
        no_open: bool,
    },
    Browser {
        targets: Vec<String>,
        #[arg(short = 'v', long)]
        vote: bool,
    },
    Clean {
        targets: Vec<String>,
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        #[arg(short = 'a', long)]
        all: bool,
    },
    Inspect {
        targets: Vec<String>,
    },
    Csv {
        #[arg(short = 'o', long = "output")]
        output: Option<String>,
        #[arg(short = 'i', long = "import")]
        import: Option<String>,
    },
    Log {
        path: Option<String>,
        #[arg(short = 'n', long = "num", default_value_t = 20)]
        num: usize,
        #[arg(short = 't', long)]
        tail: bool,
        #[arg(short = 'c', long = "source-convert")]
        source_convert: bool,
    },
    Trace,
    Version {
        #[arg(short = 'm', long)]
        more: bool,
    },
    /// 追跡する作者の管理と確認を行います (add/list/remove/check)。
    #[command(after_help = "使用例:\n  narou author add https://mypage.syosetu.com/2842627/\n  narou author list\n  narou author remove 1")]
    Author {
        #[command(subcommand)]
        action: crate::commands::author::AuthorAction,
    },
    /// 作品・タグ・作者・サイトを通常の一覧表示から隠します。
    #[command(after_help = "使用例:\n  narou hidden add 123 --tag 秘密\n  narou hidden add --site kakuyomu.jp\n  narou hidden list\n  narou list --show-hidden")]
    Hidden {
        #[command(subcommand)]
        action: crate::commands::hidden::HiddenAction,
    },
    /// 複数の実小説を 1 つのバーチャル小説 (ncode: vs_<ID>) としてまとめます。
    #[command(after_help = "使用例:\n  narou virtual add --title \"まとめ本\" --author \"作者\" --site カクヨム 1 2 3\n  narou virtual list\n  narou virtual order vs_1 2,1,3")]
    Virtual {
        #[command(subcommand)]
        action: crate::commands::virtual_novel::VirtualAction,
    },
    /// ブラウザのある端末と共有するログイン情報を管理します (list/import/export/rename/order/clear)。
    Login {
        #[command(subcommand)]
        action: crate::commands::login::LoginAction,
    },
    /// 外部公開 API の Bearer トークンを管理します (list/create/delete/info)。
    #[command(after_help = "使用例:\n  narou api list\n  narou api create 表生成\n  narou api delete <ID>\n  narou api info")]
    Api {
        #[command(subcommand)]
        action: crate::commands::api::ApiAction,
    },
    /// 指定した小説を移植用 ZIP アーカイブへ書き出します。
    #[command(after_help = "使用例:\n  narou export 1 2 -o novels.zip\n  narou export n9669bk")]
    Export {
        targets: Vec<String>,
        /// 出力 ZIP パス (既定: カレントフォルダに narou-export-<日時>.zip)
        #[arg(short = 'o', long = "output")]
        output: Option<String>,
    },
    /// 移植用 ZIP アーカイブから小説を取り込みます。
    #[command(
        after_help = "使用例:\n  narou import novels.zip\n  narou import novels.zip --overwrite"
    )]
    Import {
        /// `narou export` で作成した ZIP アーカイブ
        archive: String,
        /// 既存の小説を上書きします
        #[arg(long, conflicts_with = "skip")]
        overwrite: bool,
        /// 既存の小説をスキップして残します (既定)
        #[arg(long, conflicts_with = "overwrite")]
        skip: bool,
    },
    Illust {
        #[arg(short = 'f', long)]
        force: bool,
        #[arg(short = 'a', long)]
        all: bool,
        sub: Option<IllustSubcommand>,
        targets: Vec<String>,
    },
    /// EPUB 出力時の話順を保存・表示・解除します (取得順は変わりません)。
    #[command(after_help = "使用例:\n  narou epub-order 1\n  narou epub-order 1 3,1,2\n  narou epub-order 1 --reset\n  narou epub-order vs_1 4,1,2,3")]
    EpubOrder {
        /// 対象の小説 (ID / Nコード / URL / タイトル / 別名、または vs_1 などのバーチャル小説)
        target: String,
        /// 新しい話順を元の位置 (1 始まり) のカンマ区切りで指定します (例: `3,1,2`)
        /// --reset 指定時および表示のみの場合は省略します
        order: Option<String>,
        /// カスタム順を解除して取得順に戻します
        #[arg(long = "reset", conflicts_with = "order")]
        reset: bool,
    },
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum IllustSubcommand {
    Orphan,
    Migrate,
    FixExt,
    Rebuild,
    /// 挿絵をローカルから S3 互換ストレージへ転送する (既定 dry-run)。
    S3Push,
    /// ローカルと S3 の挿絵を照合する。
    S3Verify,
    /// 旧 `挿絵/` 配置の S3 オブジェクトを重複排除プールへ移行し、旧配置を整理する。
    S3Dedup,
}
