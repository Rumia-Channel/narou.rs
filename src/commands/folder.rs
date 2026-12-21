use std::path::PathBuf;

use narou_rs::compat::open_directory;
use narou_rs::db;
use narou_rs::db::paths::novel_dir_for_record;

use super::download;
use super::help;
use super::log;

pub fn cmd_folder(targets: &[String], no_open: bool) -> i32 {
    match cmd_folder_inner(targets, no_open) {
        Ok(()) => 0,
        Err(err) => {
            log::report_error(&err);
            1
        }
    }
}

fn cmd_folder_inner(targets: &[String], no_open: bool) -> Result<(), String> {
    db::init_database().map_err(|e| e.to_string())?;

    if targets.is_empty() {
        help::display_command_help("folder");
        return Ok(());
    }

    let expanded = download::tagname_to_ids(targets);
    for target in expanded {
        let dir = match resolve_novel_dir(&target) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                log::report_error(&format!("{} は存在しません", target));
                continue;
            }
            Err(error) => {
                log::report_error(&error);
                continue;
            }
        };
        if !dir.is_dir() {
            log::report_error(&format!(
                "保存フォルダがありません: {} (SQLite の実ファイル保存を無効にしている場合は narou db export-yaml --in-place で復元できます)",
                dir.display()
            ));
            continue;
        }

        // Ruby は open の有無に関わらずパスを表示する (folder.rb: `puts dir`)。
        if !no_open {
            open_directory(&dir, None);
        }
        println!("{}", dir.display());
    }

    Ok(())
}

fn resolve_novel_dir(target: &str) -> Result<Option<PathBuf>, String> {
    let Some(id) = super::resolve_target_to_id(target).map_err(|error| error.to_string())? else { return Ok(None); };
    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    let Some(record) = novels.get_current_sync(id.into()).map_err(|error| error.to_string())? else { return Ok(None); };
    let archive_root = narou_rs::db::with_database(|db| Ok(db.archive_root().to_path_buf()))
        .unwrap_or_else(|_| PathBuf::from(narou_rs::downloader::ARCHIVE_ROOT_DIR));
    Ok(Some(novel_dir_for_record(&archive_root, &record)))
}
