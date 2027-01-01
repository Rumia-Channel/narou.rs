#[cfg(feature = "native-runtime")]
use std::fmt;
use std::path::Path;

#[cfg(feature = "native-runtime")]
use std::ffi::OsString;
#[cfg(feature = "native-runtime")]
use std::io::{BufReader, Read, Write};
#[cfg(feature = "native-runtime")]
use std::path::PathBuf;
#[cfg(feature = "native-runtime")]
use std::process::{Command, Stdio};
#[cfg(feature = "native-runtime")]
use std::sync::mpsc;
#[cfg(feature = "native-runtime")]
use std::thread;
#[cfg(feature = "native-runtime")]
use std::time::SystemTime;

#[cfg(feature = "native-runtime")]
use encoding_rs::SHIFT_JIS;
#[cfg(feature = "native-runtime")]
use regex::Regex;
#[cfg(feature = "native-runtime")]
use zip::write::SimpleFileOptions;
#[cfg(feature = "native-runtime")]
use zip::{CompressionMethod, ZipWriter};

#[cfg(feature = "native-runtime")]
use crate::compat::{
    canonicalize_aozoraepub3_tool_path, canonicalize_existing_path,
    configure_hidden_console_command, load_global_setting_string, resolve_java_command_path,
    sanitize_java_command,
};
#[cfg(feature = "native-runtime")]
use crate::downloader::util::decode_numeric_entities;
#[cfg(feature = "native-runtime")]
use crate::error::{NarouError, Result};

#[cfg(feature = "native-runtime")]
use super::render::cover_image_path;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

#[cfg(windows)]
unsafe extern "system" {
    fn GetVolumeInformationW(
        lp_root_path_name: *const u16,
        lp_volume_name_buffer: *mut u16,
        n_volume_name_size: u32,
        lp_volume_serial_number: *mut u32,
        lp_maximum_component_length: *mut u32,
        lp_file_system_flags: *mut u32,
        lp_file_system_name_buffer: *mut u16,
        n_file_system_name_size: u32,
    ) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Text,
    Epub,
    Mobi,
    Kobo,
    Ibunko,
    Reader,
    Ibooks,
}

impl std::str::FromStr for Device {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "epub" => Device::Epub,
            "mobi" | "kindle" => Device::Mobi,
            "kobo" => Device::Kobo,
            "ibunko" => Device::Ibunko,
            "reader" => Device::Reader,
            "ibooks" => Device::Ibooks,
            _ => Device::Text,
        })
    }
}

impl Device {
    pub fn extension(&self) -> &str {
        match self {
            Device::Text => ".txt",
            Device::Epub => ".epub",
            Device::Mobi => ".mobi",
            Device::Kobo => ".epub",
            Device::Ibunko => ".zip",
            Device::Reader => ".epub",
            Device::Ibooks => ".epub",
        }
    }

    pub fn ebook_file_ext(&self) -> &str {
        match self {
            Device::Text => ".txt",
            Device::Epub => ".epub",
            Device::Mobi => ".mobi",
            Device::Kobo => ".kepub.epub",
            Device::Ibunko => ".zip",
            Device::Reader => ".epub",
            Device::Ibooks => ".epub",
        }
    }

    pub fn matches_ebook_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .map(|name| {
                name.to_ascii_lowercase()
                    .ends_with(&self.ebook_file_ext().to_ascii_lowercase())
            })
            .unwrap_or(false)
    }

    pub fn display_name(&self) -> &str {
        match self {
            Device::Text => "text",
            Device::Epub => "EPUB",
            Device::Mobi => "Kindle",
            Device::Kobo => "Kobo",
            Device::Ibunko => "i文庫",
            Device::Reader => "SonyReader",
            Device::Ibooks => "iBooks",
        }
    }

    pub fn physical_support(&self) -> bool {
        matches!(self, Device::Mobi | Device::Kobo | Device::Reader)
    }

    pub fn volume_name(&self) -> Option<&'static str> {
        match self {
            Device::Mobi => Some("Kindle"),
            Device::Kobo => Some("KOBOeReader"),
            Device::Reader => Some("READER"),
            _ => None,
        }
    }

    pub fn documents_path_candidates(&self) -> &'static [&'static str] {
        match self {
            Device::Mobi => &["documents", "Documents", "Books"],
            Device::Kobo => &["/"],
            Device::Reader => &["Sony_Reader/media/books"],
            _ => &[],
        }
    }
}

#[cfg(feature = "native-runtime")]
pub struct OutputManager {
    device: Device,
    aozora_epub3_path: Option<PathBuf>,
    kindlegen_path: Option<PathBuf>,
    verbose: bool,
    no_strip: bool,
    use_dakuten_font: bool,
    yokogaki: bool,
    #[cfg(feature = "lite")]
    lite_epub: Option<LiteEpubContext>,
}

/// `lite` feature での組み込み EPUB 生成に必要なメタ情報。
/// `None` 項目は変換済みテキストから検出する。
#[cfg(feature = "lite")]
#[derive(Debug, Clone, Default)]
#[cfg(feature = "native-runtime")]
pub struct LiteEpubContext {
    pub title: String,
    pub author: String,
}

#[cfg(feature = "native-runtime")]
fn file_contains_dakuten_chuki(path: &Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(s) => s.contains("［＃濁点］"),
        Err(_) => false,
    }
}

#[cfg(feature = "native-runtime")]
impl OutputManager {
    pub fn new(device: Device) -> Self {
        Self {
            device,
            aozora_epub3_path: Self::find_external_tool("AozoraEpub3"),
            kindlegen_path: Self::find_external_tool("kindlegen"),
            verbose: false,
            no_strip: false,
            use_dakuten_font: false,
            yokogaki: false,
            #[cfg(feature = "lite")]
            lite_epub: None,
        }
    }
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// `lite` feature の組み込み EPUB 生成に使うメタ情報を設定する。
    /// 外部 AozoraEpub3 が見つからない場合のフォールバックとして使われる。
    #[cfg(feature = "lite")]
    pub fn with_lite_epub(mut self, context: LiteEpubContext) -> Self {
        self.lite_epub = Some(context);
        self
    }

    pub fn with_no_strip(mut self, no_strip: bool) -> Self {
        self.no_strip = no_strip;
        self
    }

    pub fn with_use_dakuten_font(mut self, use_dakuten_font: bool) -> Self {
        self.use_dakuten_font = use_dakuten_font;
        self
    }

    pub fn with_yokogaki(mut self, yokogaki: bool) -> Self {
        self.yokogaki = yokogaki;
        self
    }

    pub fn device(&self) -> Device {
        self.device
    }

