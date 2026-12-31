use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use encoding_rs::{Encoding, UTF_8};
use narou_rs::application::messages::{self, MessageSink, Stream};
use narou_rs::converter::NovelConverter;
use narou_rs::converter::settings::NovelSettings;
use narou_rs::converter::user_converter::UserConverter;
use narou_rs::db::inventory::Inventory;
use narou_rs::progress::{CliProgress, WebProgress, is_web_mode};
use narou_rs::termcolor::bold_colored;
use regex::Regex;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::resolve_target_to_id;

/// Shared switches and IO handles for one `narou convert` run.
#[derive(Clone, Copy)]
pub struct ConvertOptions<'a> {
    pub targets: &'a [String],
    pub output: Option<&'a str>,
    pub encoding: Option<&'a str>,
    pub no_epub: bool,
    pub no_mobi: bool,
    pub no_strip: bool,
    pub no_zip: bool,
    pub make_zip: bool,
    pub inspect: bool,
    pub no_open: bool,
    pub verbose: bool,
    pub ignore_default: bool,
    pub ignore_force: bool,
    pub sink: &'a dyn MessageSink,
}

pub fn cmd_convert(options: ConvertOptions<'_>) {
    let ConvertOptions {
        targets,
        output,
        encoding,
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
        sink,
    } = options;
    if let Err(e) = narou_rs::db::init_database() {
        sink.emit(Stream::Stderr, &messages::init_db_error(e));
        std::process::exit(1);
    }

    // Web UI から起動された変換 (子プロセス) では、`webui.debug-mode` が ON
    // なら挿絵のローカライズや EPUB 組立の内訳を Web コンソールへ流す。
    narou_rs::application::debug::set_enabled(
        is_web_mode() && narou_rs::compat::load_local_setting_bool("webui.debug-mode"),
    );

    let multi = CliProgress::multi();
    let multi_clone = multi.clone();
    let mut first_output_dir = None;
    let output_parts = output.map(split_output_name);
    let _ = no_strip;
    let SelectedDevices {
        devices: selected_devices,
        explicit_device,
    } = match resolve_selected_devices(make_zip, sink) {
        Ok(selected) => selected,
        Err(()) => return,
    };
    let encoding = match normalize_text_file_encoding_name(encoding) {
        Ok(encoding) => encoding,
        Err(message) => {
            sink.emit(Stream::Stdout, message);
            return;
        }
    };

    for selected_device in selected_devices {
        let output_device = effective_convert_device(selected_device, no_epub, no_mobi, no_zip);
        let copy_device = effective_copy_device(selected_device, output_device);
        let create_ibunko_side_epub = matches!(
            selected_device,
            Some(narou_rs::converter::device::Device::Ibunko)
        ) && !no_epub
            && matches!(
                output_device,
                Some(narou_rs::converter::device::Device::Ibunko)
            );

        if let Some(device) = selected_device {
            sink.emit(
                Stream::Stdout,
                &bold_colored(
                    &messages::convert::converting_for(device.display_name()),
                    "magenta",
                ),
            );
        }

        let total_count = targets.len();
        let mut completed_count = 0usize;
        sink.emit(
            Stream::Stdout,
            &messages::convert::convert_started(total_count),
        );

        for (index, target) in targets.iter().enumerate() {
            if index > 0 {
                sink.emit(Stream::Stdout, &messages::separator());
            }
            sink.emit(
                Stream::Stdout,
                &messages::convert::processing(index + 1, total_count, target),
            );
            let output_filename = output_parts.as_ref().map(|(basename, ext)| {
                build_output_filename(
                    basename,
                    ext,
                    if targets.len() > 1 {
                        Some(index + 1)
                    } else {
                        None
                    },
                )
            });

            let target_path = Path::new(target);
            let text_target = match classify_convert_target(target) {
                Ok(text_target) => text_target,
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
            };
            if text_target {
                if convert_text_target(TextConvertContext {
                    target,
                    target_path,
                    output_filename: output_filename.as_deref(),
                    encoding: encoding.as_deref(),
                    inspect,
                    ignore_default,
                    ignore_force,
                    selected_device,
                    explicit_device,
                    output_device,
                    copy_device,
                    create_ibunko_side_epub,
                    no_strip,
                    verbose,
                    first_output_dir: &mut first_output_dir,
                    sink,
                }) {
                    completed_count += 1;
                    sink.emit(Stream::Stdout, &messages::convert::completed(index + 1, total_count, target));
                }
                continue;
            }

            let id = match resolve_target_to_id(target) {
                Ok(Some(id)) => id,
                Ok(None) => {
                    sink.emit(Stream::Stdout, &messages::target_missing(target));
                    continue;
                }
                Err(error) => {
                    sink.emit(Stream::Stdout, &messages::indented_error(error));
                    continue;
                }
            };
            let write = match conversion_origin(id) {
                Ok(write) => write,
                Err(error) => { sink.emit(Stream::Stdout, &error); continue; }
            };
            let _lock = match narou_rs::compat::NovelLockGuard::acquire(Some(id)) {
                Ok(lock) => lock,
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
            };


            if let Err(err) = narou_rs::title::sync_title_projection(&write, id) {
                sink.emit(Stream::Stdout, &messages::indented_error(err));
                continue;
            }

            let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
            let record = match novels.get_current_sync(id.into()) {
                Ok(Some(record)) => record,
                Ok(None) => {
                    sink.emit(Stream::Stdout, &messages::convert::id_missing(id));
                    continue;
                }
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
            };
            let novel_dir = match novel_directory(&record) {
                Ok(path) => path,
                Err(error) => { sink.emit(Stream::Stdout, &error); continue; }
            };
            let dc_subjects = match load_dc_subjects_for_novel(&record) {
                Ok(subjects) => subjects,
                Err(error) => { sink.emit(Stream::Stdout, &error); None }
            };
            if record
                .ncode
                .as_deref()
                .is_some_and(narou_rs::virtual_novel::is_virtual_ncode)
            {
                let members = match narou_rs::native::virtual_novel::load() {
                    Ok(all) => all.get(id).map(|members| members.to_vec()),
                    Err(err) => {
                        sink.emit(Stream::Stdout, &messages::indented_error(err));
                        continue;
                    }
                };
                let Some(members) = members else {
                    sink.emit(
                        Stream::Stdout,
                        &messages::indented_error(narou_rs::error::NarouError::Database(
                            format!("バーチャル小説 vs_{id} のメンバーがありません"),
                        )),
                    );
                    continue;
                };
                match narou_rs::native::virtual_novel::convert_virtual(
                    &write,
                    id,
                    &record,
                    &members,
                    output_device,
                    no_strip,
                    verbose,
                ) {
                    Ok(path) => {
                        let snapshot = match narou_rs::native::materialization::snapshot_with_origin(&novel_dir, &write) {
                            Ok(snapshot) => snapshot,
                            Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
                        };
                        let private_output = match private_output_path(&path, &novel_dir, snapshot.path()) {
                            Ok(path) => path,
                            Err(error) => { sink.emit(Stream::Stdout, &error); continue; }
                        };
                        if apply_dc_subjects_if_needed(&private_output, dc_subjects.as_deref(), sink)
                            && let Err(error) = publish_generated_file(&write, &private_output, &novel_dir, snapshot.path()) {
                            sink.emit(Stream::Stdout, &error); continue;
                        }
                        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                            sink.emit(Stream::Stdout, &messages::convert::output_written(name));
                        }
                        if path.to_string_lossy().to_ascii_lowercase().ends_with(".epub") {
                            sink.emit(
                                Stream::Stdout,
                                &bold_colored(messages::convert::epub_written(), "green"),
                            );
                        }
                        if first_output_dir.is_none() {
                            first_output_dir = path.parent().map(Path::to_path_buf);
                        }
                        if let Err(err) = print_copy_to_result(
                            &private_output.display().to_string(),
                            copy_device,
                            id,
                            sink,
                        ) {
                            sink.emit(Stream::Stdout, &err);
                        }
                        completed_count += 1;
                        sink.emit(
                            Stream::Stdout,
                            &messages::convert::completed(index + 1, total_count, target),
                        );
                    }
                    Err(err) => {
                        sink.emit(
                            Stream::Stdout,
                            &messages::convert::item_error(index + 1, total_count, target, err),
                        );
                    }
                }
                continue;
            }
            let (title, author) = (record.title.clone(), record.author.clone());
            let (input_snapshot, settings) = match narou_rs::native::materialization::conversion_snapshot_with_origin(&novel_dir, &write, None, |path| {
                let mut settings = NovelSettings::load_for_novel_with_options(id, &title, &author, path, ignore_force, ignore_default)?;
                if let Some(filename) = &output_filename { settings.output_filename = filename.clone(); }
                apply_device_related_settings(&mut settings, selected_device, explicit_device);
                let selection = narou_rs::native::materialization::ConversionInputSelection {
                    illustrations: settings.enable_illust,
                    cover: create_ibunko_side_epub || output_device.is_some_and(|device| device != narou_rs::converter::device::Device::Text),
                };
                Ok((settings, selection))
            }) {
                Ok(inputs) => inputs,
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
            };

            // The converter snapshots inputs privately; never restore temporary
            // inputs into the canonical directory and delete them afterwards.
            let progress: Box<dyn narou_rs::progress::ProgressReporter> = if is_web_mode() {
                Box::new(WebProgress::new("convert"))
            } else {
                Box::new(CliProgress::with_multi(
                    &format!("Convert {}", title),
                    multi_clone.clone(),
                ))
            };

            let include_illust = settings.enable_illust;
            let converter = if let Some(user_converter) = UserConverter::load_with_title(input_snapshot.path(), &title) {
                NovelConverter::try_with_user_converter(settings, user_converter)
            } else {
                NovelConverter::try_new(settings)
            };
            let mut converter = match converter {
                Ok(converter) => converter,
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); continue; }
            };
            if let Err(error) = converter.set_write_guard(write.clone()) {
                sink.emit(Stream::Stdout, &messages::indented_error(error));
                continue;
            }
            converter.set_progress(progress);
            converter.set_display_inspector(inspect);

            let result = match output_device {
                Some(device) => converter
                    .convert_novel_by_id_with_device(id, input_snapshot.path(), device, no_strip, verbose)
                    .map(|path| path.display().to_string()),
                None => converter.convert_novel_by_id(id, input_snapshot.path()),
            };

            match result {
                Ok(output_path) => {
                    let private_output = match private_output_path(Path::new(&output_path), &novel_dir, input_snapshot.path()) {
                        Ok(path) => path,
                        Err(error) => { sink.emit(Stream::Stdout, &error); continue; }
                    };
                    if create_ibunko_side_epub {
                        match create_ibunko_epub_output(
                            &private_output,
                            narou_rs::converter::device::Device::Epub,
                            include_illust,
                            verbose,
                        ) {
                            Ok(Some(epub_path)) => {
                                apply_dc_subjects_if_needed(
                                    &epub_path,
                                    dc_subjects.as_deref(),
                                    sink,
                                );
                                if let Err(error) = publish_generated_file(&write, &epub_path, &novel_dir, input_snapshot.path()) {
                                    sink.emit(Stream::Stdout, &error); continue;
                                }
                                if let Some(fname) = epub_path.file_name().and_then(|n| n.to_str())
                                {
                                    sink.emit(
                                        Stream::Stdout,
                                        &messages::convert::output_written(fname),
                                    );
                                }
                                sink.emit(
                                    Stream::Stdout,
                                    &bold_colored(messages::convert::epub_written(), "green"),
                                );
                            }
                            Ok(None) => {}
                            Err(err) => {
                                sink.emit(Stream::Stdout, &err);
                            }
                        }
                    }
                    let output_lower = output_path.to_ascii_lowercase();
                    if let Some(fname) =
                        Path::new(&output_path).file_name().and_then(|n| n.to_str())
                    {
                        sink.emit(Stream::Stdout, &messages::convert::output_written(fname));
                    }
                    if output_lower.ends_with(".mobi") || output_lower.ends_with(".azw3") {
                        sink.emit(
                            Stream::Stdout,
                            &bold_colored(messages::convert::mobi_written(), "green"),
                        );
                    } else if output_lower.ends_with(".epub")
                        || output_lower.ends_with(".kepub.epub")
                    {
                        sink.emit(
                            Stream::Stdout,
                            &bold_colored(messages::convert::epub_written(), "green"),
                        );
                    }
                    if apply_dc_subjects_if_needed(&private_output, dc_subjects.as_deref(), sink)
                        && let Err(error) = publish_generated_file(&write, &private_output, &novel_dir, input_snapshot.path()) {
                        sink.emit(Stream::Stdout, &error); continue;
                    }
                    if first_output_dir.is_none() {
                        first_output_dir = std::path::Path::new(&output_path)
                            .parent()
                            .map(|path| path.to_path_buf());
                    }
                    if let Err(err) = print_copy_to_result(&private_output.display().to_string(), copy_device, id, sink) {
                        sink.emit(Stream::Stdout, &err);
                    }
                    if output_path.to_ascii_lowercase().ends_with(".zip")
                        && let Err(err) = print_copy_zip_to_result(&private_output.display().to_string(), sink)
                    {
                        sink.emit(Stream::Stdout, &err);
                    }
                    if let Some(device) = copy_device
                        && let Err(err) = print_send_result(&private_output.display().to_string(), device)
                    {
                        sink.emit(Stream::Stdout, &err);
                    }
                    print_inspection_output(&mut converter, sink);
                    completed_count += 1;
                    sink.emit(
                        Stream::Stdout,
                        &messages::convert::completed(index + 1, total_count, target),
                    );
                }
                Err(e) => {
                    sink.emit(
                        Stream::Stdout,
                        &messages::convert::item_error(index + 1, total_count, target, e),
                    );
                }
            }
        }

        sink.emit(
            Stream::Stdout,
            &messages::convert::convert_finished(completed_count, total_count),
        );
    }

    drop(multi);

    if !no_open
        && !narou_rs::compat::load_local_setting_bool("convert.no-open")
        && let Some(dir) = first_output_dir
    {
        narou_rs::compat::open_directory(&dir, Some("小説の保存フォルダを開きますか"));
    }
}

