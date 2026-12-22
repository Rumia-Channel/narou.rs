use std::collections::HashMap;
#[cfg(feature = "native-runtime")]
use std::fs;
use std::path::PathBuf;

#[cfg(feature = "native-runtime")]
use std::path::Path;

use serde::{Deserialize, Serialize};

#[cfg(feature = "native-runtime")]
use crate::setting_core::SettingScope;

use super::ini::{IniData, IniValue};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NovelSettings {
    pub id: Option<i64>,
    pub author: Option<String>,
    pub title: Option<String>,
    pub archive_path: PathBuf,
    pub replace_patterns: Vec<(String, String)>,
    #[cfg(feature = "native-runtime")]
    #[serde(skip)]
    pub(crate) native_read_origin: Option<crate::application::novel_access::AccessOrigin>,

    pub enable_yokogaki: bool,
    pub enable_inspect: bool,
    pub enable_convert_num_to_kanji: bool,
    pub enable_kanji_num_with_units: bool,
    #[serde(default)]
    pub(crate) enable_kanji_num_with_units_explicit: bool,
    pub kanji_num_with_units_lower_digit_zero: i64,
    pub enable_alphabet_force_zenkaku: bool,
    pub disable_alphabet_word_to_zenkaku: bool,
    pub enable_half_indent_bracket: bool,
    pub enable_auto_indent: bool,
    pub enable_force_indent: bool,
    pub enable_auto_join_in_brackets: bool,
    pub enable_auto_join_line: bool,
    pub enable_enchant_midashi: bool,
    pub enable_author_comments: bool,
    pub enable_erase_introduction: bool,
    pub enable_erase_postscript: bool,
    pub enable_ruby: bool,
    pub enable_illust: bool,
    pub enable_transform_fraction: bool,
    pub enable_transform_date: bool,
    pub date_format: String,
    pub enable_convert_horizontal_ellipsis: bool,
    pub enable_convert_page_break: bool,
    pub to_page_break_threshold: i64,
    pub enable_dakuten_font: bool,
    pub enable_display_end_of_book: bool,
    pub enable_add_date_to_title: bool,
    pub title_date_format: String,
    pub title_date_align: String,
    pub title_date_target: String,
    pub enable_ruby_youon_to_big: bool,
    pub enable_pack_blank_line: bool,
    pub enable_kana_ni_to_kanji_ni: bool,
    pub enable_insert_word_separator: bool,
    pub enable_insert_char_separator: bool,
    pub enable_strip_decoration_tag: bool,
    pub enable_strip_title_prefix: bool,
    pub enable_add_end_to_title: bool,
    pub enable_prolonged_sound_mark_to_dash: bool,
    pub cut_old_subtitles: i64,
    pub slice_size: i64,
    pub author_comment_style: String,
    pub novel_author: String,
    pub novel_title: String,
    pub output_filename: String,
}

impl Default for NovelSettings {
    fn default() -> Self {
        Self {
            id: None,
            author: None,
            title: None,
            archive_path: PathBuf::new(),
            replace_patterns: Vec::new(),
            #[cfg(feature = "native-runtime")]
            native_read_origin: None,

            enable_yokogaki: false,
            enable_inspect: false,
            enable_convert_num_to_kanji: true,
            enable_kanji_num_with_units: true,
            enable_kanji_num_with_units_explicit: false,
            kanji_num_with_units_lower_digit_zero: 3,
            enable_alphabet_force_zenkaku: false,
            disable_alphabet_word_to_zenkaku: false,
            enable_half_indent_bracket: true,
            enable_auto_indent: true,
            enable_force_indent: false,
            enable_auto_join_in_brackets: true,
            enable_auto_join_line: true,
            enable_enchant_midashi: true,
            enable_author_comments: true,
            enable_erase_introduction: false,
            enable_erase_postscript: false,
            enable_ruby: true,
            enable_illust: true,
            enable_transform_fraction: false,
            enable_transform_date: false,
            date_format: "%Y\u{5E74}%m\u{6708}%d\u{65E5}".to_string(),
            enable_convert_horizontal_ellipsis: true,
            enable_convert_page_break: false,
            to_page_break_threshold: 10,
            enable_dakuten_font: false,
            enable_display_end_of_book: true,
            enable_add_date_to_title: false,
            title_date_format: "(%-m/%-d)".to_string(),
            title_date_align: "right".to_string(),
            title_date_target: "general_lastup".to_string(),
            enable_ruby_youon_to_big: false,
            enable_pack_blank_line: true,
            enable_kana_ni_to_kanji_ni: true,
            enable_insert_word_separator: false,
            enable_insert_char_separator: false,
            enable_strip_decoration_tag: false,
            enable_strip_title_prefix: false,
            enable_add_end_to_title: false,
            enable_prolonged_sound_mark_to_dash: false,
            cut_old_subtitles: 0,
            slice_size: 0,
            author_comment_style: "css".to_string(),
            novel_author: String::new(),
            novel_title: String::new(),
            output_filename: String::new(),
        }
    }
}

impl NovelSettings {
    #[cfg(feature = "native-runtime")]
    pub fn load_for_novel(
        novel_id: i64,
        novel_title: &str,
        novel_author: &str,
        archive_path: &Path,
    ) -> crate::error::Result<Self> {
        Self::load_for_novel_with_options(
            novel_id,
            novel_title,
            novel_author,
            archive_path,
            false,
            false,
        )
    }