    fn find_external_tool(name: &str) -> Option<PathBuf> {
        if name.eq_ignore_ascii_case("java") {
            return resolve_java_command_path();
        }

        if name.eq_ignore_ascii_case("AozoraEpub3")
            && let Some(path) = Self::find_aozora_epub3_from_settings()
        {
            return Some(path);
        }

        if name.eq_ignore_ascii_case("kindlegen") {
            if let Some(path) = Self::find_kindlegen_next_to_aozora() {
                return Some(path);
            }
            if let Some(path) = Self::find_kindlegen_from_kindle_previewer() {
                return Some(path);
            }
        }

        let locator = if cfg!(windows) { "where" } else { "which" };
        let mut lookup = Command::new(locator);
        lookup.arg(name);
        configure_hidden_console_command(&mut lookup);
        if let Ok(output) = lookup.output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout);
            if let Some(first_line) = path.lines().next()
                && !first_line.trim().is_empty()
                && let Some(canonical) =
                    canonicalize_existing_path(PathBuf::from(first_line.trim()))
            {
                return Some(canonical);
            }
        }

        if cfg!(windows) {
            let candidates = [
                format!("C:\\Tools\\{}\\{}.bat", name, name),
                format!("C:\\Tools\\{}\\{}", name, name),
            ];
            for candidate in &candidates {
                let p = PathBuf::from(candidate);
                if p.exists()
                    && let Some(canonical) = canonicalize_existing_path(&p)
                {
                    return Some(canonical);
                }
            }
        }

        None
    }

    fn find_kindlegen_next_to_aozora() -> Option<PathBuf> {
        let aozora = Self::find_aozora_epub3_from_settings()?;
        let suffix = if cfg!(windows) { ".exe" } else { "" };
        let candidate = aozora.parent()?.join(format!("kindlegen{suffix}"));
        candidate
            .exists()
            .then(|| canonicalize_existing_path(candidate))
            .flatten()
    }

    fn find_kindlegen_from_kindle_previewer() -> Option<PathBuf> {
        if !cfg!(windows) {
            return None;
        }

        let relative = Path::new("Amazon")
            .join("Kindle Previewer 3")
            .join("lib")
            .join("fc")
            .join("bin")
            .join("kindlegen.exe");

        let mut candidates = Vec::new();
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local_app_data).join(&relative));
        }
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(program_files).join(&relative));
        }
        if let Some(program_files_x86) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(PathBuf::from(program_files_x86).join(&relative));
        }

        candidates.into_iter().find_map(|candidate| {
            candidate
                .exists()
                .then(|| canonicalize_existing_path(candidate))
                .flatten()
        })
    }

    fn find_aozora_epub3_from_settings() -> Option<PathBuf> {
        let dir = load_global_setting_string("aozoraepub3dir")?;
        canonicalize_aozoraepub3_tool_path(&dir)
    }

    fn aozora_device_name(&self) -> Option<&'static str> {
        match self.device {
            Device::Mobi => Some("kindle"),
            _ => None,
        }
    }

    fn aozora_ext_option<'a>(&self, output_ext: &'a str) -> Option<&'a str> {
        match self.device {
            Device::Kobo => Some(output_ext),
            _ => None,
        }
    }

    fn build_aozora_epub3_args(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        output_ext: &str,
        rotate_ini: Option<&Path>,
    ) -> Vec<OsString> {
        let mut args = vec![
            OsString::from("-enc"),
            OsString::from("UTF-8"),
            OsString::from("-of"),
        ];

        // `convert.rotate-image` が指定されたときだけ、差し替えた INI を
        // `-i` で渡す (Lite CLI の INI パスオプション。呼び出し側が
        // `prepare_rotate_image_ini` で Lite exe のときだけ Some を返す)。
        if let Some(rotate_ini) = rotate_ini {
            args.push(OsString::from("-i"));
            args.push(resolved_path_for_aozora(rotate_ini).into_os_string());
        }

        if let Some(device_name) = self.aozora_device_name() {
            args.push(OsString::from("-device"));
            args.push(OsString::from(device_name));
        }

        // Java CLI と同じく、表紙ファイルの実在だけで `-c 0` を渡す
        // (`enable_illust` は見ない)。
        if input_txt.parent().and_then(cover_image_path).is_some() {
            args.push(OsString::from("-c"));
            args.push(OsString::from("0"));
        }

        args.push(OsString::from("-dst"));
        args.push(resolved_path_for_aozora(output_dir).into_os_string());

        if let Some(ext_option) = self.aozora_ext_option(output_ext) {
            args.push(OsString::from("-ext"));
            args.push(OsString::from(ext_option));
        }

        if self.yokogaki {
            args.push(OsString::from("-hor"));
        }

        args.push(resolved_path_for_aozora(input_txt).into_os_string());
        args
    }

    /// AozoraEpub3 がコマンドライン引数の日本語パスを正しく解釈できるよう、
    /// 子プロセスのロケールを UTF-8 系に固定する。
    /// 親プロセスが非 UTF-8 ロケール (例: LC_ALL=C) だと、Java が受け取るパスが
    /// 文字化けし「dst path not exist」で失敗するため。
    fn configure_aozora_locale(cmd: &mut Command) {
        if cfg!(windows) {
            return;
        }
        let current = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_CTYPE"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        let lower = current.to_lowercase();
        let is_utf8 = lower.contains("utf-8") || lower.contains("utf8");
        if !is_utf8 {
            cmd.env("LC_ALL", "C.UTF-8");
            cmd.env("LANG", "C.UTF-8");
        }
    }

    fn build_aozora_command(&self) -> Result<(Command, PathBuf)> {
        let tool_path = normalize_windows_verbatim_path(
            self.aozora_epub3_path
                .as_ref()
                .ok_or_else(|| NarouError::Conversion("AozoraEpub3 not found".into()))?,
        );

        let working_dir = tool_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let mut cmd = if tool_path.extension().and_then(|ext| ext.to_str()) == Some("jar") {
            let java_path = resolve_java_command_path()
                .or_else(|| crate::compat::resolve_bundled_java_for_jar(&tool_path))
                .ok_or_else(|| NarouError::Conversion("java not found".into()))?;
            let jar_name = tool_path
                .file_name()
                .ok_or_else(|| NarouError::Conversion("Invalid AozoraEpub3 path".into()))?;
            let mut cmd = Command::new(java_path);
            // narou.rb 互換: JVM の文字コードを UTF-8 に固定する。
            // これがないと Windows 既定 (Shift-JIS) で読み書きされ、
            // UTF-8 の入力 txt 内の全角文字 (例: "１０") が文字化けする。
            cmd.arg("-Dfile.encoding=UTF-8");
            cmd.arg("-Dstdout.encoding=UTF-8");
            cmd.arg("-Dstderr.encoding=UTF-8");
            cmd.arg("-Dsun.stdout.encoding=UTF-8");
            cmd.arg("-Dsun.stderr.encoding=UTF-8");
            cmd.arg("-cp").arg(jar_name);
            cmd.arg("AozoraEpub3");
            cmd
        } else {
            Command::new(&tool_path)
        };

        sanitize_java_command(&mut cmd);
        configure_hidden_console_command(&mut cmd);
        Self::configure_aozora_locale(&mut cmd);
        cmd.current_dir(&working_dir);
        Ok((cmd, working_dir))
    }

    fn run_aozora_epub3(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        output_ext: &str,
    ) -> Result<PathBuf> {
        let (mut cmd, working_dir) = self.build_aozora_command()?;
        let needs_dakuten = self.use_dakuten_font || file_contains_dakuten_chuki(input_txt);
        let _dakuten_guard = if needs_dakuten {
            Some(super::dakuten_font::DakutenFontGuard::activate(
                &working_dir,
            )?)
        } else {
            // 古い narou_rs で初期化されたライブラリでも、カスタム CSS が
            // 正しい配置先 (電書協レイアウトは style_custom/font.css) に
            // 無いと二分アキ・行高が EPUB に反映されない。無い場合だけ
            // 現在の設定で補完する。書けない環境では従来どおり変換を続ける。
            if let Err(error) = super::dakuten_font::ensure_normal_css(&working_dir) {
                tracing::warn!(
                    dir = %working_dir.display(),
                    error = %error,
                    "failed to install narou custom CSS for AozoraEpub3"
                );
            }
            None
        };
        // `convert.rotate-image` が指定されていれば、RotateImage を差し替えた
        // 一時 INI を `-i` で渡す。対象は外部ツールが Lite の exe のときだけ
        // (Java jar は INI 差し替えオプションを持たない)。子プロセスの起動
        // より前に作り、関数が返るまで生存させる。
        let image_compress_overrides = crate::converter::image_compress::image_compress_options_from(|name| {
            crate::compat::load_local_setting_string(name)
                .or_else(|| crate::compat::load_global_setting_string(name))
        });
        let rotation_override = rotate_image_override();
        let _rotate_ini_guard = if rotation_override.is_some() || image_compress_overrides.is_some() {
            self.prepare_rotate_image_ini(rotation_override, image_compress_overrides)?
        } else {
            None
        };
        let rotate_ini_path = _rotate_ini_guard
            .as_ref()
            .map(|guard| guard.path().to_path_buf());

        let base_name = input_txt
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| NarouError::Conversion("Invalid input filename".into()))?;
        let output_path = output_dir.join(format!("{}{}", base_name, output_ext));
        let actual_output_path = absolutize_path(&output_path);

        if actual_output_path.exists() {
            std::fs::remove_file(&actual_output_path).map_err(|e| {
                NarouError::Conversion(format!(
                    "Failed to remove existing output file {}: {}",
                    output_path.display(),
                    e
                ))
            })?;
        }

        let invocation =
            prepare_aozora_invocation(input_txt, output_dir, output_ext, &output_path)?;
        let actual_aozora_output_path = absolutize_path(&invocation.expected_output_path);

        for arg in self.build_aozora_epub3_args(
            &invocation.input_txt,
            &invocation.output_dir,
            output_ext,
            rotate_ini_path.as_deref(),
        ) {
            cmd.arg(arg);
        }
        if !self.verbose {
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }

        let started_at = SystemTime::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| NarouError::Conversion(format!("Failed to run AozoraEpub3: {}", e)))?;

        let (status, captured_stdout, captured_stderr) = if self.verbose {
            eprintln!("AozoraEpub3でEPUBに変換しています");
            let status = child
                .wait()
                .map_err(|e| NarouError::Conversion(format!("Failed to run AozoraEpub3: {}", e)))?;
            (status, None, None)
        } else {
            let stdout = child.stdout.take().ok_or_else(|| {
                NarouError::Conversion("Failed to capture AozoraEpub3 stdout".into())
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                NarouError::Conversion("Failed to capture AozoraEpub3 stderr".into())
            })?;

            let (stdout_tx, stdout_rx) = mpsc::channel();
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = BufReader::new(stdout).read_to_end(&mut buf);
                let _ = stdout_tx.send(buf);
            });
            let (stderr_tx, stderr_rx) = mpsc::channel();
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = BufReader::new(stderr).read_to_end(&mut buf);
                let _ = stderr_tx.send(buf);
            });

            eprint!("AozoraEpub3でEPUBに変換しています");
            let _ = std::io::stderr().flush();
            let status = loop {
                match child.try_wait().map_err(|e| {
                    NarouError::Conversion(format!("Failed to wait for AozoraEpub3: {}", e))
                })? {
                    Some(status) => break status,
                    None => {
                        eprint!(".");
                        let _ = std::io::stderr().flush();
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            };
            eprintln!();

            let stdout_bytes = stdout_rx.recv().unwrap_or_default();
            let stderr_bytes = stderr_rx.recv().unwrap_or_default();
            (status, Some(stdout_bytes), Some(stderr_bytes))
        };

        let captured_output_summary = build_aozora_output_summary(captured_stdout, captured_stderr);

        if !status.success() {
            return Err(NarouError::Conversion(format!(
                "AozoraEpub3 exited with status: {}{}",
                status, captured_output_summary
            )));
        }

        if !actual_aozora_output_path.exists() {
            return Err(NarouError::Conversion(format!(
                "AozoraEpub3 did not create expected output: {}{}",
                output_path.display(),
                captured_output_summary
            )));
        }

        if !aozora_output_looks_generated(&actual_aozora_output_path, started_at)? {
            return Err(NarouError::Conversion(format!(
                "AozoraEpub3 did not update expected output: {}{}",
                output_path.display(),
                captured_output_summary
            )));
        }

        if invocation.needs_final_copy() {
            move_aozora_output(&actual_aozora_output_path, &actual_output_path)?;
        }

        eprintln!("変換しました");
        Ok(output_path)
    }

    fn create_ibunko_zip(&self, input_txt: &Path, include_illust: bool) -> Result<PathBuf> {
        eprintln!("zipファイルを作成中です...");
        let mut data = std::fs::read_to_string(input_txt)?;
        let html_re = Regex::new(r"</?[^>]+>").unwrap();
        loop {
            let next = html_re.replace_all(&data, "").to_string();
            if next == data {
                break;
            }
            data = next;
        }

        data = decode_ibunko_html_entities(&data);

        let illust_re = Regex::new(r"［＃挿絵（(.+?)）入る］").unwrap();
        data = illust_re.replace_all(&data, "<IMG SRC=\"$1\">").to_string();
        data = data.replace("［＃改ページ］", "<PBR>");
        data = data
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");

        let sanitized_txt_path = input_txt.with_file_name(format!(
            "{}.ibunko.txt",
            input_txt
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("output")
        ));
        std::fs::write(&sanitized_txt_path, data)?;

        let zipfile_path = input_txt.with_extension("zip");
        if zipfile_path.exists() {
            let _ = std::fs::remove_file(&zipfile_path);
        }

        {
            let file = std::fs::File::create(&zipfile_path)?;
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            zip.start_file(
                input_txt
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| NarouError::Conversion("Invalid iBunko filename".into()))?,
                options,
            )
            .map_err(|e| NarouError::Conversion(e.to_string()))?;
            zip.write_all(&std::fs::read(&sanitized_txt_path)?)?;

            if include_illust {
                let illust_dirpath = input_txt
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join("挿絵");
                if illust_dirpath.exists() {
                    for entry in std::fs::read_dir(&illust_dirpath)? {
                        let entry = entry?;
                        if !entry.file_type()?.is_file() {
                            continue;
                        }
                        let name = entry.file_name().to_string_lossy().to_string();
                        zip.start_file(format!("挿絵/{name}"), options)
                            .map_err(|e| NarouError::Conversion(e.to_string()))?;
                        zip.write_all(&std::fs::read(entry.path())?)?;
                    }
                }
            }

            if let Some(cover_path) =
                cover_image_path(input_txt.parent().unwrap_or_else(|| Path::new(".")))
                && let Some(cover_name) = cover_path.file_name().and_then(|name| name.to_str())
            {
                zip.start_file(cover_name, options)
                    .map_err(|e| NarouError::Conversion(e.to_string()))?;
                zip.write_all(&std::fs::read(&cover_path)?)?;
            }

            zip.finish()
                .map_err(|e| NarouError::Conversion(e.to_string()))?;
        }

        let _ = std::fs::remove_file(sanitized_txt_path);
        eprintln!("作成しました");
        Ok(zipfile_path)
    }

    pub fn convert_file(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        base_name: &str,
        include_illust: bool,
    ) -> Result<PathBuf> {
        #[cfg(feature = "native-runtime")]
        {
            crate::application::novel_access::require_private_path(input_txt)?;
            crate::application::novel_access::require_private_path(output_dir)?;
        }
        if matches!(self.device, Device::Text) {
            return Ok(input_txt.to_path_buf());
        }
        match self.device {
            Device::Text => Ok(input_txt.to_path_buf()),
            Device::Epub => self.epub_output(input_txt, output_dir, ".epub"),
            Device::Kobo => self.epub_output(input_txt, output_dir, ".kepub.epub"),
            Device::Ibunko => self.create_ibunko_zip(input_txt, include_illust),
            Device::Reader => self.epub_output(input_txt, output_dir, ".epub"),
            Device::Ibooks => self.epub_output(input_txt, output_dir, ".epub"),
            Device::Mobi => {
                let temp_input = output_dir.join(format!("{}_mobi_source.txt", base_name));
                std::fs::copy(input_txt, &temp_input)?;
                let epub_temp = match self.epub_output(&temp_input, output_dir, ".epub") {
                    Ok(path) => path,
                    Err(err) => {
                        let _ = std::fs::remove_file(&temp_input);
                        return Err(err);
                    }
                };
                let _ = std::fs::remove_file(&temp_input);

                let kindlegen_path = self
                    .kindlegen_path
                    .as_ref()
                    .ok_or_else(|| NarouError::Conversion("kindlegen not found".into()))?;
                let mobi_output =
                    output_dir.join(format!("{}{}", base_name, self.device.extension()));

                let mut cmd2 = Command::new(kindlegen_path);
                cmd2.current_dir(output_dir);
                cmd2.arg(&epub_temp);
                cmd2.arg("-o").arg(
                    mobi_output
                        .file_name()
                        .and_then(|name| name.to_str())
                        .ok_or_else(|| NarouError::Conversion("Invalid output filename".into()))?,
                );
                configure_hidden_console_command(&mut cmd2);
                if !self.verbose {
                    cmd2.stdout(Stdio::null());
                    cmd2.stderr(Stdio::null());
                }

                let status2 = cmd2.status().map_err(|e| {
                    NarouError::Conversion(format!("Failed to run kindlegen: {}", e))
                })?;

                let _ = std::fs::remove_file(&epub_temp);

                if let Some(code) = status2.code() {
                    if code == 2 {
                        return Err(NarouError::Conversion(format!(
                            "kindlegen exited with status: {}",
                            status2
                        )));
                    }
                } else {
                    return Err(NarouError::Conversion(format!(
                        "kindlegen exited with status: {}",
                        status2
                    )));
                }

                if !mobi_output.exists() {
                    return Err(NarouError::Conversion(format!(
                        "kindlegen did not create expected output: {}",
                        mobi_output.display()
                    )));
                }

                if !self.no_strip
                    && let Err(err) = strip_mobi_file(&mobi_output)
                {
                    eprintln!("{}", err);
                }

                Ok(mobi_output)
            }
        }
    }

    /// EPUB 出力の入口。外部 AozoraEpub3 が見つかればそれを使い、
    /// 見つからなければ `lite` feature の組み込みエンジンへフォールバックする。
    ///
    /// `NAROU_RS_EPUB_ENGINE=lite` (または `builtin`) で組み込みを、`external`
    /// (または `java`) で外部ツールを強制できる — 組み込みエンジンの動作確認用。
    fn epub_output(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        output_ext: &str,
    ) -> Result<PathBuf> {
        self.epub_output_with_preference(
            input_txt,
            output_dir,
            output_ext,
            epub_engine_preference(),
        )
    }

    fn epub_output_with_preference(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        output_ext: &str,
        preference: EpubEngine,
    ) -> Result<PathBuf> {
        if preference != EpubEngine::Lite && self.aozora_epub3_path.is_some() {
            return self.run_aozora_epub3(input_txt, output_dir, output_ext);
        }
        #[cfg(feature = "lite")]
        {
            self.run_lite_epub(input_txt, output_dir, output_ext)
        }
        #[cfg(not(feature = "lite"))]
        {
            if preference == EpubEngine::Lite {
                return Err(NarouError::Conversion(
                    embedded_epub_engine_unavailable_message().into(),
                ));
            }
            self.run_aozora_epub3(input_txt, output_dir, output_ext)
        }
    }

    /// `lite` feature の組み込み EPUB エンジンで生成する。挿絵は入力テキストの
    /// 階層から解決する (Java 版と同じ規約)。
    #[cfg(feature = "lite")]
    fn run_lite_epub(
        &self,
        input_txt: &Path,
        output_dir: &Path,
        output_ext: &str,
    ) -> Result<PathBuf> {
        let context = self.lite_epub.clone().unwrap_or_default();
        // 挿絵の取り出しは [`Self::convert_file`] が受け持つ (EPUB を要求する
        // 経路すべてで必要なので、入口 1 箇所に寄せる)。
        // Java 版と同じ資産 (注記表・外字フォント・AozoraEpub3.ini) を読ませる。
        //
        // 表紙は Java CLI と同じ条件 (`-c 0` = 表紙ファイルの実在だけ) で決め、
        // `enable_illust` を見ないため native Web / Worker の `from_settings` は
        // 使わない。濁点フォントは preset の実体から組む。
        let options = crate::epub_lite::EpubBuildOptions {
            title: context.title.clone(),
            author: context.author.clone(),
            vertical: !self.yokogaki,
            cover_from_first_image: input_txt.parent().and_then(cover_image_path).is_some(),
            assets_dir: crate::compat::embedded_epub_assets_dir(),
            kindle: matches!(self.device, Device::Mobi),
            extra_assets: super::dakuten_font::lite_font_assets(self.use_dakuten_font)?,
            rotate_image: rotate_image_override(),
            image_compress: crate::converter::image_compress::image_compress_options_from(|name| {
                crate::compat::load_local_setting_string(name)
                    .or_else(|| crate::compat::load_global_setting_string(name))
            }),
        };
        let build = crate::epub_lite::build_book(input_txt, &options)?;

        let base_name = input_txt
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| NarouError::Conversion("Invalid input filename".into()))?;
        let output_path = output_dir.join(format!("{}{}", base_name, output_ext));
        if output_path.exists() {
            std::fs::remove_file(&output_path).map_err(|e| {
                NarouError::Conversion(format!(
                    "Failed to remove existing output file {}: {}",
                    output_path.display(),
                    e
                ))
            })?;
        }
        let file = std::fs::File::create(&output_path)?;
        crate::epub_lite::stream_epub(&build.book, file, |epub_path| build.resolve(epub_path))?;
        if self.verbose {
            eprintln!("AozoraEpub3_Lite (組み込み) でEPUBに変換しました");
        }
        Ok(output_path)
    }

    pub fn available_devices() -> Vec<(String, bool)> {
        let has_aozora = Self::find_external_tool("AozoraEpub3").is_some();
        let has_kindlegen = has_aozora && Self::find_external_tool("kindlegen").is_some();
        vec![
            ("text".to_string(), true),
            ("epub".to_string(), has_aozora),
            ("mobi".to_string(), has_kindlegen),
            ("kobo".to_string(), has_aozora),
            ("ibunko".to_string(), true),
            ("reader".to_string(), has_aozora),
            ("ibooks".to_string(), has_aozora),
        ]
    }

    pub fn get_documents_path(&self) -> Option<PathBuf> {
        let volume_name = self.device.volume_name()?;
        let root = if cfg!(windows) {
            find_windows_volume_root(volume_name)
        } else if cfg!(target_os = "macos") {
            let path = PathBuf::from("/Volumes").join(volume_name);
            path.exists().then_some(path)
        } else {
            find_unix_volume_root(volume_name)
        }?;

        for relative in self.device.documents_path_candidates() {
            let candidate = if *relative == "/" {
                root.clone()
            } else {
                root.join(relative)
            };
            if candidate.is_dir() {
                return Some(candidate);
            }
        }

        None
    }

    pub fn connecting(&self) -> bool {
        self.device.physical_support() && self.get_documents_path().is_some()
    }

    pub fn ebook_file_old(&self, src_file: &Path) -> bool {
        let Some(documents_path) = self.get_documents_path() else {
            return true;
        };
        let dst_path = documents_path.join(
            src_file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default(),
        );
        if !dst_path.exists() {
            return true;
        }
        let src_time = std::fs::metadata(src_file).and_then(|m| m.modified()).ok();
        let dst_time = std::fs::metadata(dst_path).and_then(|m| m.modified()).ok();
        match (src_time, dst_time) {
            (Some(src), Some(dst)) => src > dst,
            _ => true,
        }
    }

    pub fn copy_to_documents(&self, src_file: &Path) -> Result<Option<PathBuf>> {
        let Some(documents_path) = self.get_documents_path() else {
            return Ok(None);
        };
        let dst_path = documents_path.join(
            src_file
                .file_name()
                .ok_or_else(|| NarouError::Conversion("Invalid source filename".into()))?,
        );
        std::fs::copy(src_file, &dst_path)?;
        if crate::compat::load_local_setting_list("economy")
            .iter()
            .any(|v| v == "send_delete")
        {
            let _ = std::fs::remove_file(src_file);
        }
        Ok(Some(dst_path))
    }

    /// `convert.rotate-image` / `convert.image-*` 用の一時 INI を作る。
    ///
    /// 対象は外部ツールが AozoraEpub3_Lite の実行ファイル (`AozoraEpub3_Lite.exe`
    /// 等、Java ではないもの) のときだけ。Lite CLI は `-i <file>` で指定した
    /// INI を `AozoraConfig` に読み、`-i` 無しでは INI を読まない (Java CLI と
    /// 同じ空プロファイルで動く)。空プロファイルは `from_ini` の既定値と同じ
    /// ため、差し替えるのは narou 側の設定項目だけで現行と同じ挙動になる。
    ///
    /// Java 版 `AozoraEpub3.jar` は INI パスを受け取るオプションを持たず、
    /// 起動ディレクトリの `AozoraEpub3.ini` を必ず読む。インストール先の
    /// INI は書き換えない方針のため jar には `None` を返し (本項目は効かない)、
    /// 組み込みエンジン (`epub-engine=lite`) で同じ効果を得られる。
    #[cfg(feature = "native-runtime")]
    fn prepare_rotate_image_ini(
        &self,
        rotation: Option<crate::converter::settings::ImageRotation>,
        compress: Option<crate::converter::image_compress::ImageCompressOptions>,
    ) -> Result<Option<tempfile::NamedTempFile>> {
        let tool_path = self
            .aozora_epub3_path
            .as_ref()
            .ok_or_else(|| NarouError::Conversion("AozoraEpub3 not found".into()))?;
        if tool_path.extension().and_then(|ext| ext.to_str()) == Some("jar") {
            return Ok(None);
        }

        // 一時ファイルは子プロセスが読み終わるまで生存させる (`Drop` で削除)。
        let mut file = tempfile::Builder::new()
            .prefix("narou-aozora-ini-")
            .suffix(".ini")
            .tempfile()?;
        let mut text = String::new();
        if let Some(rotation) = rotation {
            text.push_str("RotateImage=");
            text.push_str(rotation.ini_value());
            text.push('\n');
        }
        if let Some(compress) = compress {
            for (key, value) in crate::converter::image_compress::image_compress_ini_pairs(&compress) {
                text.push_str(key);
                text.push('=');
                text.push_str(&value);
                text.push('\n');
            }
        }
        file.write_all(text.as_bytes())?;
        file.flush()?;
        Ok(Some(file))
    }
}