fn conversion_origin(id: i64) -> Result<narou_rs::application::novel_access::NovelWriteGuard, String> {
    let Some(raw) = std::env::var_os("NAROU_RS_WRITE_ORIGIN") else {
        return narou_rs::native::materialization::capture_write_for_id(id).map_err(|error| error.to_string());
    };
    let raw = raw.to_str().ok_or_else(|| "queued conversion origin is not UTF-8".to_string())?;
    let origin: narou_rs::application::novel_access::AccessOrigin = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    let stores = narou_rs::native::object_store::NativeStores::for_current_root().map_err(|error| error.to_string())?;
    let write = narou_rs::native::materialization::block_on(narou_rs::application::novel_access::NovelWriteGuard::resume(stores.objects, Some(stores.assets), &origin)).map_err(|error| error.to_string())?;
    let record = narou_rs::native::novel_repository::NativeNovelRepository::new().get_current_sync(id.into())
        .map_err(|error| error.to_string())?.ok_or_else(|| format!("ID: {id}"))?;
    let keys = narou_rs::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory).map_err(|error| error.to_string())?;
    if write.prefix().as_ref() != keys.prefix().as_ref() { return Err("queued conversion origin changed its novel namespace".into()); }
    Ok(write)
}

fn novel_directory(record: &narou_rs::db::NovelRecord) -> Result<PathBuf, String> {
    let root = narou_rs::db::with_database(|database| Ok(database.archive_root().to_path_buf())).map_err(|error| error.to_string())?;
    Ok(narou_rs::db::novel_dir_for_record(&root, record))
}

