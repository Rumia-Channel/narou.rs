#[macro_use]
mod output_macros;
mod backtracer;
mod cli;
mod commands;
#[cfg(test)]
mod test_support;

use std::any::Any;
use std::io::IsTerminal;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use clap::Parser;
use futures::FutureExt;

// ロガーは lib 側 (`narou_rs::logger`) をそのまま使う。bin にも同じ
// `src/logger.rs` をコンパイルすると `LoggerState` が 2 つになり、
// `logger::init()` が bin 側しか初期化しないため、lib 側の logger 経由で
// 出した行 (MessageSink / Downloader のレポート行) がログに残らなくなる。
use narou_rs::logger;

use cli::{Cli, Commands};
use commands::illust::IllustSubcommand;

#[cfg(windows)]
fn prepare_windows_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole};

    if raw_hide_console_requested() {
        return;
    }

    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            let _ = AllocConsole();
        }
    }
}

#[cfg(not(windows))]
fn prepare_windows_console() {}

#[cfg(windows)]
fn relaunch_hidden_console_if_requested() -> bool {
    if matches!(
        std::env::var(narou_rs::compat::HIDE_CONSOLE_ENV)
            .ok()
            .as_deref(),
        Some("1" | "true" | "TRUE" | "yes" | "YES")
    ) {
        return false;
    }
    if !std::env::args().any(|arg| arg == "--hide-console") {
        return false;
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1));
    narou_rs::compat::configure_hidden_console_command(&mut command);
    match command.spawn() {
        Ok(_) => true,
        Err(error) => {
            eprintln!("warning: failed to relaunch without console: {}", error);
            false
        }
    }
}

#[cfg(not(windows))]
fn relaunch_hidden_console_if_requested() -> bool {
    false
}

fn last_panic_detail() -> &'static Mutex<Option<String>> {
    static LAST_PANIC_DETAIL: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    LAST_PANIC_DETAIL.get_or_init(|| Mutex::new(None))
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown error".to_string()
    }
}

fn panic_detail_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = panic_payload_message(info.payload());
    if let Some(location) = info.location() {
        format!(
            "panic: {} (at {}:{}:{})",
            payload,
            location.file(),
            location.line(),
            location.column()
        )
    } else {
        format!("panic: {}", payload)
    }
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let detail = panic_detail_message(info);
        if let Ok(mut slot) = last_panic_detail().lock() {
            *slot = Some(detail.clone());
        }
        eprintln!("{}", detail);
    }));
}

fn parse_stdin_targets(input: &str) -> Vec<String> {
    input
        .split_whitespace()
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .collect()
}

fn read_targets_from_stdin() -> Vec<String> {
    if std::io::stdin().is_terminal() {
        return Vec::new();
    }

    // narou.rb CommandLine.run は STDIN.gets で 1 行だけ読み込んで引数に
    // 連結する。残りの入力はコマンド側が読むか捨てられる。
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return Vec::new();
    }
    parse_stdin_targets(&input)
}