/// 通常版 (`lite` feature なし) で組み込みエンジンが指定されたときの案内。
#[cfg(feature = "native-runtime")]
pub(crate) fn embedded_epub_engine_unavailable_message() -> &'static str {
    "EPUB の組み込みエンジン (AozoraEpub3_Lite) はこのビルドに含まれていません。\
     GPL 版 (self-update.variant=gpl) に更新するか、\
     convert.epub-engine=external で外部 AozoraEpub3 を指定してください"
}

/// `convert.rotate-image` の設定値を解決する。未設定・`auto`・`ini`・空文字は
/// `None` (= ツール側の `RotateImage` (ini) に従う = 本家準拠の既定)。
///
/// ローカル設定 (`narou setting convert.rotate-image …`) を読む。Worker の
/// `download.epub` は D1 の同じキーを `lib.rs` で読む。
#[cfg(feature = "native-runtime")]
fn rotate_image_override() -> Option<crate::converter::settings::ImageRotation> {
    crate::compat::load_local_setting_string("convert.rotate-image")
        .and_then(|value| crate::converter::settings::ImageRotation::from_setting(&value))
}

#[cfg(feature = "native-runtime")]
fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }

    if cfg!(windows) {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
#[cfg(feature = "native-runtime")]
struct StripError(String);

#[cfg(feature = "native-runtime")]
impl StripError {
    fn invalid_format() -> Self {
        Self("invalid file format".to_string())
    }

    fn no_sources_section() -> Self {
        Self("File doesn't contain the sources section.".to_string())
    }

    fn invalid_srcs_section() -> Self {
        Self("SRCS section num does not point to SRCS.".to_string())
    }
}

#[cfg(feature = "native-runtime")]
impl fmt::Display for StripError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which EPUB engine the environment asks for.
#[cfg(feature = "native-runtime")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpubEngine {
    /// External tool when found, otherwise the embedded engine.
    Auto,
    /// Embedded engine (`lite` feature builds).
    Lite,
    /// External AozoraEpub3, even if the embedded engine is available.
    External,
}