    /// `setting.ini` と保存済み設定マップから小説設定を組み立てる (純関数)。
    ///
    /// native は fs から、Worker は ObjectStore と D1 から読んだ値を渡す。
    /// `default.*` / `force.*` の適用規則は native と共通。
    pub fn from_sources(
        novel_id: Option<i64>,
        novel_title: &str,
        novel_author: &str,
        ini: &IniData,
        settings_map: &HashMap<String, serde_yaml::Value>,
        ignore_force: bool,
        ignore_default: bool,
    ) -> Self {
        let mut settings = Self {
            id: novel_id,
            title: Some(novel_title.to_string()),
            author: Some(novel_author.to_string()),
            ..Self::default()
        };

        settings = Self::apply_ini_defaults(&settings, ini);
        if let Some(novel_id) = novel_id {
            settings = Self::apply_ini_novel(&settings, ini, novel_id);
        }
        settings = Self::apply_force_and_default_settings_from(
            &settings,
            ignore_force,
            ignore_default,
            settings_map,
            ini,
        );
        settings.novel_title = if settings.novel_title.is_empty() {
            novel_title.to_string()
        } else {
            settings.novel_title.clone()
        };
        settings.novel_author = if settings.novel_author.is_empty() {
            novel_author.to_string()
        } else {
            settings.novel_author.clone()
        };
        settings
    }

    #[cfg(feature = "native-runtime")]
    pub fn load_for_novel_with_options(
        novel_id: i64,
        novel_title: &str,
        novel_author: &str,
        archive_path: &Path,
        ignore_force: bool,
        ignore_default: bool,
    ) -> crate::error::Result<Self> {
        let (mut settings, origin) = crate::native::converter::with_novel_settings_input(novel_id, archive_path, |input| {
            let ini = IniData::load_file(&input.join("setting.ini"))?;
            let data = crate::db::settings::load(SettingScope::Local)?;
            let mut settings = Self::from_sources(Some(novel_id), novel_title, novel_author, &ini, &data, ignore_force, ignore_default);
            settings.replace_patterns = load_replace_patterns_with_global(&input.join("replace.txt"), input)?;
            Ok(settings)
        })?;
        settings.archive_path = archive_path.to_path_buf();
        settings.native_read_origin = origin;
        Ok(settings)
    }

    /// Derive the generated-artifact title without mutating the stored setting values.
    pub(crate) fn title_for_output(&self, fallback: &str) -> String {
        let title = if self.novel_title.is_empty() {
            fallback
        } else {
            &self.novel_title
        };
        crate::title::project_title(title, self.enable_strip_title_prefix)
    }

    #[cfg(feature = "native-runtime")]
    pub fn create_for_text_file_with_options(
        archive_path: &Path,
        source_name: &str,
        ignore_force: bool,
        ignore_default: bool,
    ) -> crate::error::Result<Self> {
        crate::application::novel_access::require_private_path(archive_path)?;
        let ini_path = archive_path.join("setting.ini");
        let replace_path = archive_path.join("replace.txt");

        let ini = IniData::load_file(&ini_path)?;

        let mut settings = Self {
            title: Some(source_name.to_string()),
            author: Some(String::new()),
            archive_path: archive_path.to_path_buf(),
            replace_patterns: load_replace_patterns_with_global(&replace_path, archive_path)?,
            ..Self::default()
        };

        settings = Self::apply_ini_defaults(&settings, &ini);
        let data = crate::db::settings::load(SettingScope::Local)?;
        settings = Self::apply_force_and_default_settings_from(&settings, ignore_force, ignore_default, &data, &ini);

        if settings.novel_title.is_empty() {
            settings.novel_title = source_name.to_string();
        }
        if settings.novel_author.is_empty() {
            settings.novel_author = String::new();
        }

        Ok(settings)
    }

    fn apply_ini_defaults(settings: &Self, ini: &IniData) -> Self {
        let mut s = Self::load_from_ini(ini);
        s.id = settings.id;
        s.title = settings.title.clone();
        s.author = settings.author.clone();
        s.archive_path = settings.archive_path.clone();
        s.replace_patterns = settings.replace_patterns.clone();
        s
    }

    fn apply_ini_novel(settings: &Self, ini: &IniData, novel_id: i64) -> Self {
        let mut s = settings.clone();
        let section_key = novel_id.to_string();
        if let Some(section) = ini.sections.get(&section_key) {
            for (key, value) in section {
                Self::apply_single_setting(&mut s, key, value);
            }
        }
        s
    }

    /// `default.*` / `force.*` を適用する (純関数)。
    ///
    /// native は保存済み設定 (`crate::db::settings::load`) を、Worker は D1 から
    /// 読んだ同じ形のマップを渡す。`setting.ini` を優先するかは「値が
    /// オリジナル設定と同じか」ではなく「その項目が書かれているか」で決める
    /// (Ruby 版 `NovelSetting#load_settings` と同じ)。値の一致で判定すると、
    /// オリジナル設定と同じ値を明示したときに `default.*` が上書きしてしまう
    /// (issue #42)。
    pub fn apply_force_and_default_settings_from(
        settings: &Self,
        ignore_force: bool,
        ignore_default: bool,
        data: &HashMap<String, serde_yaml::Value>,
        ini: &IniData,
    ) -> Self {
        let mut s = settings.clone();

        let mut default_settings: HashMap<&str, &serde_yaml::Value> = HashMap::new();
        let mut force_settings: HashMap<&str, &serde_yaml::Value> = HashMap::new();
        for (key, value) in data {
            if !ignore_default && let Some(rest) = key.strip_prefix("default.") {
                default_settings.insert(rest, value);
                continue;
            }
            if !ignore_force && let Some(rest) = key.strip_prefix("force.") {
                force_settings.insert(rest, value);
            }
        }
        let ini_settings = Self::load_from_ini(ini);
        let defaults = NovelSettings::default();
        let original_defaults = Self::get_original_defaults(&defaults);
        for (name, _default_val) in &original_defaults {
            let ini_key = name;
            if force_settings.contains_key(ini_key) {
                let ini_val = yaml_value_to_ini(force_settings[ini_key]);
                Self::apply_single_setting(&mut s, ini_key, &ini_val);
            } else if !Self::ini_sets_global_value(ini, &ini_settings, ini_key)
                && let Some(val) = default_settings.get(ini_key)
            {
                let ini_val = yaml_value_to_ini(val);
                Self::apply_single_setting(&mut s, ini_key, &ini_val);
            }
        }
        s
    }