fn private_output_path(output: &Path, directory: &Path, snapshot: &Path) -> Result<PathBuf, String> {
    if let Ok(relative) = output.strip_prefix(directory) {
        return Ok(snapshot.join(relative));
    }
    // On Windows the canonical novel directory is resolved with the on-disk
    // case, while `directory` keeps the CWD spelling: a case-sensitive
    // `strip_prefix` then fails even for an exact match. Retry on resolved
    // forms before treating the output as foreign.
    let resolved_dir = std::fs::canonicalize(directory);
    let resolved_output = std::fs::canonicalize(output);
    if let (Ok(resolved_dir), Ok(resolved_output)) = (resolved_dir, resolved_output)
        && let Ok(relative) = resolved_output.strip_prefix(&resolved_dir)
    {
        return Ok(snapshot.join(relative));
    }
    narou_rs::application::novel_access::require_private_path(output).map_err(|error| error.to_string())?;
    Ok(output.to_path_buf())
}

fn publish_generated_file(write: &narou_rs::application::novel_access::NovelWriteGuard, source: &Path, directory: &Path, snapshot: &Path) -> Result<PathBuf, String> {
    match source.strip_prefix(snapshot) {
        Ok(relative) => {
            let destination = directory.join(relative);
            narou_rs::native::materialization::publish_file(write, source, &destination).map_err(|error| error.to_string())?;
            Ok(destination)
        }
        Err(_) => { narou_rs::application::novel_access::require_private_path(source).map_err(|error| error.to_string())?; Ok(source.to_path_buf()) }
    }
}

/// Everything [`convert_text_target`] needs for one text-file conversion:
/// per-target naming plus the run-wide device/flag plan computed once per
/// selected device in [`cmd_convert`].
struct TextConvertContext<'a> {
    target: &'a str,
    target_path: &'a Path,
    output_filename: Option<&'a str>,
    encoding: Option<&'a str>,
    inspect: bool,
    ignore_default: bool,
    ignore_force: bool,
    selected_device: Option<narou_rs::converter::device::Device>,
    /// 端末を明示指定した変換か (`convert.multi-device` / Web の端末指定 /
    /// `--make-zip`)。通常の `device` 設定による変換では `default.*` /
    /// `force.*` / setting.ini の優先順位をそのまま使う (issue #42)。
    explicit_device: bool,
    output_device: Option<narou_rs::converter::device::Device>,
    copy_device: Option<narou_rs::converter::device::Device>,
    create_ibunko_side_epub: bool,
    no_strip: bool,
    verbose: bool,
    first_output_dir: &'a mut Option<PathBuf>,
    sink: &'a dyn MessageSink,
}

struct TextFileWorkspace {
    source: PathBuf,
    archive: PathBuf,
    input: Option<narou_rs::native::materialization::NativeMutationSnapshot>,
    output: Option<narou_rs::native::materialization::NativeMutationSnapshot>,
}

impl TextFileWorkspace {
    fn begin(target: &Path, output_filename: Option<&str>) -> Result<Self, String> {
        use narou_rs::native::materialization::NativeMutationSnapshot;
        let input_origin = NativeMutationSnapshot::origin_for_path(target).map_err(|error| error.to_string())?;
        let input_directory = input_origin.as_ref().map(|(write, _)| {
            narou_rs::native::materialization::directory_for_origin(write)
        }).transpose().map_err(|error| error.to_string())?;
        let requested = text_output_archive_path(target, output_filename);
        let requested = if requested.as_os_str().is_empty() {
            std::env::current_dir().map_err(|error| error.to_string())?
        } else if !narou_rs::application::novel_access::is_private_path(&requested).map_err(|error| error.to_string())? {
            let archive = narou_rs::db::with_database(|database| Ok(database.archive_root().to_path_buf())).map_err(|error| error.to_string())?;
            narou_rs::db::paths::ensure_within_archive_root(&requested, &archive).map_err(|error| error.to_string())?
        } else {
            std::fs::canonicalize(requested).map_err(|error| error.to_string())?
        };
        let shared = input_directory.as_ref().and_then(|directory| requested.strip_prefix(directory).ok().map(Path::to_path_buf));
        // Admit both canonical owners before any body copy or rendering.
        let output_origin = if shared.is_some() { None } else {
            NativeMutationSnapshot::origin_for_path(&requested).map_err(|error| error.to_string())?
        };
        let input = match input_origin {
            Some((write, relative)) => {
                let directory = narou_rs::native::materialization::directory_for_origin(&write).map_err(|error| error.to_string())?;
                Some((NativeMutationSnapshot::begin_with_origin(&directory, write).map_err(|error| error.to_string())?, relative))
            }
            None => None,
        };
        let source = match &input {
            Some((snapshot, relative)) => snapshot.path().join(relative),
            None => std::fs::canonicalize(target).map_err(|error| error.to_string())?,
        };
        let (output, archive) = match shared {
            Some(relative) => (None, input.as_ref().expect("shared original input").0.path().join(relative)),
            None => match output_origin {
                Some((write, relative)) => {
                    let directory = narou_rs::native::materialization::directory_for_origin(&write).map_err(|error| error.to_string())?;
                    let snapshot = NativeMutationSnapshot::begin_with_origin(&directory, write).map_err(|error| error.to_string())?;
                    let path = snapshot.path().join(relative);
                    (Some(snapshot), path)
                }
                None => (None, requested),
            },
        };
        Ok(Self { source, archive, input: input.map(|(snapshot, _)| snapshot), output })
    }

    fn publish(&self, source: &Path) -> Result<PathBuf, String> {
        if self.input.is_some() && source == self.source {
            return Err("変換結果で元のテキストファイルを置き換えることはできません。別の出力名を指定してください".into());
        }
        for snapshot in self.output.iter().chain(self.input.iter()) {
            if let Ok(relative) = source.strip_prefix(snapshot.path()) {
                let destination = snapshot.canonical_directory().join(relative);
                narou_rs::native::materialization::publish_file(snapshot.origin(), source, &destination)
                    .map_err(|error| error.to_string())?;
                return Ok(destination);
            }
        }
        narou_rs::application::novel_access::require_private_path(source).map_err(|error| error.to_string())?;
        Ok(source.to_path_buf())
    }
}