/// `convert.epub-engine` picks the engine; `NAROU_RS_EPUB_ENGINE` overrides it
/// for one run (the Web UI starts conversions as child processes, so the
/// setting is what the browser switches).
#[cfg(feature = "native-runtime")]
fn epub_engine_preference() -> EpubEngine {
    if let Ok(value) = std::env::var("NAROU_RS_EPUB_ENGINE")
        && let Some(engine) = parse_epub_engine(&value)
    {
        return engine;
    }
    crate::compat::load_local_setting_string("convert.epub-engine")
        .or_else(|| crate::compat::load_global_setting_string("convert.epub-engine"))
        .and_then(|value| parse_epub_engine(&value))
        .unwrap_or(EpubEngine::Auto)
}

/// `auto` / `lite` (builtin) / `external` (java); unknown values mean "no
/// preference".
#[cfg(feature = "native-runtime")]
fn parse_epub_engine(value: &str) -> Option<EpubEngine> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(EpubEngine::Auto),
        "lite" | "builtin" => Some(EpubEngine::Lite),
        "external" | "java" => Some(EpubEngine::External),
        _ => None,
    }
}

#[cfg(feature = "native-runtime")]
fn strip_mobi_file(path: &Path) -> std::result::Result<(), StripError> {
    let data = std::fs::read(path).map_err(|e| StripError(e.to_string()))?;
    let stripped = strip_mobi_sources(&data)?;
    std::fs::write(path, stripped).map_err(|e| StripError(e.to_string()))?;
    Ok(())
}