    /// `setting.ini` の `[global]` に、その設定として解釈できる値が
    /// 明示されているか。`load_from_ini` は型の合わない値を読み飛ばすので、
    /// 読み込み後の値と一致することで「明示された値」かどうかを判定する。
    fn ini_sets_global_value(ini: &IniData, ini_settings: &Self, key: &str) -> bool {
        ini.get_global(key)
            .is_some_and(|value| Self::get_setting_as_ini(ini_settings, key) == *value)
    }


    fn get_setting_as_ini(s: &Self, key: &str) -> IniValue {
        match key {
            "enable_yokogaki" => IniValue::Boolean(s.enable_yokogaki),
            "enable_inspect" => IniValue::Boolean(s.enable_inspect),
            "enable_convert_num_to_kanji" => IniValue::Boolean(s.enable_convert_num_to_kanji),
            "enable_kanji_num_with_units" => IniValue::Boolean(s.enable_kanji_num_with_units),
            "kanji_num_with_units_lower_digit_zero" => {
                IniValue::Integer(s.kanji_num_with_units_lower_digit_zero)
            }
            "enable_alphabet_force_zenkaku" => IniValue::Boolean(s.enable_alphabet_force_zenkaku),
            "disable_alphabet_word_to_zenkaku" => {
                IniValue::Boolean(s.disable_alphabet_word_to_zenkaku)
            }
            "enable_half_indent_bracket" => IniValue::Boolean(s.enable_half_indent_bracket),
            "enable_auto_indent" => IniValue::Boolean(s.enable_auto_indent),
            "enable_force_indent" => IniValue::Boolean(s.enable_force_indent),
            "enable_auto_join_in_brackets" => IniValue::Boolean(s.enable_auto_join_in_brackets),
            "enable_auto_join_line" => IniValue::Boolean(s.enable_auto_join_line),
            "enable_enchant_midashi" => IniValue::Boolean(s.enable_enchant_midashi),
            "enable_author_comments" => IniValue::Boolean(s.enable_author_comments),
            "enable_erase_introduction" => IniValue::Boolean(s.enable_erase_introduction),
            "enable_erase_postscript" => IniValue::Boolean(s.enable_erase_postscript),
            "enable_ruby" => IniValue::Boolean(s.enable_ruby),
            "enable_illust" => IniValue::Boolean(s.enable_illust),
            "enable_transform_fraction" => IniValue::Boolean(s.enable_transform_fraction),
            "enable_transform_date" => IniValue::Boolean(s.enable_transform_date),
            "date_format" => IniValue::String(s.date_format.clone()),
            "enable_convert_horizontal_ellipsis" => {
                IniValue::Boolean(s.enable_convert_horizontal_ellipsis)
            }
            "enable_convert_page_break" => IniValue::Boolean(s.enable_convert_page_break),
            "to_page_break_threshold" => IniValue::Integer(s.to_page_break_threshold),
            "enable_dakuten_font" => IniValue::Boolean(s.enable_dakuten_font),
            "enable_display_end_of_book" => IniValue::Boolean(s.enable_display_end_of_book),
            "enable_add_date_to_title" => IniValue::Boolean(s.enable_add_date_to_title),
            "title_date_format" => IniValue::String(s.title_date_format.clone()),
            "title_date_align" => IniValue::String(s.title_date_align.clone()),
            "title_date_target" => IniValue::String(s.title_date_target.clone()),
            "enable_ruby_youon_to_big" => IniValue::Boolean(s.enable_ruby_youon_to_big),
            "enable_pack_blank_line" => IniValue::Boolean(s.enable_pack_blank_line),
            "enable_kana_ni_to_kanji_ni" => IniValue::Boolean(s.enable_kana_ni_to_kanji_ni),
            "enable_insert_word_separator" => IniValue::Boolean(s.enable_insert_word_separator),
            "enable_insert_char_separator" => IniValue::Boolean(s.enable_insert_char_separator),
            "enable_strip_decoration_tag" => IniValue::Boolean(s.enable_strip_decoration_tag),
            "enable_strip_title_prefix" => IniValue::Boolean(s.enable_strip_title_prefix),
            "enable_add_end_to_title" => IniValue::Boolean(s.enable_add_end_to_title),
            "enable_prolonged_sound_mark_to_dash" => {
                IniValue::Boolean(s.enable_prolonged_sound_mark_to_dash)
            }
            "cut_old_subtitles" => IniValue::Integer(s.cut_old_subtitles),
            "slice_size" => IniValue::Integer(s.slice_size),
            "author_comment_style" => IniValue::String(s.author_comment_style.clone()),
            "novel_author" => IniValue::String(s.novel_author.clone()),
            "novel_title" => IniValue::String(s.novel_title.clone()),
            "output_filename" => IniValue::String(s.output_filename.clone()),
            _ => IniValue::Null,
        }
    }