/// 変換対象が「テキストファイル」として扱うべきかを判定する。
///
/// URL (`://` を含む) はファイルシステムへ問い合わせず、そのまま小説の
/// 対象として扱う。Windows では `https://...` を `metadata` に渡すと
/// 予約名や不正文字の判定で `ERROR_INVALID_NAME` (os error 123 →
/// `ErrorKind::InvalidFilename`) が返り、利用者には変換前にエラーとして
/// 表示されてしまうため。`InvalidInput` も同じ理由 (Unix の NUL 等) で
/// 非テキスト扱いにする。存在しない `.txt` はアーカイブ配下 (`is_private_path`
/// が `false`) であればテキスト変換経路へ渡し、アーカイブ外のパスは小説の
/// 対象として解決させる。それ以外の IO エラーは `Err` で利用者へ表面化させる。
fn classify_convert_target(target: &str) -> std::io::Result<bool> {
    let target_path = Path::new(target);
    if target.contains("://") {
        return Ok(false);
    }
    match std::fs::metadata(target_path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if target_path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("txt")) {
                match narou_rs::application::novel_access::is_private_path(target_path) {
                    Ok(private) => Ok(!private),
                    Err(error) => Err(std::io::Error::other(error.to_string())),
                }
            } else { Ok(false) }
        }
        Err(error) if is_non_text_metadata_error(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// 対象名がその OS のファイル名として不正なときのエラーか。
///
/// `InvalidInput` は Unix での NUL 等、`InvalidFilename` は Windows の
/// os error 123 (`ERROR_INVALID_NAME`) に対応する。`NotFound` はここに
/// 含めない (存在しない `.txt` はテキストとして変換する)。
fn is_non_text_metadata_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidFilename
    )
}

fn convert_text_target(ctx: TextConvertContext<'_>) -> bool {
    let TextConvertContext {
        target,
        target_path,
        output_filename,
        encoding,
        inspect,
        ignore_default,
        ignore_force,
        selected_device,
        explicit_device,
        output_device,
        copy_device,
        create_ibunko_side_epub,
        no_strip,
        verbose,
        first_output_dir,
        sink,
    } = ctx;
    let workspace = match TextFileWorkspace::begin(target_path, output_filename) {
        Ok(workspace) => workspace,
        Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); return false; }
    };
    let text = match read_text_file(&workspace.source, encoding) {
        Ok(text) => text,
        Err(message) => {
            for line in message.lines() {
                sink.emit(Stream::Stdout, line);
            }
            return false;
        }
    };

    let archive_path = &workspace.archive;
    let source_name = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(target)
        .to_string();
    let mut settings = match NovelSettings::create_for_text_file_with_options(
        archive_path, &source_name, ignore_force, ignore_default,
    ) {
        Ok(settings) => settings,
        Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); return false; }
    };
    if let Some(output_filename) = output_filename {
        settings.output_filename = output_filename.to_string();
    }
    apply_device_related_settings(&mut settings, selected_device, explicit_device);
    let include_illust = settings.enable_illust;

    let converter = if let Some(user_converter) = UserConverter::load_with_title(archive_path, &source_name) {
        NovelConverter::try_with_user_converter(settings, user_converter)
    } else {
        NovelConverter::try_new(settings)
    };
    let mut converter = match converter {
        Ok(converter) => converter,
        Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); return false; }
    };
    converter.set_display_inspector(inspect);

    let result = match output_device {
        Some(device) => converter.convert_text_file_with_device(&text, device, no_strip, verbose),
        None => converter.convert_text_file(&text),
    };

    match result {
        Ok(output_path) => {
            let published = match workspace.publish(Path::new(&output_path)) {
                Ok(path) => path,
                Err(error) => { sink.emit(Stream::Stdout, &messages::indented_error(error)); return false; }
            };
            if create_ibunko_side_epub {
                match create_ibunko_epub_output(
                    Path::new(&output_path),
                    narou_rs::converter::device::Device::Epub,
                    include_illust,
                    verbose,
                ) {
                    Ok(Some(epub_path)) => {
                        if let Err(error) = workspace.publish(&epub_path) {
                            sink.emit(Stream::Stdout, &messages::indented_error(error));
                            return false;
                        }
                        if let Some(fname) = epub_path.file_name().and_then(|n| n.to_str()) {
                            sink.emit(Stream::Stdout, &messages::convert::output_written(fname));
                        }
                        sink.emit(
                            Stream::Stdout,
                            &bold_colored(messages::convert::epub_written(), "green"),
                        );
                    }
                    Ok(None) => {}
                    Err(err) => {
                        sink.emit(Stream::Stdout, &err);
                        return false;
                    }
                }
            }
            let output_lower = output_path.to_ascii_lowercase();
            if let Some(fname) = Path::new(&output_path).file_name().and_then(|n| n.to_str()) {
                sink.emit(Stream::Stdout, &messages::convert::output_written(fname));
            }
            if output_lower.ends_with(".mobi") || output_lower.ends_with(".azw3") {
                sink.emit(
                    Stream::Stdout,
                    &bold_colored(messages::convert::mobi_written(), "green"),
                );
            } else if output_lower.ends_with(".epub") || output_lower.ends_with(".kepub.epub") {
                sink.emit(
                    Stream::Stdout,
                    &bold_colored(messages::convert::epub_written(), "green"),
                );
            }
            if first_output_dir.is_none() {
                *first_output_dir = published.parent().map(Path::to_path_buf);
            }
            if let Err(err) = print_copy_to_result(&output_path, copy_device, 0, sink) {
                sink.emit(Stream::Stdout, &err);
            }
            if output_path.to_ascii_lowercase().ends_with(".zip")
                && let Err(err) = print_copy_zip_to_result(&output_path, sink)
            {
                sink.emit(Stream::Stdout, &err);
            }
            if let Some(device) = copy_device
                && let Err(err) = print_send_result(&output_path, device)
            {
                sink.emit(Stream::Stdout, &err);
            }
            print_inspection_output(&mut converter, sink);
            true
        }
        Err(e) => {
            sink.emit(Stream::Stdout, &messages::indented_error(e));
            false
        }
    }
}

fn effective_convert_device(
    selected_device: Option<narou_rs::converter::device::Device>,
    no_epub: bool,
    no_mobi: bool,
    no_zip: bool,
) -> Option<narou_rs::converter::device::Device> {
    match selected_device {
        Some(narou_rs::converter::device::Device::Ibunko) => {
            if !no_zip {
                Some(narou_rs::converter::device::Device::Ibunko)
            } else if !no_epub {
                Some(narou_rs::converter::device::Device::Epub)
            } else {
                None
            }
        }
        _ if no_epub => None,
        Some(narou_rs::converter::device::Device::Mobi) if no_mobi => {
            Some(narou_rs::converter::device::Device::Epub)
        }
        other => other,
    }
}

/// 変換で使う端末の一覧と、端末由来の設定を適用するか。
struct SelectedDevices {
    devices: Vec<Option<narou_rs::converter::device::Device>>,
    /// 端末を明示指定した変換か。Ruby 版は `convert.multi-device` のときだけ
    /// `Device::RELATED_VARIABLES` を適用し、`device` 設定から読んだ通常の
    /// 変換では `default.*` / `force.*` / setting.ini の優先順位を守る。
    /// ここを常に true にすると `enable_half_indent_bracket` の利用者設定を
    /// 端末設定で上書きしてしまう (issue #42)。
    explicit_device: bool,
}