#[cfg(feature = "native-runtime")]
fn strip_mobi_sources(datain: &[u8]) -> std::result::Result<Vec<u8>, StripError> {
    if slice_range(datain, 0x3c, 0x44)? != b"BOOKMOBI" {
        return Err(StripError::invalid_format());
    }

    let num_sections = read_be_u16(datain, 76)? as u32;
    let offset0 = read_be_u32(datain, 78)? as usize;
    let offset1 = read_be_u32(datain, 86)? as usize;
    let mobiheader = slice_range(datain, offset0, offset1)?;
    let srcs_secnum = read_be_u32(mobiheader, 0xe0)?;
    let srcs_cnt = read_be_u32(mobiheader, 0xe4)?;
    if srcs_secnum == u32::MAX || srcs_cnt == 0 {
        return Err(StripError::no_sources_section());
    }

    let next_section = srcs_secnum
        .checked_add(srcs_cnt)
        .ok_or_else(StripError::invalid_format)?;
    if srcs_secnum >= num_sections || next_section > num_sections {
        return Err(StripError::invalid_format());
    }
    let srcs_offset = read_be_u32(datain, 78 + (srcs_secnum as usize * 8))? as usize;
    let next_offset = read_be_u32(datain, 78 + (next_section as usize * 8))? as usize;
    if slice_range(datain, srcs_offset, srcs_offset + 4)? != b"SRCS" {
        return Err(StripError::invalid_srcs_section());
    }
    let srcs_length = next_offset
        .checked_sub(srcs_offset)
        .ok_or_else(StripError::invalid_format)?;
    let remaining_sections = num_sections
        .checked_sub(srcs_cnt)
        .ok_or_else(StripError::invalid_format)?;

    let mut data_file = Vec::new();
    data_file.extend_from_slice(slice_range(datain, 0, 68)?);
    data_file.extend_from_slice(&((remaining_sections * 2) + 1).to_be_bytes());
    data_file.extend_from_slice(slice_range(datain, 72, 76)?);
    data_file.extend_from_slice(&(remaining_sections as u16).to_be_bytes());

    let mut delta = -8i64 * i64::from(srcs_cnt);
    for i in 0..srcs_secnum {
        let offset = i64::from(read_be_u32(datain, 78 + (i as usize * 8))?) + delta;
        if offset < 0 {
            return Err(StripError::invalid_format());
        }
        let flgval = read_be_u32(datain, 82 + (i as usize * 8))?;
        data_file.extend_from_slice(&(offset as u32).to_be_bytes());
        data_file.extend_from_slice(&flgval.to_be_bytes());
    }

    delta -= srcs_length as i64;
    for i in next_section..num_sections {
        let offset = i64::from(read_be_u32(datain, 78 + (i as usize * 8))?) + delta;
        if offset < 0 {
            return Err(StripError::invalid_format());
        }
        let flgval = 2 * (i - srcs_cnt);
        data_file.extend_from_slice(&(offset as u32).to_be_bytes());
        data_file.extend_from_slice(&flgval.to_be_bytes());
    }

    let first_offset = read_be_u32(&data_file, 78)? as usize;
    if first_offset < data_file.len() {
        return Err(StripError::invalid_format());
    }
    data_file.resize(first_offset, 0);
    data_file.extend_from_slice(slice_range(datain, offset0, srcs_offset)?);
    data_file.extend_from_slice(slice_from(datain, srcs_offset + srcs_length)?);

    let new_offset0 = read_be_u32(&data_file, 78)? as usize;
    let new_offset1 = read_be_u32(&data_file, 86)? as usize;
    let mut new_mobiheader = slice_range(&data_file, new_offset0, new_offset1)?.to_vec();
    patch_range(&mut new_mobiheader, 0xe0, &u32::MAX.to_be_bytes())?;
    patch_range(&mut new_mobiheader, 0xe4, &0u32.to_be_bytes())?;
    update_exth121(&mut new_mobiheader, srcs_secnum, srcs_cnt);
    patch_range(&mut data_file, new_offset0, &new_mobiheader)?;

    Ok(data_file)
}