    fn get_original_defaults(defaults: &Self) -> Vec<(&'static str, IniValue)> {
        vec![
            (
                "enable_yokogaki",
                IniValue::Boolean(defaults.enable_yokogaki),
            ),
            ("enable_inspect", IniValue::Boolean(defaults.enable_inspect)),
            (
                "enable_convert_num_to_kanji",
                IniValue::Boolean(defaults.enable_convert_num_to_kanji),
            ),
            (
                "enable_kanji_num_with_units",
                IniValue::Boolean(defaults.enable_kanji_num_with_units),
            ),
            (
                "kanji_num_with_units_lower_digit_zero",
                IniValue::Integer(defaults.kanji_num_with_units_lower_digit_zero),
            ),
            (
                "enable_alphabet_force_zenkaku",
                IniValue::Boolean(defaults.enable_alphabet_force_zenkaku),
            ),
            (
                "disable_alphabet_word_to_zenkaku",
                IniValue::Boolean(defaults.disable_alphabet_word_to_zenkaku),
            ),
            (
                "enable_half_indent_bracket",
                IniValue::Boolean(defaults.enable_half_indent_bracket),
            ),
            (
                "enable_auto_indent",
                IniValue::Boolean(defaults.enable_auto_indent),
            ),
            (
                "enable_force_indent",
                IniValue::Boolean(defaults.enable_force_indent),
            ),
            (
                "enable_auto_join_in_brackets",
                IniValue::Boolean(defaults.enable_auto_join_in_brackets),
            ),
            (
                "enable_auto_join_line",
                IniValue::Boolean(defaults.enable_auto_join_line),
            ),
            (
                "enable_enchant_midashi",
                IniValue::Boolean(defaults.enable_enchant_midashi),
            ),
            (
                "enable_author_comments",
                IniValue::Boolean(defaults.enable_author_comments),
            ),
            (
                "enable_erase_introduction",
                IniValue::Boolean(defaults.enable_erase_introduction),
            ),
            (
                "enable_erase_postscript",
                IniValue::Boolean(defaults.enable_erase_postscript),
            ),
            ("enable_ruby", IniValue::Boolean(defaults.enable_ruby)),
            ("enable_illust", IniValue::Boolean(defaults.enable_illust)),
            (
                "enable_transform_fraction",
                IniValue::Boolean(defaults.enable_transform_fraction),
            ),
            (
                "enable_transform_date",
                IniValue::Boolean(defaults.enable_transform_date),
            ),
            (
                "date_format",
                IniValue::String(defaults.date_format.clone()),
            ),
            (
                "enable_convert_horizontal_ellipsis",
                IniValue::Boolean(defaults.enable_convert_horizontal_ellipsis),
            ),
            (
                "enable_convert_page_break",
                IniValue::Boolean(defaults.enable_convert_page_break),
            ),
            (
                "to_page_break_threshold",
                IniValue::Integer(defaults.to_page_break_threshold),
            ),
            (
                "enable_dakuten_font",
                IniValue::Boolean(defaults.enable_dakuten_font),
            ),
            (
                "enable_display_end_of_book",
                IniValue::Boolean(defaults.enable_display_end_of_book),
            ),
            (
                "enable_add_date_to_title",
                IniValue::Boolean(defaults.enable_add_date_to_title),
            ),
            (
                "title_date_format",
                IniValue::String(defaults.title_date_format.clone()),
            ),
            (
                "title_date_align",
                IniValue::String(defaults.title_date_align.clone()),
            ),
            (
                "title_date_target",
                IniValue::String(defaults.title_date_target.clone()),
            ),
            (
                "enable_ruby_youon_to_big",
                IniValue::Boolean(defaults.enable_ruby_youon_to_big),
            ),
            (
                "enable_pack_blank_line",
                IniValue::Boolean(defaults.enable_pack_blank_line),
            ),
            (
                "enable_kana_ni_to_kanji_ni",
                IniValue::Boolean(defaults.enable_kana_ni_to_kanji_ni),
            ),
            (
                "enable_insert_word_separator",
                IniValue::Boolean(defaults.enable_insert_word_separator),
            ),
            (
                "enable_insert_char_separator",
                IniValue::Boolean(defaults.enable_insert_char_separator),
            ),
            (
                "enable_strip_decoration_tag",
                IniValue::Boolean(defaults.enable_strip_decoration_tag),
            ),
            (
                "enable_strip_title_prefix",
                IniValue::Boolean(defaults.enable_strip_title_prefix),
            ),
            (
                "enable_add_end_to_title",
                IniValue::Boolean(defaults.enable_add_end_to_title),
            ),
            (
                "enable_prolonged_sound_mark_to_dash",
                IniValue::Boolean(defaults.enable_prolonged_sound_mark_to_dash),
            ),
            (
                "cut_old_subtitles",
                IniValue::Integer(defaults.cut_old_subtitles),
            ),
            ("slice_size", IniValue::Integer(defaults.slice_size)),
            (
                "author_comment_style",
                IniValue::String(defaults.author_comment_style.clone()),
            ),
            (
                "novel_author",
                IniValue::String(defaults.novel_author.clone()),
            ),
            (
                "novel_title",
                IniValue::String(defaults.novel_title.clone()),
            ),
            (
                "output_filename",
                IniValue::String(defaults.output_filename.clone()),
            ),
        ]
    }