/// stdin を引数ではなくデータとして読む Rust 拡張コマンドを判定する。
/// narou.rb には stdin をデータとして読むコマンドが無いが、`csv --import -`
/// (web UI の CSV インポートが使う) と `login set` (cookie を stdin から読む)
/// は 1 行目を引数として奪われると壊れるため除外する。
fn stdin_is_command_data(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("login") => true,
        Some("csv") => {
            let mut expects_path = false;
            for arg in args.iter().skip(1) {
                if expects_path {
                    return arg == "-";
                }
                match arg.as_str() {
                    "-i" | "--import" => expects_path = true,
                    "--import=-" | "-i-" => return true,
                    "--" => return false,
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

#[cfg(windows)]
fn raw_hide_console_requested() -> bool {
    if narou_rs::compat::inherited_hide_console_requested() {
        return true;
    }

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-color" | "--multiple" | "--time" | "--backtrace" => {}
            "--user-agent" => {
                let _ = args.next();
            }
            value if value.starts_with("--user-agent=") => {}
            "-h" | "--help" | "-v" | "--version" => return false,
            value if value.starts_with('-') => {}
            command => {
                let is_web = matches!(command.to_ascii_lowercase().as_str(), "web" | "w" | "we");
                return is_web && args.any(|value| value == "--hide-console");
            }
        }
    }
    false
}

#[tokio::main]
async fn main() {
    if relaunch_hidden_console_if_requested() {
        return;
    }

    prepare_windows_console();

    narou_rs::updater_promote::try_promote_pending_updater();

    // セルフアップデート経由の再起動では updater が install_dir (exe 側) を
    // cwd にして本体を起動する。`.narou` はライブラリ dir にあるため、
    // 親が渡した `NAROU_RS_RESTART_CWD` へ戻してから通常処理に入る。
    // 旧 updater でも環境変数は透過するため後方互換。
    if let Ok(dir) = std::env::var("NAROU_RS_RESTART_CWD")
        && !dir.is_empty()
    {
        let _ = std::env::set_current_dir(&dir);
    }

    if let Err(error) = narou_rs::server_profile::apply_process_environment() {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }

    let mut args: Vec<String> = std::env::args().skip(1).collect();

    let global_flags = cli::preprocess_args(&mut args);
    let show_time = global_flags.show_time;
    let backtrace = global_flags.backtrace;
    let no_color = global_flags.no_color;
    let user_agent = global_flags.user_agent.clone();

    if no_color {
        unsafe {
            std::env::set_var("NO_COLOR", "1");
        }
    }

    install_panic_hook();

    logger::init();
    logger::init_tracing(no_color);

    let trace_args = args.clone();

    if !args.is_empty() {
        cli::inject_default_args(&mut args);
        cli::inject_command_defaults(&mut args);
    }

    // narou.rb CommandLine.run はパイプ接続時に stdin から 1 行だけ読み込み、
    // 全コマンドの引数の末尾に連結する。stdin をデータとして読む拡張コマンド
    // (csv --import - / login) だけは除外する。
    if !stdin_is_command_data(&args) {
        args.extend(read_targets_from_stdin());
    }

    // 0.4.0 未満からのアップデート後の初回起動では、小説データの
    // 一括バックアップを提案する (web/help/version 等では出さない)。
    narou_rs::startup_backup::maybe_offer(&args[0]);

    let start = if show_time {
        Some(Instant::now())
    } else {
        None
    };

    let trace_args_for_run = trace_args.clone();
    let exit_code = match std::panic::AssertUnwindSafe(async move {
        if !args.is_empty() && args[0] == "help" {
            commands::help::cmd_help();
            0
        } else {
            run_command(args, trace_args_for_run, user_agent, backtrace).await
        }
    })
    .catch_unwind()
    .await
    {
        Ok(code) => code,
        Err(panic_info) => {
            backtracer::save_log(&trace_args, panic_info.as_ref());
            if backtrace {
                let _ = last_panic_detail().lock().map(|mut slot| slot.take());
            } else {
                eprintln!("エラーが発生したため終了しました。");
                eprintln!("詳細なエラーログは --backtrace オプションを付けて再度実行して下さい。");
            }
            127
        }
    };

    if let Some(start) = start {
        let elapsed = start.elapsed();
        eprintln!("実行時間 {:.1}秒", elapsed.as_secs_f64());
    }

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

async fn run_command(
    args: Vec<String>,
    trace_args: Vec<String>,
    user_agent: Option<String>,
    backtrace: bool,
) -> i32 {
    let cli = match Cli::try_parse_from(std::iter::once("narou".to_string()).chain(args)) {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(e.kind(), clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion) {
                logger::without_logging(|| print!("{e}"));
                return 0;
            }
            if let Some(message) = cli::parse_error_message(&e) {
                commands::log::report_error(&message);
                return 127;
            }
            if backtrace {
                eprintln!("{}", e);
            } else {
                let msg = format!("{}", e);
                for line in msg.lines().take(5) {
                    eprintln!("{}", line);
                }
            }
            return 127;
        }
    };

    let ua = user_agent.clone().or(cli.user_agent);
    logger::use_convert_log_postfix(matches!(&cli.command, Commands::Convert { .. }));

    // 中断した転送公開は他のライブラリ利用より先に回復する (client-transfer §11.2)。
    // `recover_startup` は DB シングルトンを初期化しないため、ストレージ方式を
    // 解決した `init_database` の後で呼ぶ。ライブラリを触らないコマンドは除外する。
    if narou_rs::db::narou_root_exists()
        && !matches!(
            &cli.command,
            Commands::Init { .. }
                | Commands::Version { .. }
                | Commands::Trace
                | Commands::Log { .. }
                | Commands::Alias { .. }
                | Commands::Login { .. }
                | Commands::Api { .. }
                | Commands::Db {
                    action: commands::db::DbAction::MigrateD1 { .. },
                }
        )
    {
        if let Err(error) = narou_rs::db::init_database() {
            eprintln!("Error initializing database: {error}");
            return 1;
        }
        if let Err(error) = narou_rs::native::transfer::recover_startup() {
            eprintln!("Error: {error}");
            return 1;
        }
        if let Err(error) = narou_rs::native::application::recover_removals() {
            eprintln!("Error recovering removals: {error}");
            return 1;
        }
    }
    // サイト定義は保存方式に応じて読み込む（SQLite モードではオブジェクトストア）。
    // 未初期化のディレクトリ (.narou/ が無い) には読み込む対象が無いので、警告を
    // 出さずに飛ばす。init はこの後で .narou/ を作る。
    if narou_rs::db::narou_root_exists()
        && !matches!(
            &cli.command,
            Commands::Db {
                action: commands::db::DbAction::MigrateD1 { .. },
            }
        )
        && let Err(error) =
            narou_rs::native::site_definitions::install_effective_site_settings().await
    {
        eprintln!("[WARN] サイト定義の読み込みに失敗しました: {error}");
    }


    match cli.command {
        Commands::Web {
            port,
            no_browser,
            hide_console,
        } => {
            commands::web::run_web_server(port, no_browser, hide_console).await;
            0
        }
        Commands::Author { action } => match commands::author::cmd_author(action).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Hidden { action } => match commands::hidden::cmd_hidden(action) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Virtual { action } => match commands::virtual_novel::cmd_virtual(action) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::EpubOrder {
            target,
            order,
            reset,
        } => match commands::epub_order::cmd_epub_order(&target, order.as_deref(), reset).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Download {
            targets,
            force,
            no_convert,
            freeze,
            remove,
            mail,
        } => {
            if targets.is_empty() && !std::io::stdin().is_terminal() {
                eprintln!("Usage: narou download <url|ncode|id>...");
                return 127;
            }
            commands::download::cmd_download(
                commands::download::DownloadOptions {
                    targets,
                    force,
                    no_convert,
                    freeze,
                    remove,
                    mail,
                    user_agent: ua,
                },
                &narou_rs::progress::console_sink(),
            )
            .await
        }
        Commands::Update {
            ids,
            force,
            no_convert,
            convert_only_new_arrival,
            gl,
            sort_by,
            ignore_all,
        } => {
            commands::update::cmd_update(
                commands::update::UpdateOptions {
                    ids,
                    force,
                    no_convert,
                    convert_only_new_arrival,
                    gl,
                    sort_by,
                    ignore_all,
                    user_agent: ua,
                },
                &narou_rs::progress::console_sink(),
            )
            .await;
            0
        }
        Commands::Csv { output, import } => {
            // CSV 取り込みは download コマンド経由で取得するため非同期側で処理する。
            commands::csv::cmd_csv(output.as_deref(), import.as_deref()).await
        }
        Commands::Illust {
            force,
            all,
            sub,
            targets,
        } => match sub {
            Some(resolved) => {
                let sub = match resolved {
                    cli::IllustSubcommand::Orphan => IllustSubcommand::Orphan,
                    cli::IllustSubcommand::Migrate => IllustSubcommand::Migrate,
                    cli::IllustSubcommand::FixExt => IllustSubcommand::FixExt,
                    cli::IllustSubcommand::Rebuild => IllustSubcommand::Rebuild,
                    cli::IllustSubcommand::S3Push => IllustSubcommand::S3Push,
                    cli::IllustSubcommand::S3Verify => IllustSubcommand::S3Verify,
                    cli::IllustSubcommand::S3Dedup => IllustSubcommand::S3Dedup,
                };
                commands::illust::cmd_illust(sub, &targets, force, all).await
            }
            None => {
                commands::help::display_command_help("illust");
                0
            }
        },
        other => run_sync_command(other, trace_args, backtrace),
    }
}

fn run_sync_command(command: Commands, trace_args: Vec<String>, backtrace: bool) -> i32 {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match command {
        Commands::Init {
            aozora_path,
            line_height,
        } => {
            if let Err(e) = commands::init::cmd_init(aozora_path.as_deref(), line_height) {
                eprintln!("Error initializing: {}", e);
                1
            } else {
                0
            }
        }
        Commands::Download { .. } | Commands::Update { .. } | Commands::Csv { .. } | Commands::Author { .. } | Commands::Hidden { .. } | Commands::Virtual { .. } | Commands::Illust { .. } | Commands::EpubOrder { .. } => {
            unreachable!()
        }
        Commands::Mail { targets, force } => {
            commands::mail::cmd_mail(
                commands::mail::MailOptions { targets, force },
                &narou_rs::progress::console_sink(),
            );
            0
        }
        Commands::Send {
            args,
            without_freeze,
            force,
            backup_bookmark,
            restore_bookmark,
        } => commands::send::cmd_send(
            commands::send::SendOptions {
                args,
                without_freeze,
                force,
                backup_bookmark,
                restore_bookmark,
            },
            &narou_rs::progress::console_sink(),
        ),
        Commands::Db { action } => match commands::db::cmd_db(action) {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("{}", e);
                127
            }
        },
        Commands::Backup { targets } => match commands::backup::cmd_backup(&targets) {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("{}", e);
                127
            }
        },
        Commands::Export { targets, output } => match commands::transfer_archive::cmd_export(
            &targets,
            output.as_deref(),
        ) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Import {
            archive,
            overwrite,
            skip: _,
        } => match commands::transfer_archive::cmd_import(&archive, overwrite) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },        Commands::Convert {
            targets,
            output,
            encoding,
            no_epub,
            no_mobi,
            no_strip,
            no_zip,
            make_zip,
            ignore_default,
            ignore_force,
            inspect,
            verbose,
            no_open,
        } => {
            if targets.is_empty() {
                eprintln!("Usage: narou convert <url|ncode|id>...");
                1
            } else {
                commands::convert::cmd_convert(commands::convert::ConvertOptions {
                    targets: &targets,
                    output: output.as_deref(),
                    encoding: encoding.as_deref(),
                    no_epub,
                    no_mobi,
                    no_strip,
                    no_zip,
                    make_zip,
                    inspect,
                    no_open,
                    verbose,
                    ignore_default,
                    ignore_force,
                    sink: narou_rs::progress::console_sink().as_ref(),
                });
                0
            }
        }
        Commands::Diff {
            target,
            view_diff_version,
            number,
            list,
            clean,
            all_clean,
            no_tool,
            history,
            show,
            restore,
            merge_from,
            merge_sections,
        } => commands::diff::cmd_diff(commands::diff::DiffOptions {
            target,
            view_diff_version,
            number: number.unwrap_or(1).max(1),
            list,
            clean,
            all_clean,
            no_tool,
            history,
            show,
            restore,
            merge_from,
            merge_sections,
        }),
        Commands::List {
            limit,
            latest,
            general_lastup,
            reverse,
            url,
            kind,
            site,
            author,
            filter,
            grep,
            tag,
            echo,
            sort_by,
            frozen,
            show_hidden,
        } => commands::manage::cmd_list(commands::manage::ListOptions {
            limit,
            latest,
            general_lastup,
            reverse,
            url,
            kind,
            site,
            author,
            filter,
            grep,
            tag,
            echo,
            sort_by,
            frozen,
            show_hidden,
        }),
        Commands::Tag {
            add,
            delete,
            color,
            clear,
            no_overwrite_color,
            targets,
        } => commands::manage::cmd_tag(commands::manage::TagOptions {
            add,
            delete,
            color,
            clear,
            no_overwrite_color,
            targets,
        }),
        Commands::Freeze {
            targets,
            list,
            on,
            off,
        } => {
            commands::manage::cmd_freeze(&targets, list, on, off);
            0
        }
        Commands::Remove {
            targets,
            yes,
            with_file,
            all_ss,
        } => commands::manage::cmd_remove(&targets, yes, with_file, all_ss),
        Commands::Setting {
            args,
            list,
            all,
            burn,
        } => {
            commands::setting::cmd_setting(&args, list, all, burn);
            0
        }
        Commands::Alias { args, list } => commands::alias::cmd_alias(&args, list),
        Commands::Folder { targets, no_open } => commands::folder::cmd_folder(&targets, no_open),
        Commands::Browser { targets, vote } => commands::browser::cmd_browser(&targets, vote),
        Commands::Clean {
            targets,
            force,
            dry_run,
            all,
        } => commands::clean::cmd_clean(&targets, force, dry_run, all),
        Commands::Inspect { targets } => commands::inspect::cmd_inspect(&targets),
        Commands::Trace => match commands::trace::cmd_trace() {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("{}", e);
                127
            }
        },
        Commands::Log {
            path,
            num,
            tail,
            source_convert,
        } => match commands::log::cmd_log(path.as_deref(), num, tail, source_convert) {
            Ok(_) => 0,
            Err(e) => {
                commands::log::report_error(&e);
                127
            }
        },
        Commands::Version { more } => {
            commands::version::cmd_version(more);
            0
        }
        Commands::Login { action } => match commands::login::cmd_login(action) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Api { action } => match commands::api::cmd_api(action) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{}", e);
                1
            }
        },
        Commands::Web { .. } => unreachable!(),
    }));

    match result {
        Ok(code) => code,
        Err(panic_info) => {
            backtracer::save_log(&trace_args, panic_info.as_ref());
            if backtrace {
                let _ = last_panic_detail().lock().map(|mut slot| slot.take());
            } else {
                eprintln!("エラーが発生したため終了しました。");
                eprintln!("詳細なエラーログは --backtrace オプションを付けて再度実行して下さい。");
            }
            127
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_stdin_targets;

    #[test]
    fn parse_stdin_targets_splits_piped_ids_like_ruby_argv() {
        assert_eq!(
            parse_stdin_targets("3 2\r\n1\t4\n"),
            vec!["3", "2", "1", "4"]
        );
    }
}