fn resolve_selected_devices(
    make_zip: bool,
    sink: &dyn MessageSink,
) -> std::result::Result<SelectedDevices, ()> {
    if make_zip {
        return Ok(SelectedDevices {
            devices: vec![Some(narou_rs::converter::device::Device::Ibunko)],
            explicit_device: true,
        });
    }

    if let Some(device) = load_web_worker_device_override() {
        return Ok(SelectedDevices {
            devices: vec![device],
            explicit_device: true,
        });
    }
    if narou_rs::compat::device_outputs_disabled_in_runtime() {
        return Ok(SelectedDevices {
            devices: vec![None],
            explicit_device: false,
        });
    }

    let Some(raw) = narou_rs::compat::load_local_setting_string("convert.multi-device") else {
        return Ok(SelectedDevices {
            devices: vec![narou_rs::compat::current_device()],
            explicit_device: false,
        });
    };

    let mut devices = Vec::new();
    for name in raw.split(',').map(str::trim) {
        if name.is_empty() {
            continue;
        }
        let parsed = parse_device_name(name);
        if let Some(device) = parsed {
            devices.push(Some(device));
        } else {
            sink.emit(
                Stream::Stdout,
                &messages::convert::invalid_device_name(name),
            );
        }
    }

    if devices.is_empty() {
        sink.emit(Stream::Stdout, messages::convert::no_valid_devices());
        return Err(());
    }

    if let Some(index) = devices
        .iter()
        .position(|device| matches!(device, Some(narou_rs::converter::device::Device::Mobi)))
    {
        let kindle = devices.remove(index);
        devices.insert(0, kindle);
    }

    Ok(SelectedDevices {
        devices,
        explicit_device: true,
    })
}

fn load_web_worker_device_override() -> Option<Option<narou_rs::converter::device::Device>> {
    let raw = std::env::var("NAROU_RS_WEB_DEVICE").ok()?;
    parse_web_worker_device_name(&raw)
}

fn parse_device_name(name: &str) -> Option<narou_rs::converter::device::Device> {
    match name.trim().to_ascii_lowercase().as_str() {
        "kindle" => Some(narou_rs::converter::device::Device::Mobi),
        "kobo" => Some(narou_rs::converter::device::Device::Kobo),
        "epub" => Some(narou_rs::converter::device::Device::Epub),
        "ibunko" => Some(narou_rs::converter::device::Device::Ibunko),
        "reader" => Some(narou_rs::converter::device::Device::Reader),
        "ibooks" => Some(narou_rs::converter::device::Device::Ibooks),
        _ => None,
    }
}

fn parse_web_worker_device_name(name: &str) -> Option<Option<narou_rs::converter::device::Device>> {
    if name.trim().eq_ignore_ascii_case("text") {
        Some(None)
    } else {
        parse_device_name(name).map(Some)
    }
}

fn effective_copy_device(
    selected_device: Option<narou_rs::converter::device::Device>,
    output_device: Option<narou_rs::converter::device::Device>,
) -> Option<narou_rs::converter::device::Device> {
    output_device?;
    match (selected_device, output_device) {
        (
            Some(narou_rs::converter::device::Device::Ibunko),
            Some(narou_rs::converter::device::Device::Epub),
        ) => None,
        _ => selected_device,
    }
}

/// 端末を明示指定した変換 (`convert.multi-device` / Web の端末指定 /
/// `--make-zip`) にだけ、Ruby 版 `Command::Convert#change_settings` と同じ
/// 端末由来の設定を適用する。
///
/// 通常の変換 (端末設定から選ばれた `device`) では何もしない。`device` を
/// 変えた時点で `narou setting device=` が `default.enable_half_indent_bracket`
/// を保存しており、変換時は `force.*` > setting.ini > `default.*` の順で
/// 解決されるため、ここで上書きすると利用者の設定を無視してしまう。
fn apply_device_related_settings(
    settings: &mut NovelSettings,
    device: Option<narou_rs::converter::device::Device>,
    explicit_device: bool,
) {
    if !explicit_device {
        return;
    }
    let Some(device) = device else {
        return;
    };
    settings.enable_half_indent_bracket =
        matches!(device, narou_rs::converter::device::Device::Mobi);
}

fn create_ibunko_epub_output(
    primary_output_path: &Path,
    epub_device: narou_rs::converter::device::Device,
    include_illust: bool,
    verbose: bool,
) -> std::result::Result<Option<PathBuf>, String> {
    narou_rs::application::novel_access::require_private_path(primary_output_path).map_err(|error| error.to_string())?;
    if !primary_output_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_ascii_lowercase().ends_with(".zip"))
        .unwrap_or(false)
    {
        return Ok(None);
    }

    // An ordered ebook conversion leaves a private `<base>.ordered.txt`
    // next to the canonical txt; the side EPUB must follow the same order.
    let ordered_txt_path = primary_output_path.with_extension("ordered.txt");
    let txt_path = primary_output_path.with_extension("txt");
    if ordered_txt_path.is_file() {
        // The source text has already been published. Only the private copy
        // is used here, and its stem determines the side EPUB filename.
        std::fs::rename(ordered_txt_path, &txt_path).map_err(|error| error.to_string())?;
    }
    if !txt_path.exists() {
        return Ok(None);
    }
    let output_dir = txt_path.parent().unwrap_or_else(|| Path::new("."));
    let base_name = txt_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("output");
    let path = narou_rs::converter::device::OutputManager::new(epub_device)
        .with_verbose(verbose)
        .convert_file(&txt_path, output_dir, base_name, include_illust)
        .map_err(|e| e.to_string())?;
    Ok(Some(path))
}

fn load_dc_subjects_for_novel(record: &narou_rs::db::NovelRecord) -> std::result::Result<Option<Vec<String>>, String> {
    if !narou_rs::compat::load_local_setting_bool("convert.add-dc-subject-to-epub") {
        return Ok(None);
    }

    if record.tags.is_empty() {
        return Ok(None);
    }

    let excluded_tags = load_dc_subject_exclude_tags()?;
    let subjects: Vec<String> = record
        .tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty() && !excluded_tags.iter().any(|excluded| excluded == tag))
        .map(ToString::to_string)
        .collect();
    if subjects.is_empty() {
        return Ok(None);
    }
    Ok(Some(subjects))
}

fn load_dc_subject_exclude_tags() -> std::result::Result<Vec<String>, String> {
    if let Some(raw) =
        narou_rs::compat::load_local_setting_string("convert.dc-subject-exclude-tags")
    {
        return Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .collect());
    }

    let default_value = "404,end".to_string();
    let inventory = Inventory::with_default_root().map_err(|e| e.to_string())?;
    narou_rs::db::settings::update_with_inventory(
        &inventory,
        narou_rs::setting_core::SettingScope::Local,
        |settings| {
            settings.insert(
                "convert.dc-subject-exclude-tags".to_string(),
                serde_yaml::Value::String(default_value.clone()),
            );
            Ok(())
        },
    )
    .map_err(|e| e.to_string())?;

    Ok(default_value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect())
}

fn apply_dc_subjects_if_needed(
    output_path: &Path,
    subjects: Option<&[String]>,
    sink: &dyn MessageSink,
) -> bool {
    let Some(subjects) = subjects else {
        return false;
    };
    if subjects.is_empty() || !is_epub_output(output_path) {
        return false;
    }

    match add_dc_subject_to_epub(output_path, subjects) {
        Ok(()) => {
            sink.emit(
                Stream::Stdout,
                &messages::convert::dc_subject_added(subjects.join(", ")),
            );
            true
        }
        Err(err) => {
            sink.emit(Stream::Stdout, &messages::convert::dc_subject_error(err));
            sink.emit(Stream::Stdout, messages::convert::dc_subject_continue());
            false
        }
    }
}