    fn apply_single_setting(settings: &mut Self, key: &str, value: &IniValue) {
        match key {
            "enable_yokogaki" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_yokogaki = b;
                }
            }
            "enable_inspect" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_inspect = b;
                }
            }
            "enable_convert_num_to_kanji" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_convert_num_to_kanji = b;
                }
            }
            "enable_kanji_num_with_units" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_kanji_num_with_units = b;
                    settings.enable_kanji_num_with_units_explicit = true;
                }
            }
            "kanji_num_with_units_lower_digit_zero" => {
                if let Some(i) = to_i64(value) {
                    settings.kanji_num_with_units_lower_digit_zero = i;
                }
            }
            "enable_alphabet_force_zenkaku" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_alphabet_force_zenkaku = b;
                }
            }
            "disable_alphabet_word_to_zenkaku" => {
                if let Some(b) = to_bool(value) {
                    settings.disable_alphabet_word_to_zenkaku = b;
                }
            }
            "enable_half_indent_bracket" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_half_indent_bracket = b;
                }
            }
            "enable_auto_indent" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_auto_indent = b;
                }
            }
            "enable_force_indent" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_force_indent = b;
                }
            }
            "enable_auto_join_in_brackets" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_auto_join_in_brackets = b;
                }
            }
            "enable_auto_join_line" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_auto_join_line = b;
                }
            }
            "enable_enchant_midashi" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_enchant_midashi = b;
                }
            }
            "enable_author_comments" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_author_comments = b;
                }
            }
            "enable_erase_introduction" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_erase_introduction = b;
                }
            }
            "enable_erase_postscript" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_erase_postscript = b;
                }
            }
            "enable_ruby" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_ruby = b;
                }
            }
            "enable_illust" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_illust = b;
                }
            }
            "enable_transform_fraction" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_transform_fraction = b;
                }
            }
            "enable_transform_date" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_transform_date = b;
                }
            }
            "enable_convert_horizontal_ellipsis" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_convert_horizontal_ellipsis = b;
                }
            }
            "enable_convert_page_break" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_convert_page_break = b;
                }
            }
            "to_page_break_threshold" => {
                if let Some(i) = to_i64(value) {
                    settings.to_page_break_threshold = i;
                }
            }
            "enable_dakuten_font" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_dakuten_font = b;
                }
            }
            "enable_display_end_of_book" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_display_end_of_book = b;
                }
            }
            "enable_add_date_to_title" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_add_date_to_title = b;
                }
            }
            "enable_ruby_youon_to_big" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_ruby_youon_to_big = b;
                }
            }
            "enable_pack_blank_line" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_pack_blank_line = b;
                }
            }
            "enable_kana_ni_to_kanji_ni" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_kana_ni_to_kanji_ni = b;
                }
            }
            "enable_insert_word_separator" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_insert_word_separator = b;
                }
            }
            "enable_insert_char_separator" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_insert_char_separator = b;
                }
            }
            "enable_strip_decoration_tag" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_strip_decoration_tag = b;
                }
            }
            "enable_strip_title_prefix" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_strip_title_prefix = b;
                }
            }
            "enable_add_end_to_title" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_add_end_to_title = b;
                }
            }
            "enable_prolonged_sound_mark_to_dash" => {
                if let Some(b) = to_bool(value) {
                    settings.enable_prolonged_sound_mark_to_dash = b;
                }
            }
            "cut_old_subtitles" => {
                if let Some(i) = to_i64(value) {
                    settings.cut_old_subtitles = i;
                }
            }
            "slice_size" => {
                if let Some(i) = to_i64(value) {
                    settings.slice_size = i;
                }
            }
            "date_format" => {
                if let Some(s) = to_string_val(value) {
                    settings.date_format = s;
                }
            }
            "title_date_format" => {
                if let Some(s) = to_string_val(value) {
                    settings.title_date_format = s;
                }
            }
            "title_date_align" => {
                if let Some(s) = to_string_val(value) {
                    settings.title_date_align = s;
                }
            }
            "title_date_target" => {
                if let Some(s) = to_string_val(value) {
                    settings.title_date_target = s;
                }
            }
            "author_comment_style" => {
                if let Some(s) = to_string_val(value) {
                    settings.author_comment_style = s;
                }
            }
            "novel_author" => {
                if let Some(s) = to_string_val(value) {
                    settings.novel_author = s;
                }
            }
            "novel_title" => {
                if let Some(s) = to_string_val(value) {
                    settings.novel_title = s;
                }
            }
            "output_filename" => {
                if let Some(s) = to_string_val(value) {
                    settings.output_filename = s;
                }
            }
            _ => {}
        }
    }

    pub fn load_from_ini(ini: &IniData) -> Self {
        let g = |key: &str| -> Option<bool> {
            ini.get_global(key).and_then(|v| match v {
                IniValue::Boolean(b) => Some(*b),
                IniValue::String(s) if s == "on" => Some(true),
                IniValue::String(s) if s == "off" => Some(false),
                _ => None,
            })
        };
        let gi = |key: &str| -> Option<i64> {
            ini.get_global(key).and_then(|v| match v {
                IniValue::Integer(i) => Some(*i),
                _ => None,
            })
        };
        let gs = |key: &str, default: &str| -> String {
            ini.get_global(key)
                .and_then(|v| match v {
                    IniValue::String(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| default.to_string())
        };

        let mut settings = Self::default();

        if let Some(v) = g("enable_yokogaki") {
            settings.enable_yokogaki = v;
        }
        if let Some(v) = g("enable_inspect") {
            settings.enable_inspect = v;
        }
        if let Some(v) = g("enable_convert_num_to_kanji") {
            settings.enable_convert_num_to_kanji = v;
        }
        if let Some(v) = g("enable_kanji_num_with_units") {
            settings.enable_kanji_num_with_units = v;
            settings.enable_kanji_num_with_units_explicit = true;
        }
        if let Some(v) = gi("kanji_num_with_units_lower_digit_zero") {
            settings.kanji_num_with_units_lower_digit_zero = v;
        }
        if let Some(v) = g("enable_alphabet_force_zenkaku") {
            settings.enable_alphabet_force_zenkaku = v;
        }
        if let Some(v) = g("disable_alphabet_word_to_zenkaku") {
            settings.disable_alphabet_word_to_zenkaku = v;
        }
        if let Some(v) = g("enable_half_indent_bracket") {
            settings.enable_half_indent_bracket = v;
        }
        if let Some(v) = g("enable_auto_indent") {
            settings.enable_auto_indent = v;
        }
        if let Some(v) = g("enable_force_indent") {
            settings.enable_force_indent = v;
        }
        if let Some(v) = g("enable_auto_join_in_brackets") {
            settings.enable_auto_join_in_brackets = v;
        }
        if let Some(v) = g("enable_auto_join_line") {
            settings.enable_auto_join_line = v;
        }
        if let Some(v) = g("enable_enchant_midashi") {
            settings.enable_enchant_midashi = v;
        }
        if let Some(v) = g("enable_author_comments") {
            settings.enable_author_comments = v;
        }
        if let Some(v) = g("enable_erase_introduction") {
            settings.enable_erase_introduction = v;
        }
        if let Some(v) = g("enable_erase_postscript") {
            settings.enable_erase_postscript = v;
        }
        if let Some(v) = g("enable_ruby") {
            settings.enable_ruby = v;
        }
        if let Some(v) = g("enable_illust") {
            settings.enable_illust = v;
        }
        if let Some(v) = g("enable_transform_fraction") {
            settings.enable_transform_fraction = v;
        }
        if let Some(v) = g("enable_transform_date") {
            settings.enable_transform_date = v;
        }
        if let Some(v) = g("enable_convert_horizontal_ellipsis") {
            settings.enable_convert_horizontal_ellipsis = v;
        }
        if let Some(v) = g("enable_convert_page_break") {
            settings.enable_convert_page_break = v;
        }
        if let Some(v) = gi("to_page_break_threshold") {
            settings.to_page_break_threshold = v;
        }
        if let Some(v) = g("enable_dakuten_font") {
            settings.enable_dakuten_font = v;
        }
        if let Some(v) = g("enable_display_end_of_book") {
            settings.enable_display_end_of_book = v;
        }
        if let Some(v) = g("enable_add_date_to_title") {
            settings.enable_add_date_to_title = v;
        }
        if let Some(v) = g("enable_ruby_youon_to_big") {
            settings.enable_ruby_youon_to_big = v;
        }
        if let Some(v) = g("enable_pack_blank_line") {
            settings.enable_pack_blank_line = v;
        }
        if let Some(v) = g("enable_kana_ni_to_kanji_ni") {
            settings.enable_kana_ni_to_kanji_ni = v;
        }
        if let Some(v) = g("enable_insert_word_separator") {
            settings.enable_insert_word_separator = v;
        }
        if let Some(v) = g("enable_insert_char_separator") {
            settings.enable_insert_char_separator = v;
        }
        if let Some(v) = g("enable_strip_decoration_tag") {
            settings.enable_strip_decoration_tag = v;
        }
        if let Some(v) = g("enable_strip_title_prefix") {
            settings.enable_strip_title_prefix = v;
        }
        if let Some(v) = g("enable_add_end_to_title") {
            settings.enable_add_end_to_title = v;
        }
        if let Some(v) = g("enable_prolonged_sound_mark_to_dash") {
            settings.enable_prolonged_sound_mark_to_dash = v;
        }
        if let Some(v) = gi("cut_old_subtitles") {
            settings.cut_old_subtitles = v;
        }
        if let Some(v) = gi("slice_size") {
            settings.slice_size = v;
        }

        settings.date_format = gs("date_format", "%Y\u{5E74}%m\u{6708}%d\u{65E5}");
        settings.title_date_format = gs("title_date_format", "(%-m/%-d)");
        settings.title_date_align = gs("title_date_align", "right");
        settings.title_date_target = gs("title_date_target", "general_lastup");
        settings.author_comment_style = gs("author_comment_style", "css");
        settings.novel_author = gs("novel_author", "");
        settings.novel_title = gs("novel_title", "");
        settings.output_filename = gs("output_filename", "");

        settings
    }
}

fn to_bool(value: &IniValue) -> Option<bool> {
    match value {
        IniValue::Boolean(b) => Some(*b),
        IniValue::String(s) if s == "on" => Some(true),
        IniValue::String(s) if s == "off" => Some(false),
        IniValue::Integer(i) => Some(*i != 0),
        _ => None,
    }
}

fn to_i64(value: &IniValue) -> Option<i64> {
    match value {
        IniValue::Integer(i) => Some(*i),
        IniValue::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn to_string_val(value: &IniValue) -> Option<String> {
    match value {
        IniValue::String(s) => Some(s.clone()),
        IniValue::Integer(i) => Some(i.to_string()),
        IniValue::Float(f) => Some(f.to_string()),
        IniValue::Boolean(b) => Some(b.to_string()),
        IniValue::Null => None,
    }
}

fn yaml_value_to_ini(value: &serde_yaml::Value) -> IniValue {
    match value {
        serde_yaml::Value::Bool(b) => IniValue::Boolean(*b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                IniValue::Integer(i)
            } else if let Some(f) = n.as_f64() {
                IniValue::Float(f)
            } else {
                IniValue::Null
            }
        }
        serde_yaml::Value::String(s) => IniValue::String(s.clone()),
        serde_yaml::Value::Null => IniValue::Null,
        _ => IniValue::Null,
    }
}

/// EPUB 生成時の挿絵自動回転。`convert.rotate-image` の値を AozoraEpub3 の
/// INI 項目 `RotateImage` に対応させたもの。
///
/// AozoraEpub3 では `RotateImage=1` が +90°、`RotateImage=2` が -90°、それ
/// 以外 (未設定・0・空など) が「回転しない」。`None` は設定未指定 = INI の
/// `RotateImage` をそのまま使う (本家準拠の既定)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRotation {
    /// 回転しない (INI の `RotateImage=0` 相当)。
    Off,
    /// `RotateImage=1` (+90°)。
    Cw90,
    /// `RotateImage=2` (-90°)。
    Ccw90,
}

impl ImageRotation {
    /// `convert.rotate-image` の保存値を解釈する。未指定 / `auto` / `ini` /
    /// 空文字は `None` (= INI に従う)。`1`/`90` と `2`/`-90` は対応する角度、
    /// それ以外 (INI と同じ規則) は `Off`。
    pub fn from_setting(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "ini" => None,
            "1" | "90" => Some(Self::Cw90),
            "2" | "-90" => Some(Self::Ccw90),
            _ => Some(Self::Off),
        }
    }

    /// AozoraEpub3 の INI に書く `RotateImage` の値。外部 Java 版の `-i` INI
    /// と組み込みエンジンの `config.ini` 上書きの両方で同じ文字列を使う。
    pub fn ini_value(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::Cw90 => "1",
            Self::Ccw90 => "2",
        }
    }
}