#[cfg(feature = "native-runtime")]
fn update_exth121(mobiheader: &mut [u8], srcs_secnum: u32, srcs_cnt: u32) {
    let Ok(mobi_length) = read_be_u32(mobiheader, 0x14) else {
        return;
    };
    let Ok(exth_flag) = read_be_u32(mobiheader, 0x80) else {
        return;
    };
    if exth_flag & 0x40 == 0 {
        return;
    }

    let exth_start = 16usize.saturating_add(mobi_length as usize);
    let Ok(exth_magic) = slice_range(mobiheader, exth_start, exth_start + 4) else {
        return;
    };
    if exth_magic != b"EXTH" {
        return;
    }
    let Ok(nitems) = read_be_u32(mobiheader, exth_start + 8) else {
        return;
    };

    let mut pos = exth_start + 12;
    for _ in 0..nitems {
        let Ok(item_type) = read_be_u32(mobiheader, pos) else {
            return;
        };
        let Ok(size) = read_be_u32(mobiheader, pos + 4) else {
            return;
        };
        if size < 8 {
            return;
        }
        if item_type == 121 {
            let Ok(boundaryptr) = read_be_u32(mobiheader, pos + 8) else {
                return;
            };
            if srcs_secnum <= boundaryptr {
                let adjusted = boundaryptr.saturating_sub(srcs_cnt).to_be_bytes();
                if patch_range(mobiheader, pos + 8, &adjusted).is_err() {
                    return;
                }
            }
        }
        pos = pos.saturating_add(size as usize);
    }
}

#[cfg(feature = "native-runtime")]
fn read_be_u16(data: &[u8], offset: usize) -> std::result::Result<u16, StripError> {
    let bytes = slice_range(data, offset, offset + 2)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

#[cfg(feature = "native-runtime")]
fn read_be_u32(data: &[u8], offset: usize) -> std::result::Result<u32, StripError> {
    let bytes = slice_range(data, offset, offset + 4)?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(feature = "native-runtime")]
fn patch_range(
    data: &mut [u8],
    offset: usize,
    replacement: &[u8],
) -> std::result::Result<(), StripError> {
    let range = data
        .get_mut(offset..offset + replacement.len())
        .ok_or_else(StripError::invalid_format)?;
    range.copy_from_slice(replacement);
    Ok(())
}

#[cfg(feature = "native-runtime")]
fn slice_range(data: &[u8], start: usize, end: usize) -> std::result::Result<&[u8], StripError> {
    data.get(start..end).ok_or_else(StripError::invalid_format)
}

#[cfg(feature = "native-runtime")]
fn slice_from(data: &[u8], start: usize) -> std::result::Result<&[u8], StripError> {
    data.get(start..).ok_or_else(StripError::invalid_format)
}

#[cfg(feature = "native-runtime")]
struct AozoraInvocation {
    _temp_dir: Option<tempfile::TempDir>,
    input_txt: PathBuf,
    output_dir: PathBuf,
    expected_output_path: PathBuf,
    final_output_path: PathBuf,
}

#[cfg(feature = "native-runtime")]
impl AozoraInvocation {
    fn direct(input_txt: &Path, output_dir: &Path, final_output_path: &Path) -> Self {
        Self {
            _temp_dir: None,
            input_txt: input_txt.to_path_buf(),
            output_dir: output_dir.to_path_buf(),
            expected_output_path: final_output_path.to_path_buf(),
            final_output_path: final_output_path.to_path_buf(),
        }
    }

    fn temporary(input_txt: &Path, output_ext: &str, final_output_path: &Path) -> Result<Self> {
        let temp_dir = tempfile::Builder::new()
            .prefix("narou-rs-aozora-")
            .tempdir()?;
        let temp_root = temp_dir.path().to_path_buf();
        let temp_input = temp_root.join("input.txt");
        std::fs::copy(input_txt, &temp_input)?;
        copy_aozora_companion_files(input_txt, &temp_root)?;

        Ok(Self {
            _temp_dir: Some(temp_dir),
            input_txt: temp_input,
            output_dir: temp_root.clone(),
            expected_output_path: temp_root.join(format!("input{}", output_ext)),
            final_output_path: final_output_path.to_path_buf(),
        })
    }

    fn needs_final_copy(&self) -> bool {
        self.expected_output_path != self.final_output_path
    }
}

#[cfg(feature = "native-runtime")]
fn prepare_aozora_invocation(
    input_txt: &Path,
    output_dir: &Path,
    output_ext: &str,
    final_output_path: &Path,
) -> Result<AozoraInvocation> {
    if should_use_aozora_temp_workspace(input_txt, output_dir) {
        AozoraInvocation::temporary(input_txt, output_ext, final_output_path)
    } else {
        Ok(AozoraInvocation::direct(
            input_txt,
            output_dir,
            final_output_path,
        ))
    }
}

#[cfg(feature = "native-runtime")]
fn should_use_aozora_temp_workspace(input_txt: &Path, output_dir: &Path) -> bool {
    cfg!(windows)
        && (path_contains_windows_aozora_risky_chars(input_txt)
            || path_contains_windows_aozora_risky_chars(output_dir))
}

#[cfg(feature = "native-runtime")]
fn path_contains_windows_aozora_risky_chars(path: &Path) -> bool {
    let path_text = path.to_string_lossy();
    windows_31j_encode_has_errors(&path_text)
        || path_text.chars().any(is_windows_aozora_mapping_risky_char)
}

#[cfg(feature = "native-runtime")]
fn windows_31j_encode_has_errors(text: &str) -> bool {
    let (_, _, had_errors) = SHIFT_JIS.encode(text);
    had_errors
}

#[cfg(feature = "native-runtime")]
fn is_windows_aozora_mapping_risky_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{301C}'
            | '\u{FF5E}'
            | '\u{2212}'
            | '\u{FF0D}'
            | '\u{00A2}'
            | '\u{FFE0}'
            | '\u{00A3}'
            | '\u{FFE1}'
            | '\u{00AC}'
            | '\u{FFE2}'
            | '\u{203C}'
            | '\u{2047}'
            | '\u{2048}'
            | '\u{2049}'
            | '\u{FE0E}'
            | '\u{FE0F}'
    )
}

#[cfg(feature = "native-runtime")]
fn copy_aozora_companion_files(input_txt: &Path, temp_root: &Path) -> Result<()> {
    let Some(src_dir) = input_txt.parent() else {
        return Ok(());
    };

    // 手書きテキストは任意の `cover.*` を参照し得るため、実在する分をすべて
    // 運ぶ (表示・`-c 0` の選択は AozoraEpub3 側に任せる)。
    for ext in [".jpg", ".png", ".jpeg"] {
        let name = format!("cover{}", ext);
        let src = src_dir.join(&name);
        if src.is_file() {
            std::fs::copy(&src, temp_root.join(name))?;
        }
    }

    copy_dir_contents_if_exists(&src_dir.join("挿絵"), &temp_root.join("挿絵"))
}

