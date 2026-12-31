//! Setting variable metadata shared between CLI commands and web API.
//!
//! Types and data that describe the setting variables available in narou.rs,
//! matching narou.rb's SETTING_VARIABLES / SETTING_TAB_NAMES.

/// Variable type for a setting
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VarType {
    Boolean,
    Integer,
    Float,
    String,
    Select,
    Multiple,
    Directory,
}

/// Metadata for a setting variable
#[derive(Debug, Clone, serde::Serialize)]
pub struct VarInfo {
    pub var_type: VarType,
    pub help: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub invisible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub select_keys: Option<Vec<String>>,
}

/// Collection of local and global setting variables
pub struct SettingVariables {
    pub local: Vec<(&'static str, VarInfo)>,
    pub global: Vec<(&'static str, VarInfo)>,
}

pub fn default_local_setting_value(name: &str) -> Option<serde_yaml::Value> {
    match name {
        "convert.dc-subject-exclude-tags" => Some(serde_yaml::Value::String("404,end".to_string())),
        "download.interval" => serde_yaml::to_value(0.7f64).ok(),
        "download.wait-steps" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(0))),
        "download.narou-api.interval" => serde_yaml::to_value(1.0f64).ok(),
        "download.narou-api.user-agent" => Some(serde_yaml::Value::String("Narou RS".to_string())),
        "folder-length-limit" | "filename-length-limit" => {
            Some(serde_yaml::Value::Number(serde_yaml::Number::from(50)))
        }
        "time-zone" => Some(serde_yaml::Value::String("Asia/Tokyo".to_string())),
        "user-agent" => Some(serde_yaml::Value::String("auto".to_string())),
        "tag.show-novel" => Some(serde_yaml::Value::Bool(false)),
        "tag.show-manga" => Some(serde_yaml::Value::Bool(true)),
        "tag.attributes-enabled" => Some(serde_yaml::Value::Bool(false)),
        "queue.max-retries" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(3))),
        "queue.retry-backoff" => {
            Some(serde_yaml::Value::String("1m,5m,15m".to_string()))
        }
        "update.max-parallel-domains" => {
            Some(serde_yaml::Value::Number(serde_yaml::Number::from(4)))
        }
        "server-profile" => Some(serde_yaml::Value::String("local".to_string())),
        "logging.level" => Some(serde_yaml::Value::String("info".to_string())),
        "s3.content-backend" => Some(serde_yaml::Value::String("sqlite".to_string())),
        "s3.timeout-seconds" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(60))),
        "s3.max-retries" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(3))),
        "s3.max-connections" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(4))),
        "cache.max-bytes" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(
            512u64 * 1024 * 1024,
        ))),
        "download.parallel" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(2))),
        "convert.parallel" => Some(serde_yaml::Value::Number(serde_yaml::Number::from(1))),
        _ => None,
    }
}

/// Default values for global-scope settings that have a meaningful default
/// when not stored (currently only the browser EPUB conversion switch).
pub fn default_global_setting_value(name: &str) -> Option<serde_yaml::Value> {
    match name {
        "convert.browser-epub" => Some(serde_yaml::Value::Bool(true)),
        _ => None,
    }
}

impl SettingVariables {
    pub fn get(&self, name: &str) -> Option<&VarInfo> {
        for (n, info) in &self.local {
            if *n == name {
                return Some(info);
            }
        }
        for (n, info) in &self.global {
            if *n == name {
                return Some(info);
            }
        }
        None
    }
}

/// Returns the tab assignment for a setting variable name.
/// Matches narou.rb's SETTING_VARIABLES tab assignments.
pub fn tab_for_setting(name: &str) -> Option<&'static str> {
    if name.starts_with("default.") {
        return Some("default");
    }
    if name.starts_with("force.") {
        return Some("force");
    }
    if name.starts_with("default_args.") {
        return Some("command");
    }
    match name {
        // local → general
        "device"
        | "hotentry"
        | "concurrency"
        | "logging"
        | "update.interval"
        | "update.strong"
        | "update.disabled-author-tracking"
        | "update.convert-only-new-arrival"
        | "update.sort-by"
        | "update.auto-schedule.enable"
        | "update.auto-schedule"
        | "update.auto-schedule.timezone"
        | "update.max-parallel-domains"
        | "convert.copy-to"
        | "convert.copy-zip-to"
        | "convert.copy-to-grouping"
        | "convert.make-zip"
        | "convert.no-open"
        | "convert.multi-device"
        | "convert.filename-to-ncode"
        | "convert.add-dc-subject-to-epub"
        | "convert.dc-subject-exclude-tags"
        | "convert.rotate-image"
        | "convert.image-compress"
        | "convert.image-jpeg-quality"
        | "convert.image-max-width"
        | "convert.image-max-height"
        | "send.without-freeze"
        | "convert.section-cache"
        | "convert.keep-txt"
        | "sqlite.mirror-files"
        | "auto-add-tags"
        | "tag.show-novel"
        | "tag.show-manga"
        | "tag.attributes-enabled"
        | "s3.asset-backend"
        | "s3.endpoint"
        | "s3.bucket"
        | "s3.region"
        | "s3.prefix"
        | "s3.access-key-id"
        | "s3.secret-access-key"
        | "server-profile"
        | "s3.content-backend"
        | "s3.timeout-seconds"
        | "s3.max-retries"
        | "s3.max-connections"
        | "cache.dir"
        | "cache.max-bytes"
        | "tmp.dir"
        | "logging.level"
        | "download.parallel"
        | "convert.parallel" => Some("general"),

        // local → detail
        "hotentry.auto-mail"
        | "mail.attachment-filename-pattern"
        | "mail.attachment-filename-replacement"
        | "logging.format-filename"
        | "logging.format-timestamp"
        | "download.interval"
        | "download.wait-steps"
        | "download.narou-api.interval"
        | "download.narou-api.user-agent"
        | "download.use-subdirectory"
        | "download.relay-sites"
        | "download.browser-token"
        | "download.choices-of-digest-options"
        | "send.backup-bookmark"
        | "multiple-delimiter"
        | "economy"
        | "guard-spoiler"
        | "normalize-filename"
        | "convert.inspect"
        | "folder-length-limit"
        | "filename-length-limit"
        | "ebook-filename-length-limit"
        | "time-zone"
        | "user-agent"
        | "queue.max-retries"
        | "queue.retry-backoff"
        | "narou-compat" => Some("detail"),

        // local → webui
        "webui.theme"
        | "webui.table.reload-timing"
        | "webui.performance-mode"
        | "webui.new-tag-color"
        | "webui.tag-sort-order"
        | "webui.debug-mode" => Some("webui"),

        // global → global
        "difftool"
        | "difftool.arg"
        | "no-color"
        | "color-parser"
        | "server-port"
        | "server-ws-port"
        | "server-bind"
        | "server-digest-auth.enable"
        | "server-digest-auth.user"
        | "server-digest-auth.password"
        | "server-digest-auth.hashed-password"
        | "server-basic-auth.enable"
        | "server-basic-auth.user"
        | "server-basic-auth.password"
        | "server-ws-add-accepted-domains"
        | "server-add-accepted-hosts"
        | "external-api.require-token"
        | "external-api.allowed-origins"
        | "self-update.variant"
        | "convert.epub-engine"
        | "convert.epub-font"
        | "convert.browser-epub"
        | "over18" => Some("global"),

        _ => None,
    }
}