/// 濁点フォント CSS (`vertical_font.css`) の行高表記。小数末尾の 0 を落とす
/// (`1.80` → `1.8`、`2.00` → `2.0`)。
///
/// `narou init`・外部ツール用 CSS の書き出し (`dakuten_font`)・組み込み
/// エンジンの濁点フォント資産 (`epub_lite`) が同じ表記を使う。
pub fn format_line_height(line_height: f64) -> String {
    let mut text = line_height.to_string();
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.push('0');
        }
    }
    text
}

/// `line-height` 設定の値 (数値 / 数値文字列) を CSS 用の行高にする。
/// 未設定・不正な値は既定の 1.8 (native / Worker 共通)。
pub fn line_height_from_value(value: Option<&serde_yaml::Value>) -> f64 {
    value
        .and_then(|value| match value {
            serde_yaml::Value::Number(number) => {
                number.as_f64().or_else(|| number.as_i64().map(|i| i as f64))
            }
            serde_yaml::Value::String(text) => text.parse::<f64>().ok(),
            _ => None,
        })
        .unwrap_or(1.8)
}

/// `replace.txt` の中身を (置換前, 置換後) の並びにする。
///
/// fs を使わないので Worker でも同じ規則で読める (`replace.txt` は
/// ObjectStore 上の小説データから読む)。
pub fn parse_replace_patterns(content: &str) -> Vec<(String, String)> {
    let mut patterns = Vec::new();
    for line in content.strip_prefix('\u{feff}').unwrap_or(content).lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with(';') {
            continue;
        }
        if let Some((pattern, replacement)) = line.split_once('\t') {
            patterns.push((pattern.to_string(), replacement.to_string()));
        }
    }
    patterns
}