#[cfg(feature = "native-runtime")]
fn copy_dir_contents_if_exists(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_contents_if_exists(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            if let Some(parent) = dst_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(feature = "native-runtime")]
fn move_aozora_output(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }

    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
        }
    }
}

#[cfg(feature = "native-runtime")]
fn normalize_windows_verbatim_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if cfg!(windows) && raw.starts_with(r"\\?\") {
        PathBuf::from(raw.trim_start_matches(r"\\?\"))
    } else {
        path.to_path_buf()
    }
}

#[cfg(feature = "native-runtime")]
fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return normalize_windows_verbatim_path(path);
    }

    match std::env::current_dir() {
        Ok(cwd) => normalize_windows_verbatim_path(&cwd.join(path)),
        Err(_) => path.to_path_buf(),
    }
}

/// ファイルシステムが報告する実パスへ解決してから AozoraEpub3 へ渡す。
///
/// AozoraEpub3 (JDK21 版) は出力パスが `-dst` の *実パス* 配下かを検査し、
/// 外れていれば「出力パスが許可されたディレクトリ外です」で失敗する。検査は
/// 出力ファイルが無い時点で字句的に正規化したパスと比較されるため、`-dst` が
/// junction / シンボリックリンク / 8.3 短縮名 を含む形だと、実際には同じ場所でも
/// 一致せず失敗する。解決できない場合は従来どおり絶対パス化して返す。
#[cfg(feature = "native-runtime")]
fn resolved_path_for_aozora(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .map(|resolved| normalize_windows_verbatim_path(&resolved))
        .unwrap_or_else(|_| absolutize_path(path))
}

#[cfg(feature = "native-runtime")]
fn aozora_output_looks_generated(output_path: &Path, started_at: SystemTime) -> Result<bool> {
    let metadata = std::fs::metadata(output_path)?;
    let modified_is_newer = metadata
        .modified()
        .map(|modified| modified > started_at)
        .unwrap_or(false);
    Ok(modified_is_newer || metadata.len() > 0)
}

#[cfg(feature = "native-runtime")]
fn build_aozora_output_summary(stdout: Option<Vec<u8>>, stderr: Option<Vec<u8>>) -> String {
    let stdout_text = stdout
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let stderr_text = stderr
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(&b).into_owned());

    let mut summary = String::new();
    if let Some(text) = stdout_text {
        summary.push_str("\nAozoraEpub3 stdout:\n");
        summary.push_str(&truncate_output_for_error(&text));
    }
    if let Some(text) = stderr_text {
        summary.push_str("\nAozoraEpub3 stderr:\n");
        summary.push_str(&truncate_output_for_error(&text));
    }
    summary
}

#[cfg(feature = "native-runtime")]
fn truncate_output_for_error(text: &str) -> String {
    const MAX_LINES: usize = 80;
    const MAX_BYTES: usize = 16 * 1024;

    let mut lines: Vec<&str> = text.lines().collect();
    let mut suffix = String::new();
    if lines.len() > MAX_LINES {
        let dropped = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
        suffix.push('\n');
        suffix.push_str(&format!("... ({} earlier lines omitted)", dropped));
    }

    let mut result = lines.join("\n");
    result.push_str(&suffix);
    if result.len() > MAX_BYTES {
        result.truncate(MAX_BYTES);
        result.push_str("\n... (output truncated)");
    }
    result
}

#[cfg(feature = "native-runtime")]
fn decode_ibunko_html_entities(text: &str) -> String {
    let mut data = text
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    decode_numeric_entities(&mut data);
    data
}

#[cfg(all(windows, feature = "native-runtime"))]
fn find_windows_volume_root(volume_name: &str) -> Option<PathBuf> {
    for letter in b'A'..=b'Z' {
        let drive = format!("{}:\\", letter as char);
        let path = PathBuf::from(&drive);
        if !path.exists() {
            continue;
        }

        if volume_matches(&drive, volume_name) {
            return Some(path);
        }
    }
    None
}

#[cfg(all(not(windows), feature = "native-runtime"))]
fn find_windows_volume_root(_volume_name: &str) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn volume_matches(root: &str, expected: &str) -> bool {
    let mut root_wide = std::ffi::OsStr::new(root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let mut name_buffer = vec![0u16; 261];
    let mut serial = 0u32;

    let ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_mut_ptr(),
            name_buffer.as_mut_ptr(),
            name_buffer.len() as u32,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return false;
    }

    let name_len = name_buffer
        .iter()
        .position(|ch| *ch == 0)
        .unwrap_or(name_buffer.len());
    let label = String::from_utf16_lossy(&name_buffer[..name_len]);
    let serial_text = format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF);
    label.eq_ignore_ascii_case(expected) || serial_text.eq_ignore_ascii_case(expected)
}