fn is_epub_output(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_ascii_lowercase().ends_with(".epub"))
        .unwrap_or(false)
}

fn add_dc_subject_to_epub(
    epub_path: &Path,
    subjects: &[String],
) -> std::result::Result<(), String> {
    narou_rs::application::novel_access::require_private_path(epub_path).map_err(|error| error.to_string())?;
    if subjects.is_empty() {
        return Ok(());
    }

    let mut archive = ZipArchive::new(File::open(epub_path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|e| e.to_string())?;
        let mut body = Vec::new();
        entry.read_to_end(&mut body).map_err(|e| e.to_string())?;
        entries.push((entry.name().map_err(|e| e.to_string())?.to_string(), body));
    }

    let Some(opf_index) = entries
        .iter()
        .position(|(name, _)| name.ends_with("standard.opf"))
    else {
        return Err(messages::convert::opf_missing().to_string());
    };

    let mut content = String::from_utf8(entries[opf_index].1.clone()).map_err(|e| e.to_string())?;
    let subject_re =
        Regex::new(r"(?ms)<dc:subject>.*?</dc:subject>\s*\n?\s*").map_err(|e| e.to_string())?;
    content = subject_re.replace_all(&content, "").into_owned();

    let subject_lines: Vec<String> = subjects
        .iter()
        .map(|subject| subject.trim())
        .filter(|subject| !subject.is_empty())
        .map(|subject| format!("\t\t<dc:subject>{}</dc:subject>", escape_xml(subject)))
        .collect();
    if !subject_lines.is_empty() {
        let metadata_re = Regex::new(r"(?s)(\s*)</metadata>").map_err(|e| e.to_string())?;
        if !metadata_re.is_match(&content) {
            return Err(messages::convert::metadata_close_missing().to_string());
        }
        content = metadata_re
            .replace(
                &content,
                format!("\n{}\n$1</metadata>", subject_lines.join("\n")),
            )
            .into_owned();
    }
    entries[opf_index].1 = content.into_bytes();

    let Some(mimetype_index) = entries.iter().position(|(name, _)| name == "mimetype") else {
        return Err(messages::convert::mimetype_missing().to_string());
    };

    let temp_path = epub_path.with_file_name(format!(
        "{}.tmp",
        epub_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("output.epub")
    ));
    {
        let file = File::create(&temp_path).map_err(|e| e.to_string())?;
        let mut writer = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer
            .start_file("mimetype", stored)
            .map_err(|e| e.to_string())?;
        writer
            .write_all(&entries[mimetype_index].1)
            .map_err(|e| e.to_string())?;

        let deflated = SimpleFileOptions::default();
        for (name, body) in &entries {
            if name == "mimetype" {
                continue;
            }
            writer
                .start_file(name, deflated)
                .map_err(|e| e.to_string())?;
            writer.write_all(body).map_err(|e| e.to_string())?;
        }
        writer.finish().map_err(|e| e.to_string())?;
    }

    std::fs::remove_file(epub_path).map_err(|e| e.to_string())?;
    std::fs::rename(&temp_path, epub_path).map_err(|e| e.to_string())?;
    Ok(())
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn text_output_archive_path(target_path: &Path, output_filename: Option<&str>) -> PathBuf {
    if output_filename.is_some() {
        return std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }

    target_path
        .parent()
        .map(|path| path.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn print_inspection_output(converter: &mut NovelConverter, sink: &dyn MessageSink) {
    if let Some(inspection) = converter.take_inspection_output() {
        for line in inspection.split('\n') {
            sink.emit(Stream::Stdout, line);
        }
    }
}

fn print_copy_to_result(
    output_path: &str,
    device: Option<narou_rs::converter::device::Device>,
    novel_id: i64,
    sink: &dyn MessageSink,
) -> std::result::Result<(), String> {
    let Some(device) = device else {
        return Ok(());
    };
    if let Some(path) =
        narou_rs::compat::copy_to_converted_file(Path::new(output_path), Some(device), novel_id)?
    {
        sink.emit(Stream::Stdout, &messages::copied_to(path.display()));
    }
    Ok(())
}

fn print_send_result(
    output_path: &str,
    device: narou_rs::converter::device::Device,
) -> std::result::Result<(), String> {
    narou_rs::compat::send_file_to_device(Path::new(output_path), device)
}

fn print_copy_zip_to_result(
    output_path: &str,
    sink: &dyn MessageSink,
) -> std::result::Result<(), String> {
    if narou_rs::compat::device_outputs_disabled_in_runtime() {
        return Ok(());
    }
    let Some(copy_to_dir) = narou_rs::compat::load_local_setting_string("convert.copy-zip-to")
    else {
        return Ok(());
    };
    let base = PathBuf::from(&copy_to_dir);
    if !base.is_dir() {
        return Err(messages::convert::zip_copy_dest_not_dir(copy_to_dir));
    }
    let dst = base.join(
        Path::new(output_path)
            .file_name()
            .ok_or_else(|| messages::convert::invalid_zip_filename().to_string())?,
    );
    std::fs::copy(output_path, &dst).map_err(|e| e.to_string())?;
    sink.emit(
        Stream::Stdout,
        &messages::convert::zip_copied_to(dst.display()),
    );
    Ok(())
}

fn split_output_name(output: &str) -> (String, String) {
    let path = Path::new(output);
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_else(|| ".txt".to_string());
    let basename = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("output")
        .to_string();
    (basename, ext)
}

fn build_output_filename(basename: &str, ext: &str, index: Option<usize>) -> String {
    match index {
        Some(index) => format!("{basename} ({index}){ext}"),
        None => format!("{basename}{ext}"),
    }
}

fn normalize_text_file_encoding_name(
    encoding: Option<&str>,
) -> std::result::Result<Option<String>, &'static str> {
    let Some(encoding) = encoding else {
        return Ok(None);
    };
    let normalized = encoding.trim();
    if normalized.is_empty() {
        return Ok(None);
    }
    if resolve_text_file_encoding(normalized).is_none() {
        return Err(messages::convert::enc_invalid());
    }
    if normalized.eq_ignore_ascii_case("utf8") {
        Ok(Some("utf-8".to_string()))
    } else {
        Ok(Some(normalized.to_string()))
    }
}

fn resolve_text_file_encoding(label: &str) -> Option<&'static Encoding> {
    let normalized = label.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "utf8" | "utf-8" => Some(UTF_8),
        "sjis" | "shift_jis" | "shift-jis" | "cp932" | "windows-31j" => {
            Encoding::for_label(b"shift_jis")
        }
        "eucjp" | "euc-jp" => Encoding::for_label(b"euc-jp"),
        _ => Encoding::for_label(normalized.as_bytes()),
    }
}

fn read_text_file(path: &Path, encoding: Option<&str>) -> std::result::Result<String, String> {
    narou_rs::application::novel_access::require_private_path(path).map_err(|error| error.to_string())?;
    let bytes = std::fs::read(path).map_err(messages::indented_error)?;
    let decoded = match encoding {
        Some(label) => decode_text_file_with_encoding(&bytes, label, path)?,
        None => decode_text_file_as_utf8(&bytes)?,
    };
    Ok(decoded.replace('\r', ""))
}

fn decode_text_file_as_utf8(bytes: &[u8]) -> std::result::Result<String, String> {
    let bytes = strip_utf8_bom(bytes);
    String::from_utf8(bytes.to_vec()).map_err(|_| messages::convert::text_not_utf8().to_string())
}