#[cfg(feature = "native-runtime")]
pub fn load_replace_patterns(path: &Path) -> crate::error::Result<Vec<(String, String)>> {
    crate::application::novel_access::require_private_path(path)?;
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(parse_replace_patterns(&content))
}

#[cfg(feature = "native-runtime")]
fn load_replace_patterns_with_global(
    local_path: &Path,
    archive_path: &Path,
) -> crate::error::Result<Vec<(String, String)>> {
    let mut patterns = load_replace_patterns(local_path)?;
    let Some(root) = find_narou_root_from(archive_path)? else { return Ok(patterns); };
    let global_path = root.join("replace.txt");
    if global_path != local_path { patterns.extend(load_replace_patterns(&global_path)?); }
    Ok(patterns)
}

#[cfg(feature = "native-runtime")]
fn find_narou_root_from(start: &Path) -> crate::error::Result<Option<PathBuf>> {
    let mut current = match fs::metadata(start) {
        Ok(metadata) if metadata.is_file() => match start.parent() {
            Some(parent) => parent.to_path_buf(),
            None => return Ok(None),
        },
        Ok(_) => start.to_path_buf(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => start.to_path_buf(),
        Err(error) => return Err(error.into()),
    };
    loop {
        match fs::metadata(current.join(".narou")) {
            Ok(metadata) if metadata.is_dir() => return Ok(Some(current)),
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.into()),
        }
        if !current.pop() { return Ok(None); }
    }
}

#[cfg(test)]
mod tests {

    use super::NovelSettings;

    #[test]
    fn default_enables_half_indent_bracket_like_ruby() {
        assert!(NovelSettings::default().enable_half_indent_bracket);
    }

    #[test]
    fn output_title_projection_preserves_raw_title_fields() {
        let raw_title = "【書籍化】作品名";
        let settings = NovelSettings {
            title: Some(raw_title.to_string()),
            novel_title: raw_title.to_string(),
            enable_strip_title_prefix: true,
            ..NovelSettings::default()
        };

        assert_eq!(settings.title_for_output(raw_title), "作品名");
        assert_eq!(settings.title.as_deref(), Some(raw_title));
        assert_eq!(settings.novel_title, raw_title);
    }

    #[test]
    fn rotate_image_setting_maps_ini_semantics() {
        use super::ImageRotation;
        // 未指定・auto・ini・空文字は INI の RotateImage に従う。
        for value in ["", "auto", "INI", " auto "] {
            assert_eq!(ImageRotation::from_setting(value), None, "{value:?}");
        }
        // INI と同じ意味: 1=+90°, 2=-90°、それ以外は回転しない。
        assert_eq!(ImageRotation::from_setting("1"), Some(ImageRotation::Cw90));
        assert_eq!(ImageRotation::from_setting("2"), Some(ImageRotation::Ccw90));
        for value in ["0", "off", "false", "true", "bogus"] {
            assert_eq!(
                ImageRotation::from_setting(value),
                Some(ImageRotation::Off),
                "{value:?}"
            );
        }
        assert_eq!(ImageRotation::Off.ini_value(), "0");
        assert_eq!(ImageRotation::Cw90.ini_value(), "1");
        assert_eq!(ImageRotation::Ccw90.ini_value(), "2");
    }

    #[test]
    fn load_for_novel_reads_project_local_setting_defaults() {
        // `TempDir` は panic 時も Drop で消えるので、落ちたテストの残骸が
        // 一時ディレクトリに溜まらない。
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();
        let archive_path = root.join("settings-input");
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        std::fs::create_dir_all(&archive_path).unwrap();
        std::fs::write(
            root.join(".narou").join("local_setting.yaml"),
            "default.enable_inspect: true\ndefault.enable_erase_introduction: true\ndefault.enable_add_date_to_title: true\ndefault.title_date_format: \"$t (%F) $ns\"\ndefault.title_date_target: general_lastup\n",
        )
        .unwrap();

        let settings = {
            let _guard = crate::test_support::set_current_dir_for_test(&archive_path);
            NovelSettings::load_for_novel(1, "title", "author", &archive_path).unwrap()
        };

        assert!(settings.enable_inspect);
        assert!(settings.enable_erase_introduction);
        assert!(settings.enable_add_date_to_title);
        assert_eq!(settings.title_date_format, "$t (%F) $ns");
        assert_eq!(settings.title_date_target, "general_lastup");

    }