#[cfg(feature = "native-runtime")]
fn find_unix_volume_root(volume_name: &str) -> Option<PathBuf> {
    let mut roots = vec![PathBuf::from("/media"), PathBuf::from("/mnt")];
    if let Some(home) = home_dir()
        && let Some(user) = home.file_name().and_then(|v| v.to_str())
    {
        roots.push(PathBuf::from("/run/media").join(user));
        roots.push(PathBuf::from("/media").join(user));
    }

    for root in roots {
        let path = root.join(volume_name);
        if path.is_dir() {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
#[cfg(feature = "native-runtime")]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(not(feature = "lite"))]
    use super::EpubEngine;
    #[cfg(windows)]
    use super::normalize_windows_verbatim_path;
    use super::{
        Device, OutputManager, StripError, build_aozora_output_summary,
        decode_ibunko_html_entities, path_contains_windows_aozora_risky_chars,
        prepare_aozora_invocation, strip_mobi_sources, truncate_output_for_error,
    };

    fn test_output_manager(device: Device) -> OutputManager {
        OutputManager {
            device,
            aozora_epub3_path: None,
            kindlegen_path: None,
            verbose: false,
            no_strip: false,
            use_dakuten_font: false,
            yokogaki: false,
            #[cfg(feature = "lite")]
            lite_epub: None,
        }
    }

    fn create_test_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join("converter-device")
            .join(format!("{name}-{unique}"));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stringify_args(args: Vec<std::ffi::OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn kobo_matches_kepub_output_suffix() {
        assert!(Device::Kobo.matches_ebook_file(Path::new("novel.kepub.epub")));
        assert!(!Device::Kobo.matches_ebook_file(Path::new("novel.epub")));
    }

    #[cfg(not(feature = "lite"))]
    #[test]
    fn standard_build_lite_engine_selection_fails_with_gpl_guidance() {
        let dir = create_test_dir("lite-unavailable");
        let input = dir.join("novel.txt");
        fs::write(&input, "本文").unwrap();
        let manager = test_output_manager(Device::Epub);
        let error = manager
            .epub_output_with_preference(&input, &dir, ".epub", EpubEngine::Lite)
            .unwrap_err()
            .to_string();
        assert!(error.contains("GPL 版"), "{error}");
        assert!(error.contains("self-update.variant=gpl"), "{error}");
        assert!(error.contains("convert.epub-engine=external"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn normalize_windows_verbatim_path_strips_prefix() {
        assert_eq!(
            normalize_windows_verbatim_path(Path::new(r"\\?\C:\Tools\AozoraEpub3\AozoraEpub3.jar")),
            Path::new(r"C:\Tools\AozoraEpub3\AozoraEpub3.jar")
        );
    }

    #[test]
    fn decode_ibunko_html_entities_decodes_ampersand_last() {
        assert_eq!(decode_ibunko_html_entities("&amp;lt;"), "&lt;");
        assert_eq!(decode_ibunko_html_entities("&lt;tag&gt;"), "<tag>");
    }

    #[test]
    fn windows_aozora_risky_chars_are_detected() {
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "title〜.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "title～.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "price¢.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "救世主って誰ですかっ⁉.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "救世主って誰ですかっ⁉︎.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "title‼⁇⁈.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "title♠♡♢♣.txt"
        )));
        assert!(path_contains_windows_aozora_risky_chars(Path::new(
            "title\u{20bb7}.txt"
        )));
        assert!(!path_contains_windows_aozora_risky_chars(Path::new(
            "title①.txt"
        )));
        assert!(!path_contains_windows_aozora_risky_chars(Path::new(
            "普通のタイトル.txt"
        )));
    }

    #[test]
    fn aozora_temp_workspace_copies_assets_for_risky_windows_paths() {
        let dir = create_test_dir("aozora-temp");
        let input = dir.join("title〜.txt");
        fs::write(&input, "title\nauthor\n［＃挿絵（cover.jpg）入る］").unwrap();
        fs::write(dir.join("cover.jpg"), b"cover").unwrap();
        let illust_dir = dir.join("挿絵");
        fs::create_dir_all(&illust_dir).unwrap();
        fs::write(illust_dir.join("1-0.jpg"), b"illust").unwrap();

        let final_output = dir.join("title〜.epub");
        let invocation = prepare_aozora_invocation(&input, &dir, ".epub", &final_output).unwrap();

        if cfg!(windows) {
            assert_ne!(invocation.input_txt, input);
            assert_eq!(
                invocation
                    .expected_output_path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "input.epub"
            );
            assert!(invocation.input_txt.exists());
            assert!(invocation.output_dir.join("cover.jpg").exists());
            assert!(invocation.output_dir.join("挿絵").join("1-0.jpg").exists());
            assert!(invocation.needs_final_copy());
        } else {
            assert_eq!(invocation.input_txt, input);
            assert_eq!(invocation.expected_output_path, final_output);
            assert!(!invocation.needs_final_copy());
        }
    }

    #[test]
    fn aozora_temp_workspace_is_used_for_windows_31j_unencodable_paths() {
        let dir = create_test_dir("aozora-temp-cp932");
        let input = dir.join("title♠.txt");
        fs::write(&input, "title\nauthor\nbody").unwrap();

        let final_output = dir.join("title♠.epub");
        let invocation = prepare_aozora_invocation(&input, &dir, ".epub", &final_output).unwrap();

        if cfg!(windows) {
            assert_ne!(invocation.input_txt, input);
            assert_eq!(
                invocation
                    .expected_output_path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "input.epub"
            );
            assert!(invocation.needs_final_copy());
        } else {
            assert_eq!(invocation.input_txt, input);
            assert_eq!(invocation.expected_output_path, final_output);
            assert!(!invocation.needs_final_copy());
        }
    }

    #[test]
    fn kindle_aozora_args_match_ruby_flags() {
        let dir = create_test_dir("kindle-args");
        let input = dir.join("novel.txt");
        fs::write(&input, "test").unwrap();
        fs::write(dir.join("cover.jpg"), b"cover").unwrap();

        let manager = test_output_manager(Device::Mobi).with_yokogaki(true);
        let args = stringify_args(manager.build_aozora_epub3_args(&input, &dir, ".epub", None));

        assert_eq!(args[0], "-enc");
        assert_eq!(args[1], "UTF-8");
        assert_eq!(args[2], "-of");
        assert!(args.windows(2).any(|pair| pair == ["-device", "kindle"]));
        assert!(args.windows(2).any(|pair| pair == ["-c", "0"]));
        assert!(args.contains(&"-hor".to_string()));
        assert!(!args.contains(&"-ext".to_string()));
        // The paths handed over are resolved, so AozoraEpub3 still has to see
        // the same file (its output check compares real paths).
        let input_arg = PathBuf::from(args.last().unwrap());
        assert_eq!(
            fs::canonicalize(&input_arg).unwrap(),
            fs::canonicalize(&input).unwrap()
        );
    }

    /// AozoraEpub3 (JDK21) rejects an output whose `-dst` directory resolves
    /// elsewhere, so the arguments must carry the resolved path.
    #[cfg(windows)]
    #[test]
    fn aozora_args_resolve_the_output_directory() {
        let dir = create_test_dir("junction-args");
        let target = dir.join("target");
        fs::create_dir_all(target.join("novel")).unwrap();
        let link = dir.join("link");
        let created = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
            && link.is_dir();
        if !created {
            // Junction creation needs NTFS and a permitted parent directory.
            return;
        }
        let novel_dir = link.join("novel");
        let input = novel_dir.join("novel.txt");
        fs::write(&input, "test").unwrap();

        let manager = test_output_manager(Device::Epub);
        let args = stringify_args(manager.build_aozora_epub3_args(&input, &novel_dir, ".epub", None));

        let dst_index = args.iter().position(|arg| arg == "-dst").unwrap();
        let dst = PathBuf::from(&args[dst_index + 1]);
        let resolved = normalize_windows_verbatim_path(&fs::canonicalize(&dst).unwrap());
        assert_eq!(dst, resolved, "-dst must already be the resolved directory");
        let input_arg = PathBuf::from(args.last().unwrap());
        assert_eq!(
            fs::canonicalize(&input_arg).unwrap(),
            fs::canonicalize(&input).unwrap()
        );
    }

    #[test]
    fn kobo_aozora_args_use_kepub_extension_only() {
        let dir = create_test_dir("kobo-args");
        let input = dir.join("novel.txt");
        fs::write(&input, "test").unwrap();

        let manager = test_output_manager(Device::Kobo);
        let args = stringify_args(manager.build_aozora_epub3_args(&input, &dir, ".kepub.epub", None));

        assert!(args.windows(2).any(|pair| pair == ["-ext", ".kepub.epub"]));
        assert!(!args.contains(&"-device".to_string()));
        assert!(!args.contains(&"-hor".to_string()));
    }

    #[test]
    fn strip_mobi_sources_rejects_non_mobi_input() {
        let err = strip_mobi_sources(b"not-a-mobi").unwrap_err();
        assert_eq!(err.to_string(), StripError::invalid_format().to_string());
    }

    #[test]
    fn strip_mobi_sources_reports_missing_srcs_section() {
        let mut data = vec![0u8; 512];
        data[0x3c..0x44].copy_from_slice(b"BOOKMOBI");
        data[76..78].copy_from_slice(&2u16.to_be_bytes());
        data[78..82].copy_from_slice(&100u32.to_be_bytes());
        data[86..90].copy_from_slice(&400u32.to_be_bytes());
        data[100 + 0xe0..100 + 0xe4].copy_from_slice(&u32::MAX.to_be_bytes());
        data[100 + 0xe4..100 + 0xe8].copy_from_slice(&0u32.to_be_bytes());

        let err = strip_mobi_sources(&data).unwrap_err();
        assert_eq!(
            err.to_string(),
            StripError::no_sources_section().to_string()
        );
    }

    #[test]
    fn aozora_output_summary_includes_stdout_and_stderr() {
        let summary = build_aozora_output_summary(
            Some(b"stdout line\n".to_vec()),
            Some(b"stderr line\n".to_vec()),
        );
        assert!(summary.contains("AozoraEpub3 stdout"));
        assert!(summary.contains("stdout line"));
        assert!(summary.contains("AozoraEpub3 stderr"));
        assert!(summary.contains("stderr line"));
    }

    #[test]
    fn aozora_output_summary_omits_empty_streams() {
        let summary = build_aozora_output_summary(Some(b"only stdout".to_vec()), Some(Vec::new()));
        assert!(summary.contains("only stdout"));
        assert!(!summary.contains("stderr"));
    }

    #[test]
    fn aozora_output_summary_is_empty_when_nothing_captured() {
        let summary = build_aozora_output_summary(None, None);
        assert!(summary.is_empty());
    }

    #[test]
    fn truncate_output_for_error_limits_lines_and_bytes() {
        let many_lines: String = (0..100).map(|i| format!("line {}\n", i)).collect();
        let truncated = truncate_output_for_error(&many_lines);
        assert!(truncated.contains("... (20 earlier lines omitted)"));
        let line_count = truncated.lines().count();
        assert!(line_count <= 82, "expected <= 82, got {}", line_count);
    }
}