/// WEB UI theme names
pub const WEBUI_THEME_NAMES: &[&str] = &[
    "Cerulean",
    "Darkly",
    "Readable",
    "Slate",
    "Superhero",
    "United",
];

/// Command names that support `default_args.*`.
pub const DEFAULT_ARG_COMMAND_NAMES: &[&str] = &[
    "alias", "backup", "browser", "clean", "console", "convert", "csv", "diff", "download",
    "folder", "freeze", "help", "init", "inspect", "list", "log", "mail", "remove", "restore346", "send",
    "setting", "tag", "trace", "update", "version", "web",
];

pub fn default_arg_command_names() -> &'static [&'static str] {
    DEFAULT_ARG_COMMAND_NAMES
}

pub fn is_known_default_arg_name(name: &str) -> bool {
    name.strip_prefix("default_args.")
        .is_some_and(|cmd| DEFAULT_ARG_COMMAND_NAMES.contains(&cmd))
}

/// Per-novel setting variable metadata (used for default.*/force.* tabs)
pub fn original_setting_var_infos() -> Vec<(&'static str, VarInfo)> {
    let info = |vt: VarType, help: &'static str| VarInfo {
        var_type: vt,
        help,
        invisible: true,
        select_keys: None,
    };
    let select = |help: &'static str, keys: Vec<&'static str>| VarInfo {
        var_type: VarType::Select,
        help,
        invisible: true,
        select_keys: Some(keys.iter().map(|s| s.to_string()).collect()),
    };

    vec![
        ("enable_yokogaki", info(VarType::Boolean, "横書きにする")),
        (
            "enable_inspect",
            info(
                VarType::Boolean,
                "小説に対する各種調査を実行する。結果を表示するには narou inspect コマンドを使用",
            ),
        ),
        (
            "enable_convert_num_to_kanji",
            info(VarType::Boolean, "数字の漢数字変換を有効にする"),
        ),
        (
            "enable_kanji_num_with_units",
            info(VarType::Boolean, "漢数字変換した場合、千・万などに変換する"),
        ),
        (
            "kanji_num_with_units_lower_digit_zero",
            info(
                VarType::Integer,
                "〇(ゼロ)が最低この数字以上付いてないと千・万などをつける対象にしない",
            ),
        ),
        (
            "enable_alphabet_force_zenkaku",
            info(
                VarType::Boolean,
                "アルファベットを強制的に全角にする。false の場合は英文は半角、8文字未満の英単語は全角になる",
            ),
        ),
        (
            "disable_alphabet_word_to_zenkaku",
            info(
                VarType::Boolean,
                "enable_alphabet_force_zenkaku が false の場合に、8文字未満の英単語を全角にする機能を抑制する。英文中にルビがふってあり、英文ではなく英単語と認識されて全角化されてしまう場合などに使用",
            ),
        ),
        (
            "enable_half_indent_bracket",
            info(VarType::Boolean, "行頭かぎ括弧に二分アキを挿入する"),
        ),
        (
            "enable_auto_indent",
            info(
                VarType::Boolean,
                "自動行頭字下げ機能。行頭字下げが行われているかを判断し、適切に行頭字下げをするか",
            ),
        ),
        (
            "enable_force_indent",
            info(
                VarType::Boolean,
                "行頭字下げを必ず行うか。enable_auto_indent の設定は無視される",
            ),
        ),
        (
            "enable_auto_join_in_brackets",
            info(
                VarType::Boolean,
                "かぎ括弧内自動連結を有効にする\n例)\n「～～～！\n　＊＊＊？」  → 「～～～！　＊＊＊？」",
            ),
        ),
        (
            "enable_auto_join_line",
            info(
                VarType::Boolean,
                "行末が読点で終わっている部分を出来るだけ連結する",
            ),
        ),
        (
            "enable_enchant_midashi",
            info(
                VarType::Boolean,
                "［＃改ページ］直後の行に中見出しを付与する（テキストファイルを直接変換する場合のみの設定）",
            ),
        ),
        (
            "enable_author_comments",
            info(
                VarType::Boolean,
                "作者コメントを検出する（テキストファイルを直接変換する場合のみの設定）",
            ),
        ),
        (
            "enable_erase_introduction",
            info(VarType::Boolean, "前書きを削除する"),
        ),
        (
            "enable_erase_postscript",
            info(VarType::Boolean, "後書きを削除する"),
        ),
        (
            "enable_ruby",
            info(VarType::Boolean, "ルビ処理を有効にする"),
        ),
        (
            "enable_illust",
            info(VarType::Boolean, "挿絵タグを有効にする（false なら削除）"),
        ),
        (
            "enable_transform_fraction",
            info(
                VarType::Boolean,
                "○／×表記を×分の○表記に変換する。日付表記(10/23)と誤爆しやすいので注意",
            ),
        ),
        (
            "enable_transform_date",
            info(
                VarType::Boolean,
                "日付表記(20yy/mm/dd)を任意の形式(date_formatで指定)に変換する",
            ),
        ),
        (
            "date_format",
            info(VarType::String, "書式は http://bit.ly/date_format を参考"),
        ),
        (
            "enable_convert_horizontal_ellipsis",
            info(
                VarType::Boolean,
                "中黒(・)を並べて三点リーダーもどきにしているのを三点リーダーに変換する",
            ),
        ),
        (
            "enable_convert_page_break",
            info(
                VarType::Boolean,
                "`to_page_break_threshold` で設定した個数以上連続する空行を改ページに変換する",
            ),
        ),
        (
            "to_page_break_threshold",
            info(
                VarType::Integer,
                "ここで設定した値が `enable_convert_page_break` に反映される",
            ),
        ),
        (
            "enable_dakuten_font",
            info(
                VarType::Boolean,
                "濁点表現をNarou.rbで処理する(濁点フォントを使用する)。false の場合はAozoraEpub3に任せる",
            ),
        ),
        (
            "enable_display_end_of_book",
            info(VarType::Boolean, "小説の最後に本を読み終わった表示をする"),
        ),
        (
            "enable_add_date_to_title",
            info(
                VarType::Boolean,
                "変換後の小説のタイトルに最新話掲載日や更新日等の日付を付加する",
            ),
        ),
        (
            "title_date_format",
            info(
                VarType::String,
                "enable_add_date_to_title で付与する日付のフォーマット。書式は http://bit.ly/date_format を参照。\nNarou.rb専用の書式として下記のものも使用可能。\n$t 小説のタイトル($tを使った場合はtitle_date_alignは無視される)\n$s 2045年までの残り時間(10分単位の4桁の36進数)\n$ns 小説が掲載されているサイト名\n$nt 小説種別（短編 or 連載）\n$ntag 小説のタグをカンマ区切りにしたもの",
            ),
        ),
        (
            "title_date_align",
            select(
                "enable_add_date_to_title が有効な場合に付与される日付の位置。left(タイトルの前) か right(タイトルの後)。title_date_format で $t を使用した場合この設定は無視される",
                vec!["left", "right"],
            ),
        ),
        (
            "title_date_target",
            select(
                "enable_add_date_to_title で付与する日付の種類。\ngeneral_lastup(最新話掲載日),last_update(更新日),new_arrivals_date(新着を確認した日),convert(変換した日)",
                vec![
                    "general_lastup",
                    "last_update",
                    "new_arrivals_date",
                    "convert",
                ],
            ),
        ),
        (
            "enable_ruby_youon_to_big",
            info(
                VarType::Boolean,
                "ルビの拗音(ぁ、ぃ等)を商業書籍のように大きくする",
            ),
        ),
        (
            "enable_pack_blank_line",
            info(VarType::Boolean, "縦書きで読みやすいように空行を減らす"),
        ),
        (
            "enable_kana_ni_to_kanji_ni",
            info(
                VarType::Boolean,
                "漢字の二と間違えてカタカナのニを使っていそうなのを、漢字に直す",
            ),
        ),
        (
            "enable_insert_word_separator",
            info(
                VarType::Boolean,
                "単語選択がしやすいように単語単位の区切りデータを挿入する（Kindle専用）※Kindle ファームウェア 5.9.6.1 から MOBI ファイルでも単語選択が可能になったので、この機能を使う必要がなくなりました",
            ),
        ),
        (
            "enable_insert_char_separator",
            info(
                VarType::Boolean,
                "文字選択がしやすいように１文字ずつ区切りデータを挿入する（Kindle専用。enable_insert_word_separator が有効な場合無この設定は無視される）※Kindle ファームウェア 5.9.6.1 から MOBI ファイルでも単語選択が可能になったので、この機能を使う必要がなくなりました",
            ),
        ),
        (
            "enable_strip_decoration_tag",
            info(
                VarType::Boolean,
                "HTMLの装飾系タグを削除する（主にArcadiaの作品に影響）",
            ),
        ),
        (
            "enable_strip_title_prefix",
            info(
                VarType::Boolean,
                "タイトル先頭の【…】《…》〈…〉［…］[...] を連続して削除し、一覧表示・作品内タイトル・出力ファイル名に反映する。設定後の新規取得ではフォルダ名にも反映し、既存フォルダ名は維持する。取得元のタイトルは raw_title として内部に保持する",
            ),
        ),
        (
            "enable_add_end_to_title",
            info(VarType::Boolean, "完結済み小説のタイトルに(完結)と表示する"),
        ),
        (
            "enable_prolonged_sound_mark_to_dash",
            info(
                VarType::Boolean,
                "長音記号を２つ以上つなげている場合に全角ダッシュに置換する",
            ),
        ),
        (
            "cut_old_subtitles",
            info(
                VarType::Integer,
                "１話目から指定した話数分、変換の対象外にする。全話数分以上の数値を指定した場合、最新話だけ変換する",
            ),
        ),
        (
            "slice_size",
            info(
                VarType::Integer,
                "小説が指定した話数より多い場合、指定した話数ごとに分割する。cut_old_subtitlesで処理した後の話数を対象に処理する",
            ),
        ),
        (
            "author_comment_style",
            select(
                "作者コメント(前書き・後書き)の装飾方法を指定する。KoboやAdobe Digital Editionでは「CSSで装飾」にするとデザインが崩れるのでそれ以外を推奨。css:CSSで装飾、simple:シンプルに段落、plain:装飾しない",
                vec!["css", "simple", "plain"],
            ),
        ),
        (
            "novel_author",
            info(
                VarType::String,
                "小説の著者名を変更する。作品内著者名及び出力ファイル名に影響する",
            ),
        ),
        (
            "novel_title",
            info(
                VarType::String,
                "小説のタイトルを変更する。作品内タイトル及び出力ファイル名に影響する",
            ),
        ),
        (
            "output_filename",
            info(
                VarType::String,
                "出力ファイル名を任意の文字列に変更する。convert.filename-to-ncode の設定よりも優先される。※拡張子を含めないで下さい",
            ),
        ),
    ]
}