    #[test]
    fn converter_reads_sqlite_backed_default_and_force_settings() {
        if crate::native::sqlite::state::legacy_yaml_active() {
            return;
        }
        // `TempDir` は panic 時も Drop で消えるので、落ちたテストの残骸が
        // 一時ディレクトリに溜まらない。
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();
        let archive_path = root.join("settings-input");
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        std::fs::create_dir_all(&archive_path).unwrap();
        std::fs::write(root.join(".narou").join("storage-backend"), "sqlite\n").unwrap();

        let mut map = crate::db::settings::SettingsMap::new();
        map.insert(
            "default.enable_yokogaki".into(),
            serde_yaml::Value::Bool(true),
        );
        map.insert(
            "default.enable_illust".into(),
            serde_yaml::Value::Bool(false),
        );
        map.insert(
            "default.enable_add_date_to_title".into(),
            serde_yaml::Value::Bool(true),
        );
        crate::db::settings::save_for_root(root, crate::setting_core::SettingScope::Local, &map)
            .unwrap();

        // This stale file must not override settings saved to SQLite app_state.
        std::fs::write(
            root.join(".narou").join("local_setting.yaml"),
            "default.enable_yokogaki: false\ndefault.enable_illust: true\n",
        )
        .unwrap();

        {
            let _guard = crate::test_support::set_current_dir_for_test(&archive_path);
            let settings = NovelSettings::load_for_novel(1, "title", "author", &archive_path).unwrap();
            assert!(settings.enable_yokogaki);
            assert!(!settings.enable_illust);
            assert!(settings.enable_add_date_to_title);
        }

        map.insert(
            "force.enable_yokogaki".into(),
            serde_yaml::Value::Bool(false),
        );
        map.insert("force.enable_illust".into(), serde_yaml::Value::Bool(true));
        map.insert(
            "force.enable_add_date_to_title".into(),
            serde_yaml::Value::Bool(false),
        );
        crate::db::settings::save_for_root(root, crate::setting_core::SettingScope::Local, &map)
            .unwrap();

        {
            let _guard = crate::test_support::set_current_dir_for_test(&archive_path);
            let forced = NovelSettings::load_for_novel(1, "title", "author", &archive_path).unwrap();
            assert!(!forced.enable_yokogaki);
            assert!(forced.enable_illust);
            assert!(!forced.enable_add_date_to_title);

            let no_force = NovelSettings::load_for_novel_with_options(
                1,
                "title",
                "author",
                &archive_path,
                true,
                false,
            ).unwrap();
            assert!(no_force.enable_yokogaki);
            assert!(!no_force.enable_illust);
            assert!(no_force.enable_add_date_to_title);
        }

    }

    #[test]
    fn load_for_novel_with_options_ignores_force_and_default_settings() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();
        let archive_path = root.join("settings-input");
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        std::fs::create_dir_all(&archive_path).unwrap();
        std::fs::write(
            root.join(".narou").join("local_setting.yaml"),
            "default.enable_inspect: true\nforce.enable_erase_introduction: true\n",
        )
        .unwrap();

        let (ignore_default, ignore_force) = {
            let _guard = crate::test_support::set_current_dir_for_test(&archive_path);
            (
                NovelSettings::load_for_novel_with_options(
                    1,
                    "title",
                    "author",
                    &archive_path,
                    false,
                    true,
                ).unwrap(),
                NovelSettings::load_for_novel_with_options(
                    1,
                    "title",
                    "author",
                    &archive_path,
                    true,
                    false,
                ).unwrap(),
            )
        };

        assert!(!ignore_default.enable_inspect);
        assert!(!ignore_force.enable_erase_introduction);

    }

    #[test]
    fn load_for_novel_appends_global_replace_patterns_after_local_patterns() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();
        let archive_path = root.join("settings-input");
        std::fs::create_dir_all(root.join(".narou")).unwrap();
        std::fs::create_dir_all(&archive_path).unwrap();
        std::fs::write(root.join("replace.txt"), "GLOBAL\tglobal\n").unwrap();
        std::fs::write(archive_path.join("replace.txt"), "LOCAL\tlocal\n").unwrap();

        let settings = NovelSettings::load_for_novel(1, "title", "author", &archive_path).unwrap();

        assert_eq!(
            settings.replace_patterns,
            vec![
                ("LOCAL".to_string(), "local".to_string()),
                ("GLOBAL".to_string(), "global".to_string()),
            ]
        );

    }
    #[test]
    fn native_settings_reject_private_ini_read_failure_instead_of_defaulting() {
        let root = tempfile::tempdir().unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(root.path());
        std::fs::create_dir(root.path().join(".narou")).unwrap();
        let input = root.path().join("settings-input");
        std::fs::create_dir_all(input.join("setting.ini")).unwrap();
        assert!(NovelSettings::load_for_novel(1, "title", "author", &input).is_err());
        assert!(NovelSettings::create_for_text_file_with_options(&input, "source.txt", false, false).is_err());
    }

    #[test]
    fn standalone_text_settings_propagate_local_settings_io_errors() {
        let libraries = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-libraries");
        std::fs::create_dir_all(&libraries).unwrap();
        let root = tempfile::Builder::new().prefix("text-settings-io-").tempdir_in(libraries).unwrap();
        let _cwd = crate::test_support::set_current_dir_for_test(root.path());
        let _database = crate::test_database::isolate_database_for_test();
        std::fs::create_dir_all(root.path().join(".narou/local_setting.yaml")).unwrap();
        let input = root.path().join("settings-input");
        std::fs::create_dir(&input).unwrap();
        let error = NovelSettings::create_for_text_file_with_options(&input, "source.txt", false, false).unwrap_err();
        assert!(matches!(error, crate::error::NarouError::Io(_)), "{error}");
    }

}