fn decode_text_file_with_encoding(
    bytes: &[u8],
    label: &str,
    path: &Path,
) -> std::result::Result<String, String> {
    let encoding = resolve_text_file_encoding(label)
        .ok_or_else(|| messages::convert::enc_invalid().to_string())?;

    if encoding == UTF_8 {
        return String::from_utf8(strip_utf8_bom(bytes).to_vec())
            .map_err(|_| messages::convert::encoding_mismatch(path.display(), label));
    }

    let (decoded, _, had_errors) = encoding.decode(bytes);
    if had_errors {
        return Err(messages::convert::encoding_mismatch(path.display(), label));
    }
    Ok(decoded.into_owned())
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_device_related_settings, build_output_filename, classify_convert_target,
        decode_text_file_as_utf8, decode_text_file_with_encoding,
        normalize_text_file_encoding_name, parse_device_name, parse_web_worker_device_name,
        print_copy_to_result, split_output_name,
    };

    /// 出力を捨てるだけの sink (コピー処理の副作用だけを検証するテスト用)。
    struct TestSink;

    impl narou_rs::application::messages::MessageSink for TestSink {
        fn emit(&self, _stream: narou_rs::application::messages::Stream, _text: &str) {}
    }

    #[test]
    fn canonical_text_conversion_preserves_inputs_and_rejects_stale_publication() {
        use narou_rs::platform::{NovelAccessFence, NovelObjectKeys, NovelRepository};
        struct DatabaseRestore(Option<narou_rs::db::Database>);
        impl Drop for DatabaseRestore {
            fn drop(&mut self) { *narou_rs::db::DATABASE.lock() = self.0.take(); }
        }
        let root = tempfile::tempdir().unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(root.path());
        let _database = DatabaseRestore(narou_rs::db::DATABASE.lock().take());
        std::fs::create_dir(root.path().join(".narou")).unwrap();
        std::fs::write(root.path().join(".narou/storage-backend"), "sqlite").unwrap();
        narou_rs::db::init_database().unwrap();
        let repository = narou_rs::native::novel_repository::NativeNovelRepository::new();
        let stores = narou_rs::native::object_store::NativeStores::for_narou_root(root.path()).unwrap();
        let keys = NovelObjectKeys::new("site", "book", false).unwrap();
        let write = narou_rs::native::materialization::block_on(async {
            let reservation = repository.allocate_id().await?;
            let mut record: narou_rs::db::NovelRecord = serde_yaml::from_str("id: 1\ntitle: book\nauthor: author\nfile_title: book\nsitename: site\ntoc_url: https://example.test/book\nnovel_type: 2\nlast_update: 2026-01-01T00:00:00Z\n")?;
            record.id = reservation.id().0;
            let mut write = narou_rs::application::novel_access::NovelWriteGuard::capture_for(&stores.objects, Some(&stores.assets), &keys).await?;
            write.retain_reservation(&reservation)?;
            repository.reserve_create(write.fence(), &reservation, &record.toc_url).await?;
            repository.apply_create_guarded(write.fence(), &reservation, record).await?;
            repository.release_id(reservation).await?;
            write.write_small(&keys.prefix().join("source.txt")?, "タイトル\n著者\n\n原本文。\n".as_bytes().to_vec()).await?;
            write.write_small(&keys.prefix().join("novel.txt")?, b"user-owned legacy name".to_vec()).await?;
            write.write_small(&keys.prefix().join("previous.epub")?, b"preserve generated output".to_vec()).await?;
            Ok(write)
        }).unwrap();
        let directory = narou_rs::native::materialization::directory_for_origin(&write).unwrap();
        let source = directory.join("source.txt");
        let mut first_output_dir = None;
        super::convert_text_target(super::TextConvertContext {
            target: source.to_str().unwrap(), target_path: &source, output_filename: None,
            encoding: None, inspect: false, ignore_default: false, ignore_force: false,
            selected_device: None, explicit_device: false, output_device: None, copy_device: None,
            create_ibunko_side_epub: false, no_strip: false, verbose: false,
            first_output_dir: &mut first_output_dir, sink: &TestSink,
        });
        assert!(first_output_dir.is_some(), "conversion must publish an observable output");
        let output = std::fs::read_dir(&directory).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|extension| extension == "txt") && path != &source && path.file_name().unwrap() != "novel.txt")
            .expect("converted text is published canonically");
        assert!(std::fs::read_to_string(output).unwrap().contains("原本文"));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "タイトル\n著者\n\n原本文。\n");
        assert_eq!(std::fs::read(directory.join("novel.txt")).unwrap(), b"user-owned legacy name");
        assert_eq!(std::fs::read(directory.join("previous.epub")).unwrap(), b"preserve generated output");

        let workspace = super::TextFileWorkspace::begin(&source, None).unwrap();
        let private = workspace.archive.join("late.txt");
        std::fs::write(&private, b"stale operation").unwrap();
        narou_rs::native::materialization::block_on(async {
            let epoch = stores.primary.close_gate(write.prefix(), "text-new-publisher").await?;
            stores.primary.open_gate(write.prefix(), "text-new-publisher", epoch).await?;
            let fresh = narou_rs::application::novel_access::NovelWriteGuard::capture_for(&stores.objects, Some(&stores.assets), &keys).await?;
            fresh.write_small(&keys.prefix().join("late.txt")?, b"new generation".to_vec()).await
        }).unwrap();
        assert!(workspace.publish(&private).is_err());
        assert_eq!(std::fs::read(directory.join("late.txt")).unwrap(), b"new generation");
    }

    #[test]
    fn split_output_name_ignores_directory_part() {
        // `/` separates path components on every platform, `\` only on Windows.
        assert_eq!(
            split_output_name("/tmp/custom-name.epub"),
            ("custom-name".to_string(), ".epub".to_string())
        );
        #[cfg(windows)]
        assert_eq!(
            split_output_name(r"C:\tmp\custom-name.epub"),
            ("custom-name".to_string(), ".epub".to_string())
        );
    }

    #[test]
    fn build_output_filename_adds_index_only_for_multiple_targets() {
        assert_eq!(build_output_filename("custom", ".txt", None), "custom.txt");
        assert_eq!(
            build_output_filename("custom", ".txt", Some(2)),
            "custom (2).txt"
        );
    }

    #[test]
    fn normalize_text_file_encoding_accepts_ruby_style_aliases() {
        assert_eq!(
            normalize_text_file_encoding_name(Some("sjis")).unwrap(),
            Some("sjis".to_string())
        );
        assert_eq!(
            normalize_text_file_encoding_name(Some("UTF8")).unwrap(),
            Some("utf-8".to_string())
        );
        assert!(normalize_text_file_encoding_name(Some("no-such-encoding")).is_err());
    }

    #[test]
    fn decode_text_file_as_utf8_rejects_non_utf8_without_enc_option() {
        let bytes = [0x82, 0xA0];
        assert!(decode_text_file_as_utf8(&bytes).is_err());
    }

    #[test]
    fn decode_text_file_with_encoding_reads_shift_jis_text() {
        let (encoded, _, _) = encoding_rs::SHIFT_JIS.encode("タイトル\r\n作者\r\n本文");
        let path = std::path::Path::new(r"C:\tmp\sample.txt");
        let decoded = decode_text_file_with_encoding(encoded.as_ref(), "sjis", path).unwrap();
        assert_eq!(decoded, "タイトル\r\n作者\r\n本文");
    }

    /// issue #66: URL はファイルシステムへ問い合わせない。Windows では
    /// `metadata("https://...")` が os error 123 (InvalidFilename) を返すため、
    /// ここで先に外さないと変換前に失敗する。
    #[test]
    fn classify_convert_target_treats_urls_as_novel_targets() {
        assert!(!classify_convert_target("https://ncode.syosetu.com/n1234ab/").unwrap());
        assert!(!classify_convert_target("http://example.test/novel.txt").unwrap());
        // Windows の予約名・不正文字を含む URL でも metadata を呼ばない。
        assert!(!classify_convert_target("https://example.test/a<b>c|d/").unwrap());
        let long_url = format!("https://example.test/{}", "a/".repeat(300));
        assert!(!classify_convert_target(&long_url).unwrap());
    }

    /// 存在する通常ファイルだけをテキスト扱いにし、ディレクトリは対象外。
    #[test]
    fn classify_convert_target_detects_files_and_directories() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("sample.txt");
        std::fs::write(&file, "text").unwrap();
        assert!(classify_convert_target(file.to_str().unwrap()).unwrap());
        // ディレクトリ (拡張子が `.txt` でも実体がディレクトリ) はテキスト扱い
        // せず、小説の解決へ回す。
        let directory = temp.path().join("sample-dir.txt");
        std::fs::create_dir(&directory).unwrap();
        assert!(!classify_convert_target(directory.to_str().unwrap()).unwrap());
    }

    /// 存在しない `.txt` はアーカイブ内 (`is_private_path` が `false`) なら
    /// テキスト扱い、アーカイブ外なら小説ターゲット扱いになることを固定する。
    #[test]
    fn classify_convert_target_matches_private_path_for_missing_txt() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("missing.txt");
        let private = match narou_rs::application::novel_access::is_private_path(&target) {
            Ok(private) => private,
            Err(error) => panic!("private path classification failed: {error}"),
        };
        assert_eq!(
            classify_convert_target(target.to_str().unwrap()).unwrap(),
            !private,
        );
    }

    /// 存在するテキストファイルは、拡張子にかかわらずテキストとして変換する。
    #[test]
    fn classify_convert_target_treats_existing_file_as_text() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("existing.md");
        std::fs::write(&file, "text").unwrap();
        assert!(classify_convert_target(file.to_str().unwrap()).unwrap());
    }

    /// Windows のファイル名として不正な対象は、IO エラーを表示せず非テキスト
    /// 扱いにする (os error 123 は `InvalidFilename`)。ただし `NotFound` は
    /// テキスト判定へ回すので、この分類に含めてはいけない。本物の IO エラーは
    /// 表面化させる。
    #[test]
    fn classify_convert_target_metadata_error_kinds() {
        let invalid = std::io::Error::from(std::io::ErrorKind::InvalidFilename);
        let invalid_input = std::io::Error::from(std::io::ErrorKind::InvalidInput);
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(invalid.kind(), std::io::ErrorKind::InvalidFilename);
        for error in [invalid, invalid_input] {
            assert!(super::is_non_text_metadata_error(&error));
        }
        assert!(!super::is_non_text_metadata_error(&denied), "本物の IO エラーは表面化させる");
    }

    /// Windows の実際の os error 123 を分類器に通す (他 OS では InvalidInput
    /// の相当ケースがないため skip)。
    ///
    /// Windows でも `:` だけの名前は `ERROR_FILE_NOT_FOUND`/`PATH_NOT_FOUND`
    /// (2/3) になり、os error 123 になるのは `<` `>` `|` `"` `?` `*` を含む
    /// 名前である。issue #66 で報告されたのは URL (`https://...`) であり、
    /// こちらは `://` の判定でファイルシステムに問い合わせない。
    #[cfg(windows)]
    #[test]
    fn classify_convert_target_accepts_windows_invalid_filename_title() {
        let temp = tempfile::tempdir().unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(temp.path());
        std::fs::create_dir_all(temp.path().join(".narou")).unwrap();
        for title in ["テスト|副題<1>", "テスト<副題>", "テスト?副題"] {
            let target = temp.path().join(title);
            let error = std::fs::metadata(&target).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(123), "{title}");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidFilename, "{title}");
            assert!(super::is_non_text_metadata_error(&error), "{title}");
            assert!(
                !classify_convert_target(target.to_str().unwrap()).unwrap(),
                "{title}: os error 123 がエラーとして表面化している"
            );
        }
    }

    /// `:` を含む名前は Windows でも NotFound 側に倒れるため、末尾が `.txt`
    /// でなければテキスト扱いせず、小説 (作品名など) の解決へ回す。
    #[cfg(windows)]
    #[test]
    fn classify_convert_target_routes_colon_titles_to_novel_lookup() {
        let temp = tempfile::tempdir().unwrap();
        let title = temp.path().join("テスト: 副題");
        assert_eq!(std::fs::metadata(&title).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert!(
            !classify_convert_target(title.to_str().unwrap()).unwrap(),
            "`:` を含む作品名がテキスト扱いに落ちている"
        );
    }

    #[test]
    fn parse_device_name_accepts_web_worker_device_names() {
        assert!(matches!(
            parse_device_name("kindle"),
            Some(narou_rs::converter::device::Device::Mobi)
        ));
        assert!(parse_device_name("unknown").is_none());
    }

    #[test]
    fn parse_web_worker_device_name_accepts_text_override() {
        assert_eq!(parse_web_worker_device_name("text"), Some(None));
    }

    #[test]
    fn copy_to_result_skips_when_device_is_none() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::test_support::set_current_dir_for_test(temp.path());
        let narou_dir = temp.path().join(".narou");
        let copy_to = temp.path().join("copy-to");
        std::fs::create_dir_all(&narou_dir).unwrap();
        std::fs::create_dir_all(&copy_to).unwrap();
        std::fs::write(
            narou_dir.join("local_setting.yaml"),
            format!(
                "convert.copy-to: \"{}\"\n",
                copy_to.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        let output = temp.path().join("novel.txt");
        std::fs::write(&output, "text").unwrap();

        print_copy_to_result(output.to_str().unwrap(), None, 0, &TestSink).unwrap();

        assert!(!copy_to.join("novel.txt").exists());
    }

    /// issue #42: 端末由来の設定は端末を明示した変換でだけ適用する。
    /// `device` 設定から読んだ通常の変換では、`default.*` / `force.*` /
    /// setting.ini で解決済みの値を上書きしない。
    #[test]
    fn device_related_settings_only_apply_to_explicit_device_conversion() {
        use narou_rs::converter::device::Device;
        use narou_rs::converter::settings::NovelSettings;

        let mut settings = NovelSettings::default();
        settings.enable_half_indent_bracket = true;
        apply_device_related_settings(&mut settings, Some(Device::Epub), false);
        assert!(
            settings.enable_half_indent_bracket,
            "通常の変換で端末設定が利用者設定を上書きした"
        );

        let mut settings = NovelSettings::default();
        settings.enable_half_indent_bracket = true;
        apply_device_related_settings(&mut settings, Some(Device::Epub), true);
        assert!(
            !settings.enable_half_indent_bracket,
            "端末を明示した EPUB 変換で二分アキが残った"
        );

        let mut settings = NovelSettings::default();
        settings.enable_half_indent_bracket = false;
        apply_device_related_settings(&mut settings, Some(Device::Mobi), true);
        assert!(
            settings.enable_half_indent_bracket,
            "端末を明示した Kindle 変換で二分アキが付かない"
        );
    }
}