/// Local setting variable metadata
pub fn setting_variables() -> SettingVariables {
    let vis = |vt: VarType, help: &'static str| VarInfo {
        var_type: vt,
        help,
        invisible: false,
        select_keys: None,
    };
    let invis = |vt: VarType, help: &'static str| VarInfo {
        var_type: vt,
        help,
        invisible: true,
        select_keys: None,
    };
    let invis_sel = |help: &'static str, keys: Vec<&'static str>| VarInfo {
        var_type: VarType::Select,
        help,
        invisible: true,
        select_keys: Some(keys.iter().map(|s| s.to_string()).collect()),
    };
    let sel = |help: &'static str, keys: Vec<&'static str>| VarInfo {
        var_type: VarType::Select,
        help,
        invisible: false,
        select_keys: Some(keys.iter().map(|s| s.to_string()).collect()),
    };
    let multi = |help: &'static str, keys: Vec<&'static str>| VarInfo {
        var_type: VarType::Multiple,
        help,
        invisible: false,
        select_keys: Some(keys.iter().map(|s| s.to_string()).collect()),
    };

    let local_vars = vec![
        (
            "device",
            sel(
                "変換、送信対象の端末(sendの--help参照)",
                vec!["kindle", "kobo", "epub", "ibunko", "reader", "ibooks"],
            ),
        ),
        (
            "hotentry",
            vis(VarType::Boolean, "新着投稿だけをまとめたデータを作る"),
        ),
        (
            "hotentry.auto-mail",
            vis(
                VarType::Boolean,
                "hotentryをメールで送る(mail設定済みの場合)",
            ),
        ),
        (
            "mail.attachment-filename-pattern",
            vis(
                VarType::String,
                "メール添付ファイル名だけに適用する正規表現。例: ^\\[[^\\]]+\\](.*)$",
            ),
        ),
        (
            "mail.attachment-filename-replacement",
            vis(
                VarType::String,
                "一致部分の置換文字列。捕捉は $1 や $name で指定する。例: $1",
            ),
        ),
        (
            "concurrency",
            vis(
                VarType::Boolean,
                "ダウンロードと変換の同時実行を有効にする。有効にするとログの出力方式が変更される",
            ),
        ),
        (
            "concurrency.format-queue-text",
            invis(
                VarType::String,
                "同時実行時の変換キュー表示テキストのフォーマット",
            ),
        ),
        (
            "concurrency.format-queue-style",
            vis(
                VarType::String,
                "同時実行時の変換キュー表示スタイルのフォーマット",
            ),
        ),
        (
            "logging",
            vis(
                VarType::Boolean,
                "ログの保存を有効にする。保存場所はlogフォルダ。concurrencyが有効な場合、変換ログだけ別ファイルに出力される",
            ),
        ),
        (
            "logging.format-filename",
            vis(
                VarType::String,
                "ログファイル名のフォーマット。日付でファイルを分けたくなければ固定ファイル名にする。書式は http://bit.ly/date_format 参照",
            ),
        ),
        (
            "logging.format-timestamp",
            vis(
                VarType::String,
                "ログ内のタイムスタンプのフォーマット。タイムスタンプを記録したくなければ $none とだけ入力",
            ),
        ),
        (
            "update.interval",
            vis(
                VarType::Float,
                "更新時に各作品間で指定した秒数待機する(処理時間を含む)。下限は2.5秒",
            ),
        ),
        (
            "update.strong",
            vis(
                VarType::Boolean,
                "改稿日当日の連続更新でも更新漏れが起きないように、中身もチェックして更新を検知する(やや処理が重くなる)",
            ),
        ),
        (
            "update.disabled-author-tracking",
            vis(VarType::Boolean, "更新後の追跡作者からの新作品ダウンロードを停止する"),
        ),
        (
            "update.convert-only-new-arrival",
            vis(VarType::Boolean, "更新時に新着がある場合のみ変換を実行する"),
        ),
        (
            "update.sort-by",
            sel(
                "アップデートを指定した項目順で行う",
                vec![
                    "id",
                    "last_update",
                    "general_lastup",
                    "last_check_date",
                    "title",
                    "author",
                    "sitename",
                    "novel_type",
                    "tags",
                    "general_all_no",
                    "length",
                    "status",
                    "toc_url",
                    "new_arrivals_date",
                ],
            ),
        ),
        (
            "update.auto-schedule.enable",
            vis(VarType::Boolean, "自動アップデート機能を有効にする"),
        ),
        (
            "update.auto-schedule",
            vis(
                VarType::String,
                "自動アップデートする時間を指定する。カンマ区切りで複数指定可能。\n      書式：HHMM (例: 0800,1200,1800 = 8時、12時、18時)",
            ),
        ),
        (
            "update.auto-schedule.timezone",
            vis(
                VarType::String,
                "自動アップデートの HHMM を評価する IANA タイムゾーン。未設定時はローカル時間 (Worker の既定は Asia/Tokyo)",
            ),
        ),
        (
            "update.max-parallel-domains",
            vis(
                VarType::Integer,
                "アップデート時にドメインごとにダウンロードワーカーを並列化する数。同一ドメイン内は常に直列で処理されるためサイトへの負荷を抑えられる。1 で従来の逐次動作 (既定 4)",
            ),
        ),
        (
            "convert.copy-to",
            vis(
                VarType::Directory,
                "変換したらこのフォルダにコピーする\n      ※注意：存在しないフォルダだとエラーになる",
            ),
        ),
        (
            "convert.copy-zip-to",
            vis(
                VarType::Directory,
                "生成したZIPファイルをこのフォルダにコピーする\n      ※注意：存在しないフォルダだとエラーになる",
            ),
        ),
        (
            "convert.copy-to-grouping",
            multi(
                "copy-toで指定したフォルダの中で更に指定の各種フォルダにまとめる",
                vec!["device", "site"],
            ),
        ),
        (
            "convert.copy_to",
            invis(VarType::Directory, "copy-toの昔の書き方(非推奨)"),
        ),
        (
            "convert.no-epub",
            invis(VarType::Boolean, "EPUB変換を無効にする"),
        ),
        (
            "convert.no-mobi",
            invis(VarType::Boolean, "MOBI変換を無効にする"),
        ),
        (
            "convert.no-strip",
            invis(VarType::Boolean, "MOBIのstripを無効にする"),
        ),
        (
            "convert.no-zip",
            invis(VarType::Boolean, "i文庫用のzipファイル作成を無効にする"),
        ),
        (
            "convert.make-zip",
            vis(
                VarType::Boolean,
                "ZIPファイルの作成を有効にする（対応端末: i文庫）",
            ),
        ),
        (
            "convert.no-open",
            vis(VarType::Boolean, "変換時に保存フォルダを開かないようにする"),
        ),
        (
            "convert.inspect",
            vis(VarType::Boolean, "常に変換時に調査結果を表示する"),
        ),
        (
            "convert.multi-device",
            multi(
                "複数の端末用に同時に変換する。deviceよりも優先される。端末名をカンマ区切りで入力。ただのEPUBを出力したい場合はepubを指定",
                vec!["kindle", "kobo", "epub", "ibunko", "reader", "ibooks"],
            ),
        ),
        (
            "convert.filename-to-ncode",
            vis(
                VarType::Boolean,
                "書籍ファイル名をNコードで出力する(ドメイン_Nコードの形式)",
            ),
        ),
        (
            "convert.add-dc-subject-to-epub",
            vis(
                VarType::Boolean,
                "EPUB 変換時に standard.opf ファイルへ dc:subject 要素を追加する。小説のタグ情報が dc:subject として埋め込まれる",
            ),
        ),
        (
            "convert.dc-subject-exclude-tags",
            vis(
                VarType::String,
                "dc:subject から除外するタグをカンマ区切りで指定する (既定 \"404,end\"、初回実行時に自動設定)。すべてのタグを埋め込む場合は空文字列を設定する",
            ),
        ),
        (
            "convert.rotate-image",
            sel(
                "EPUB 変換時の挿絵自動回転 (AozoraEpub3 の RotateImage 相当)。auto: AozoraEpub3.ini の設定に従う / 0: 回転しない / 1: 横長を右へ 90° / 2: 横長を左へ 90°。組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker に適用される (Java 版 AozoraEpub3.jar は INI 差し替えができないため対象外)",
                vec!["auto", "0", "1", "2"],
            ),
        ),
        (
            "convert.image-compress",
            vis(
                VarType::Boolean,
                "EPUB 変換時に挿絵を圧縮する (既定 false)。透過の無い PNG / BMP / WebP は JPEG に変換し、JPEG は再圧縮して元より小さい場合だけ採用する (AozoraEpub3_Lite v0.1.7 の ImageCompress 相当)。組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker に適用される。Java 版 AozoraEpub3.jar は JPEG 変換機能を持たないが、インストール先の AozoraEpub3.ini で ResizeW/ResizeH=1 と ResizeNumW/ResizeNumH を設定すれば超過画像の縮小で容量を減らせる",
            ),
        ),
        (
            "convert.image-jpeg-quality",
            vis(
                VarType::Integer,
                "挿絵の JPEG 品質 (1〜100、既定 80)。AozoraEpub3 の JpegQuality 相当。convert.image-compress の JPEG 変換・再圧縮と、変換系画像処理 (回転・余白カット等) の再エンコードに使う。組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker に適用される",
            ),
        ),
        (
            "convert.image-max-width",
            vis(
                VarType::Integer,
                "挿絵の横幅上限ピクセル数 (0 で制限なし、既定 0)。超えた画像は縮小される (AozoraEpub3 の ResizeW/ResizeNumW 相当)。圧縮とは独立して適用される。組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker に適用される",
            ),
        ),
        (
            "convert.image-max-height",
            vis(
                VarType::Integer,
                "挿絵の縦幅上限ピクセル数 (0 で制限なし、既定 0)。超えた画像は縮小される (AozoraEpub3 の ResizeH/ResizeNumH 相当)。圧縮とは独立して適用される。組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker に適用される",
            ),
        ),
        (
            "sqlite.mirror-files",
            vis(
                VarType::Boolean,
                "SQLite 管理時に 小説データ/ へ実ファイルのミラーを書き出す (既定 true)。false の場合は DB だけを保存先にし、変換時のみ一時的に展開する (容量の少ない環境向け。環境変数 NAROU_RS_MIRROR_FILES=0 でも無効化できる)",
            ),
        ),
        (
            "convert.keep-txt",
            vis(
                VarType::Boolean,
                "変換済みの txt を保持する (既定 true)。false の場合はファイルにも SQLite にも残さず、Web UI の EPUB は保存済み本文からその都度変換して生成する (環境変数 NAROU_RS_KEEP_TXT=0 でも無効化できる)",
            ),
        ),
        (
            "convert.section-cache",
            vis(
                VarType::Boolean,
                "話ごとの変換結果をキャッシュする (既定 true)。容量の少ない環境では false にする (環境変数 NAROU_RS_SECTION_CACHE=0 でも無効化できる)",
            ),
        ),
        (
            "s3.asset-backend",
            invis_sel(
                "挿絵の保存先。local: ライブラリ内に保存 / s3: S3 互換ストレージへ保存 (server プロファイルの既定は s3)。環境変数 NAROU_RS_ASSET_BACKEND でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
                vec!["local", "s3"],
            ),
        ),
        (
            "s3.endpoint",
            invis(
                VarType::String,
                "S3 互換ストレージのエンドポイント URL (例: https://s3.ap-northeast-1.wasabisys.com)。環境変数 S3_ENDPOINT でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.bucket",
            invis(
                VarType::String,
                "S3 のバケット名。環境変数 S3_BUCKET でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.region",
            invis(
                VarType::String,
                "S3 のリージョン (署名に必須)。環境変数 S3_REGION でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.prefix",
            invis(
                VarType::String,
                "バケット内のキー接頭辞 (例: narou/library)。環境変数 S3_PREFIX でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.access-key-id",
            invis(
                VarType::String,
                "S3 のアクセスキー ID。環境変数 S3_ACCESS_KEY_ID または S3_ACCESS_KEY_ID_FILE でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.secret-access-key",
            invis(
                VarType::String,
                "S3 のシークレットアクセスキー。環境変数 S3_SECRET_ACCESS_KEY または S3_SECRET_ACCESS_KEY_FILE でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "server-profile",
            sel(
                "実行プロファイル。local: 通常のローカル利用 / server: VPS・コンテナ向けのサーバー運用 (SQLite + S3 が既定)。環境変数 NAROU_RS_PROFILE が指定されている場合はそちらが優先される",
                vec!["local", "server"],
            ),
        ),
        (
            "s3.content-backend",
            sel(
                "本文・変換素材などの保存先。sqlite: SQLite に保存 / s3: S3 互換ストレージを正本にする (server プロファイルの既定は s3)。環境変数 NAROU_RS_CONTENT_BACKEND でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
                vec!["sqlite", "s3"],
            ),
        ),
        (
            "s3.timeout-seconds",
            vis(
                VarType::Integer,
                "S3 の 1 リクエストあたりのタイムアウト秒数 (既定 60)。環境変数 NAROU_RS_S3_TIMEOUT_SECONDS でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.max-retries",
            vis(
                VarType::Integer,
                "S3 の一時的な通信失敗に対する最大再試行回数 (既定 3)。環境変数 NAROU_RS_S3_MAX_RETRIES でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "s3.max-connections",
            vis(
                VarType::Integer,
                "S3 への最大同時接続数 (既定 4)。環境変数 NAROU_RS_S3_MAX_CONNECTIONS でも指定できる (ローカル実行では設定値、コンテナ・サーバー環境では環境変数を優先)",
            ),
        ),
        (
            "cache.dir",
            vis(
                VarType::Directory,
                "キャッシュの保存先ディレクトリ (任意)。環境変数 NAROU_RS_CACHE_DIR が指定されている場合はそちらが優先される",
            ),
        ),
        (
            "cache.max-bytes",
            vis(
                VarType::Integer,
                "キャッシュ容量の上限 (バイト数、server プロファイルの既定は 512 MiB)。環境変数 NAROU_RS_CACHE_MAX_BYTES が指定されている場合はそちらが優先される",
            ),
        ),
        (
            "tmp.dir",
            vis(
                VarType::Directory,
                "一時ファイルの保存先ディレクトリ (任意)。環境変数 NAROU_RS_TMP_DIR が指定されている場合はそちらが優先される",
            ),
        ),
        (
            "logging.level",
            sel(
                "標準出力・標準エラー出力のログレベル (既定 info)。環境変数 NAROU_RS_LOG_LEVEL が指定されている場合はそちらが優先される",
                vec!["error", "warn", "info", "debug", "trace", "off"],
            ),
        ),
        (
            "download.parallel",
            vis(
                VarType::Integer,
                "ダウンロード・更新時の同時接続ドメイン数の上限 (server プロファイルの既定は 2。設定時は update.max-parallel-domains より優先)。環境変数 NAROU_RS_DOWNLOAD_PARALLEL が指定されている場合はそちらが優先される",
            ),
        ),
        (
            "convert.parallel",
            vis(
                VarType::Integer,
                "変換・EPUB 生成の並列数の上限 (既定 1)。環境変数 NAROU_RS_CONVERT_PARALLEL が指定されている場合はそちらが優先される",
            ),
        ),
        (
            "convert.epub-engine",
            sel(
                "EPUB 生成エンジンの選択。auto: 外部 AozoraEpub3 があればそれを使い、無ければ組み込み (Lite) / lite: 組み込みを強制 (要 lite ビルド) / external: 外部を強制",
                vec!["auto", "lite", "external"],
            ),
        ),
        (
            "download.interval",
            vis(VarType::Float, "各話DL時に指定秒数待機する"),
        ),
        (
            "download.wait-steps",
            vis(
                VarType::Integer,
                "指定した話数ごとに長めのウェイトが入る\n      ※注意：11以上を設定してもなろうの場合は10話ごとにウェイトが入ります",
            ),
        ),
        (
            "download.narou-api.interval",
            vis(
                VarType::Float,
                "なろうAPI（小説情報の一括更新等）リクエスト時の最小ウェイト秒数 (既定 1.0)",
            ),
        ),
        (
            "download.narou-api.user-agent",
            vis(
                VarType::String,
                "なろうAPI リクエスト時に使用する User-Agent (既定 Narou RS)",
            ),
        ),
        (
            "download.use-subdirectory",
            vis(
                VarType::Boolean,
                "小説を一定数ごとにサブフォルダへ分けて保存する",
            ),
        ),
        (
            "download.relay-sites",
            vis(
                VarType::String,
                concat!(
                    "外部取得リレーを使うサイト (Workers のみ)。\n",
                    "auto/空: 全サイトで取得失敗時にリレーを試す (既定)\n",
                    "none: リレーを使わない\n",
                    "ホスト名をカンマ区切り: そのサイト (サブドメイン含む) だけ失敗時にリレーを試す\n",
                    "force:<ホスト名>: 直接取得せず最初からリレー経由にする (検証用の一時切替)"
                ),
            ),
        ),
        (
            "download.browser-token",
            vis(
                VarType::Boolean,
                concat!(
                    "サイトのブラウザ確認 (AWS WAF 等) でトークンを自動取得して再試行する (Native のみ)。\n",
                    "同梱の narou_rs_login と Chromium 系ブラウザが必要。Linux の画面なし環境では ",
                    "xvfb-run があれば仮想ディスプレイ上で自動起動する (CAPTCHA は自動処理しない)。\n",
                    "環境変数 NAROU_RS_BROWSER_TOKEN が設定されている場合は環境変数が優先される"
                ),
            ),
        ),
        (
            "download.choices-of-digest-options",
            vis(
                VarType::String,
                concat!(
                    "話数の減少を検出したときの操作をカンマ区切りで順に指定します。\n",
                    "1: このまま更新する（話数減少を受け入れます。既存のEPUBが短くなる可能性があります）\n",
                    "2: 更新をキャンセル\n",
                    "3: 更新をキャンセルして小説を凍結する\n",
                    "4: バックアップを作成する\n",
                    "5: 最新のあらすじを表示する\n",
                    "6: 小説ページをブラウザで開く\n",
                    "7: 保存フォルダを開く\n",
                    "8: 変換する（保存済みの本文を使用）\n",
                    "空欄、または選択肢を使い切った場合は 2（キャンセル）になります。",
                    "未設定の場合はCLIの対話環境では選択を求め、Web UI・非対話環境ではキャンセルします。\n",
                    "4-8 の操作だけでは更新を続行しません。例: 7 はフォルダ表示後にキャンセル、7,1 は表示後に更新します。"
                ),
            ),
        ),
        (
            "send.without-freeze",
            vis(VarType::Boolean, "送信時に凍結された小説は対象外にする"),
        ),
        (
            "send.backup-bookmark",
            vis(
                VarType::Boolean,
                "一括送信時に栞データを自動でバックアップする(KindlePW系用)",
            ),
        ),
        (
            "multiple-delimiter",
            vis(VarType::String, "--multiple指定時の区切り文字"),
        ),
        (
            "economy",
            multi(
                "容量節約に関する設定。カンマ区切りで設定\n(cleanup_temp:変換後に作業ファイルを削除 send_delete:送信後に書籍ファイルを削除 nosave_diff:差分ファイルを保存しない nosave_raw:rawデータを保存しない)",
                vec!["cleanup_temp", "send_delete", "nosave_diff", "nosave_raw"],
            ),
        ),
        (
            "guard-spoiler",
            vis(
                VarType::Boolean,
                "ネタバレ防止機能。ダウンロード時の各話タイトルを伏せ字で表示する",
            ),
        ),
        (
            "auto-add-tags",
            vis(
                VarType::Boolean,
                "サイトから取得したタグを自動的に小説データに追加する",
            ),
        ),
        (
            "normalize-filename",
            vis(
                VarType::Boolean,
                "ファイル名の文字列をNFCで正規化する。※既存データとの互換性が無くなる可能性があるので、バックアップを取った上で機能を理解の上有効にして下さい",
            ),
        ),
        (
            "folder-length-limit",
            vis(
                VarType::Integer,
                "小説を格納するフォルダ名の長さを制限する。デフォルトは50文字",
            ),
        ),
        (
            "filename-length-limit",
            vis(
                VarType::Integer,
                "各話保存時のファイル名の長さを制限する。出力される電子書籍ファイル名の長さを制限する場合は ebook-filename-length-limit を設定すること。※この設定は既存小説にも影響が出るのでファイル名の長さでエラーが出ない限り基本的にはいじらないこと。デフォルトは50文字",
            ),
        ),
        (
            "ebook-filename-length-limit",
            vis(
                VarType::Integer,
                "出力される電子書籍ファイル名の長さを制限する。保存時に長さでエラーが出る場合などに設定する。※デフォルトは無制限",
            ),
        ),
        (
            "user-agent",
            vis(VarType::String, "User-Agent 設定\n未指定時 auto"),
        ),
        (
            "time-zone",
            vis(
                VarType::String,
                "サイト側日時にタイムゾーン表記がない場合の既定タイムゾーン。例: Asia/Tokyo",
            ),
        ),
        (
            "webui.theme",
            invis_sel("WEB UI 用テーマ選択", WEBUI_THEME_NAMES.to_vec()),
        ),
        (
            "webui.table.reload-timing",
            invis_sel(
                "小説リストの更新タイミングを選択。未設定時は１作品ごとに更新",
                vec!["every", "queue"],
            ),
        ),
        (
            "webui.performance-mode",
            sel(
                "パフォーマンスモードを設定する。auto の場合は小説数 2000 件以上で自動的に有効になる",
                vec!["auto", "on", "off"],
            ),
        ),
        (
            "tag.show-novel",
            vis(VarType::Boolean, "属性タグ「小説」を CLI と WEB UI に表示する (既定 false)"),
        ),
        (
            "tag.show-manga",
            vis(VarType::Boolean, "属性タグ「漫画」を CLI と WEB UI に表示する (既定 true)"),
        ),
        (
            "tag.attributes-enabled",
            vis(
                VarType::Boolean,
                "属性タグ機能を有効にする。OFF の間は分類を保存するだけで、表示・検索には属性タグを使わない (既定 false)",
            ),
        ),
        (
            "webui.new-tag-color",
            sel(
                "新規タグに自動割り当てする色。default の場合は従来どおりタグ追加順に巡回する",
                vec![
                    "default", "green", "yellow", "blue", "magenta", "cyan", "red", "white",
                ],
            ),
        ),
        (
            "webui.tag-sort-order",
            sel(
                "WEB UI のタグ一覧の並び順。favorites_first: お気に入りタグを先頭に、alphabetical: アルファベット順、count: 使用件数順、registered: 登録順",
                vec![
                    "favorites_first",
                    "alphabetical",
                    "count",
                    "registered",
                ],
            ),
        ),
        (
            "webui.debug-mode",
            vis(
                VarType::Boolean,
                "WEB UI 上で失敗ジョブの詳細エラー表示を有効にする。ON のときだけ通知とコンソールに詳細を出す",
            ),
        ),
        (
            "queue.max-retries",
            invis(
                VarType::Integer,
                "ジョブが失敗したときに自動リトライする最大回数 (0 でリトライ無効、既定 3)。※Cloudflare Workers 版はキューの配備時上限を超えても効かず、その値に丸められる",
            ),
        ),
        (
            "queue.retry-backoff",
            invis(
                VarType::String,
                "リトライ時の待機秒数をカンマ区切りで指定（s/m/h 単位可、例: 1m,5m,15m）。要素数より多く失敗したときは最後の値を再利用",
            ),
        ),
        (
            "narou-compat",
            invis(
                VarType::Boolean,
                "SQLite 管理時も .narou/*.yaml を維持し narou.rb との前方互換を保つ (既定 false)。無効時は完全な SQLite 移行となる",
            ),
        ),
    ];

    let global_vars = vec![
        (
            "aozoraepub3dir",
            invis(VarType::Directory, "AozoraEpub3のあるフォルダを指定"),
        ),
        (
            "line-height",
            invis(
                VarType::Float,
                "行間サイズ(narou init から指定しないと反映されません)",
            ),
        ),
        (
            "difftool",
            vis(VarType::String, "diffで使うツールのパスを指定する"),
        ),
        (
            "difftool.arg",
            vis(VarType::String, "difftoolで使う引数を設定(オプション)"),
        ),
        ("no-color", vis(VarType::Boolean, "カラー表示を無効にする")),
        (
            "color-parser",
            sel(
                "コンソール上でのANSIカラーを表示する方法の選択(Windowsのみ)。system: システムに任せる(デフォルト) / self: Narou.rbで処理",
                vec!["system", "self"],
            ),
        ),
        (
            "convert.epub-font",
            sel(
                "EPUB の本文フォント。auto: 濁点注記のある小説だけ濁点フォント (DMincho) を使う / always: 常に DMincho を埋め込んで本文を組む (Reader が全角スペース等を描けない場合の回避策)",
                vec!["auto", "always"],
            ),
        ),
        (
            "convert.browser-epub",
            vis(
                VarType::Boolean,
                "ブラウザでの EPUB 変換機能を有効にする (S3 バックエンド利用時・Workers 版で利用可、既定 true)。false の場合はサーバー側で EPUB を生成する",
            ),
        ),
        (
            "server-port",
            vis(
                VarType::Integer,
                "WEBサーバ起動時のポート。server-port + 1 のポートも WebSocket で使用\n※要サーバ再起動",
            ),
        ),
        (
            "server-ws-port",
            vis(
                VarType::Integer,
                "WebSocket の待受ポート。0 で併設リスナーを作らず、本体ポートの /ws だけで受ける\n※要サーバー再起動",
            ),
        ),
        (
            "server-bind",
            invis(
                VarType::String,
                "WEBサーバのホスト制限(未設定時:起動PCのIP)。頻繁にローカルIPが変わってしまう場合は127.0.0.1の指定を推奨\n※要サーバ再起動",
            ),
        ),
        (
            "server-digest-auth.enable",
            invis(VarType::Boolean, "WEBサーバでDigest認証を使用するかどうか"),
        ),
        (
            "server-digest-auth.user",
            invis(VarType::String, "WEBサーバでDigest認証をするユーザ名"),
        ),
        (
            "server-digest-auth.password",
            invis(
                VarType::String,
                "WEBサーバのDigest認証のパスワード。hashed-passwordも設定した場合はそちらが優先される",
            ),
        ),
        (
            "server-digest-auth.hashed-password",
            invis(
                VarType::String,
                "WEBサーバのDigest認証のパスワードを、Realmを\"narou.rb\"としてハッシュにしたもの。下記のようなコマンドで生成できる\n$ ruby -r 'digest/md5' -e 'puts Digest::MD5.hexdigest \"#{$*[0]}:narou.rb:#{$*[1]}\"' user password",
            ),
        ),
        (
            "server-basic-auth.enable",
            invis(VarType::Boolean, "WEB サーバーで Basic 認証を使用するかどうか"),
        ),
        (
            "server-basic-auth.user",
            invis(VarType::String, "WEB サーバーで Basic 認証をするユーザー名"),
        ),
        (
            "server-basic-auth.password",
            invis(VarType::String, "WEB サーバーの Basic 認証のパスワード"),
        ),
        (
            "server-basic-auth.require-for-external-bind",
            invis(
                VarType::Boolean,
                "外部公開 bind 時に Basic 認証未設定での起動を拒否するかどうか\n※サーバー起動時のみ評価",
            ),
        ),
        (
            "server-reverse-proxy.enable",
            invis(
                VarType::Boolean,
                "リバースプロキシ経由の Host / Origin を受け入れるモードを有効にするかどうか",
            ),
        ),
        (
            "server-max-targets-per-request",
            invis(
                VarType::Integer,
                "WEB UI が 1 リクエストで送れる小説 ID の最大数（既定 100000）",
            ),
        ),
        (
            "server-ws-add-accepted-domains",
            invis(
                VarType::String,
                "PushServer の accepted_domains に追加するホストのリスト（カンマ区切り）",
            ),
        ),
        (
            "server-add-accepted-hosts",
            invis(
                VarType::String,
                "HTTP の Host ヘッダに追加で許可するホストのリスト（カンマ区切り、*.example.com 形式のワイルドカード対応）",
            ),
        ),
        (
            "external-api.require-token",
            vis(
                VarType::Boolean,
                "外部公開API (/api/v1) の Bearer トークン認証を必須にするかどうか（既定 true）。Cloudflare Zero Trust の内側で使う場合は false にする",
            ),
        ),
        (
            "external-api.allowed-origins",
            vis(
                VarType::String,
                "既存 UI 認証を使う読み取り API (/api/read/v1) のブラウザ連携元 Origin（カンマ区切り、完全一致、ワイルドカード不可）。空ならクロスオリジン通信を許可しない",
            ),
        ),
        ("over18", invis(VarType::Boolean, "18歳以上かどうか")),
        (
            "self-update.variant",
            sel(
                "セルフアップデートで取得する配布エディション（版）。gpl: AozoraEpub3_Lite 組込み (GPL-3.0) / standard: 外部 AozoraEpub3 を利用 (BSD)。未設定なら実行中のビルドと同じ版を使う",
                vec!["gpl", "standard"],
            ),
        ),
    ];

    SettingVariables {
        local: local_vars,
        global: global_vars,
    }
}

/// WEB UI specific help-text overrides.
/// Matches narou.rb's `SETTING_VARIABLES_WEBUI_MESSAGES`.
/// `%%ORIG%%` is replaced with the base help text at lookup time.
pub fn webui_help_override(name: &str, base_help: &str) -> Option<String> {
    let raw = match name {
        "convert.multi-device" => {
            "複数の端末用に同時に変換する。deviceよりも優先される。\nただのEPUBを出力したい場合はepubを指定"
        }
        "device" => "変換、送信対象の端末",
        "difftool" => "%%ORIG%%。※WEB UIでは使われません",
        "update.sort-by" => "アップデートを指定した項目順で行う",
        "default.title_date_align" => "enable_add_date_to_title で付与する日付の位置",
        "force.title_date_align" => "enable_add_date_to_title で付与する日付の位置",
        "difftool.arg" => {
            "difftoolで使う引数(指定しなければ単純に新旧ファイルを引数に呼び出す)\n特殊な変数\n<b>%NEW</b> : 最新データの差分用ファイルパス\n<b>%OLD</b> : 古い方の差分用ファイルパス"
        }
        "no-color" => "コンソールのカラー表示を無効にする\n※要サーバ再起動",
        "economy" => "容量節約に関する設定",
        "send.without-freeze" => {
            "一括送信時に凍結された小説は対象外にする。（個別送信時は凍結済みでも送信可能）"
        }
        "concurrency" => {
            "%%ORIG%% ※キューワーカーのレーン構成のみサーバー再起動が必要（ログ分割は即時反映）"
        }
        "auto-add-tags" => "小説サイトから取得したタグを自動的に小説データに追加する",
        "convert.add-dc-subject-to-epub" => {
            "EPUB 変換時に standard.opf ファイルへ dc:subject 要素を追加します。\n小説のタグ情報が dc:subject として埋め込まれ、\n電子書籍リーダーでの検索やカテゴリ分類に活用できます。\n除外するタグは下の設定で指定できます"
        }
        "convert.dc-subject-exclude-tags" => {
            "dc:subjectに埋め込まないタグをカンマ区切りで指定します。\n<b>初期値:</b> 404,end（初回実行時に自動設定）\n<b>404:</b> 削除された小説に付くタグ\n<b>end:</b> 完結を示すタグ\n※すべてのタグを埋め込みたい場合は空欄にしてください"
        }
        "convert.copy-zip-to" => "i文庫用などで生成したZIPを、変換完了時にコピーするフォルダを指定",
        "convert.make-zip" => "ZIPファイルを出力するかどうか（対応端末: i文庫）",
        "mail.attachment-filename-pattern" => {
            "メール送信時の添付ファイル名だけに適用する正規表現。\n対象は変換済み電子書籍のファイル名部分のみで、フォルダ名は含みません。\n未設定なら元の添付ファイル名をそのまま使います。\n<b>例:</b> ^\\[[^\\]]+\\](.*)$"
        }
        "mail.attachment-filename-replacement" => {
            "mail.attachment-filename-pattern に一致した部分の置換文字列。\n捕捉は $1 や $name で指定できます。置換結果が空文字になる場合は元のファイル名に戻します。\n<b>例:</b> $1\n※ mail_setting.yaml の attachment_filename_pattern / attachment_filename_replacement がある場合はそちらが優先されます"
        }
        _ => return None,
    };
    Some(raw.replace("%%ORIG%%", base_help))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_arg_command_names_cover_web_and_alias() {
        assert!(default_arg_command_names().contains(&"web"));
        assert!(default_arg_command_names().contains(&"alias"));
        assert!(is_known_default_arg_name("default_args.convert"));
        assert!(!is_known_default_arg_name("default_args.not_exists"));
    }

    #[test]
    fn external_bind_auth_override_has_no_webui_tab() {
        assert_eq!(
            tab_for_setting("server-basic-auth.require-for-external-bind"),
            None
        );
        assert!(
            setting_variables()
                .get("server-basic-auth.require-for-external-bind")
                .is_some()
        );
    }

    #[test]
    fn reverse_proxy_mode_has_no_webui_tab() {
        assert_eq!(tab_for_setting("server-reverse-proxy.enable"), None);
        assert!(
            setting_variables()
                .get("server-reverse-proxy.enable")
                .is_some()
        );
    }

    #[test]
    fn webui_debug_mode_is_visible_on_webui_tab() {
        assert_eq!(tab_for_setting("webui.debug-mode"), Some("webui"));
        assert!(setting_variables().get("webui.debug-mode").is_some());
    }

    #[test]
    fn webui_new_tag_color_is_visible_on_webui_tab() {
        assert_eq!(tab_for_setting("webui.new-tag-color"), Some("webui"));
        assert!(setting_variables().get("webui.new-tag-color").is_some());
    }

    #[test]
    fn server_add_accepted_hosts_has_global_tab() {
        assert_eq!(tab_for_setting("server-add-accepted-hosts"), Some("global"));
        let vars = setting_variables();
        let info = vars
            .get("server-add-accepted-hosts")
            .expect("server-add-accepted-hosts must be registered as a global var");
        assert!(matches!(info.var_type, VarType::String));
        assert!(info.invisible, "global-only setting should stay invisible on webui tab");
    }

    #[test]
    fn self_update_variant_is_selectable_from_settings() {
        assert_eq!(tab_for_setting("self-update.variant"), Some("global"));

        let vars = setting_variables();
        let info = vars
            .get("self-update.variant")
            .expect("self-update.variant must be registered as a global var");
        assert!(matches!(info.var_type, VarType::Select));
        assert!(
            !info.invisible,
            "the variant must be listed by `narou setting` and shown on the Web UI settings page"
        );
        assert_eq!(
            info.select_keys,
            Some(vec!["gpl".to_string(), "standard".to_string()])
        );
    }

    #[test]
    fn queue_retry_settings_have_detail_tab_and_defaults() {
        assert_eq!(tab_for_setting("queue.max-retries"), Some("detail"));
        assert_eq!(tab_for_setting("queue.retry-backoff"), Some("detail"));

        let vars = setting_variables();
        let max = vars
            .get("queue.max-retries")
            .expect("queue.max-retries must be registered as a local var");
        assert!(matches!(max.var_type, VarType::Integer));
        assert!(max.invisible, "queue settings stay invisible on webui tab");

        let backoff = vars
            .get("queue.retry-backoff")
            .expect("queue.retry-backoff must be registered as a local var");
        assert!(matches!(backoff.var_type, VarType::String));
        assert!(backoff.invisible);

        // Default values must surface through `default_local_setting_value` so
        // the user does not have to write them by hand.
        let max_default = default_local_setting_value("queue.max-retries")
            .expect("queue.max-retries default");
        assert_eq!(max_default.as_i64(), Some(3));
        let backoff_default = default_local_setting_value("queue.retry-backoff")
            .expect("queue.retry-backoff default");
        assert_eq!(
            backoff_default.as_str(),
            Some("1m,5m,15m"),
        );
    }

    #[test]
    fn digest_choices_help_lists_actions_and_safe_default() {
        let vars = setting_variables();
        let info = vars.get("download.choices-of-digest-options").unwrap();
        for label in [
            "1: このまま更新する", "2: 更新をキャンセル",
            "3: 更新をキャンセルして小説を凍結する", "4: バックアップを作成する",
            "5: 最新のあらすじを表示する", "6: 小説ページをブラウザで開く",
            "7: 保存フォルダを開く", "8: 変換する",
            "空欄", "選択肢を使い切った", "7,1", "保存済みの本文",
        ] {
            assert!(info.help.contains(label), "missing digest help: {label}");
        }
        assert!(!info.help.contains("非終端アクションの後は更新を継続"));
    }

    #[test]
    fn update_max_parallel_domains_has_general_tab_and_default() {
        assert_eq!(tab_for_setting("update.max-parallel-domains"), Some("general"));

        let vars = setting_variables();
        let info = vars
            .get("update.max-parallel-domains")
            .expect("update.max-parallel-domains must be registered as a local var");
        assert!(matches!(info.var_type, VarType::Integer));
        assert!(!info.invisible);

        let default = default_local_setting_value("update.max-parallel-domains")
            .expect("update.max-parallel-domains default");
        assert_eq!(default.as_i64(), Some(4));
    }

    #[test]
    fn mail_attachment_filename_settings_are_visible_on_detail_tab() {
        assert_eq!(
            tab_for_setting("mail.attachment-filename-pattern"),
            Some("detail")
        );
        assert_eq!(
            tab_for_setting("mail.attachment-filename-replacement"),
            Some("detail")
        );

        let vars = setting_variables();
        for name in [
            "mail.attachment-filename-pattern",
            "mail.attachment-filename-replacement",
        ] {
            let info = vars.get(name).expect("mail attachment filename setting");
            assert!(matches!(info.var_type, VarType::String));
            assert!(!info.invisible);
        }
    }

    #[test]
    fn mail_attachment_filename_webui_help_includes_usage_notes() {
        let vars = setting_variables();
        let pattern = vars
            .get("mail.attachment-filename-pattern")
            .expect("mail attachment filename pattern setting");
        let replacement = vars
            .get("mail.attachment-filename-replacement")
            .expect("mail attachment filename replacement setting");

        let pattern_help =
            webui_help_override("mail.attachment-filename-pattern", pattern.help).unwrap();
        let replacement_help =
            webui_help_override("mail.attachment-filename-replacement", replacement.help).unwrap();

        assert!(pattern_help.contains(r"^\[[^\]]+\](.*)$"));
        assert!(pattern_help.contains("フォルダ名は含みません"));
        assert!(replacement_help.contains("$1"));
        assert!(replacement_help.contains("mail_setting.yaml"));
        assert!(replacement_help.contains("優先"));
    }
}
