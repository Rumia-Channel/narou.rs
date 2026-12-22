use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::setting_info::{self, VarInfo, VarType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingScope {
    Local,
    Global,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceRelatedSettingChanges {
    pub device_display_name: &'static str,
    pub changes: Vec<(String, serde_yaml::Value)>,
}

pub fn setting_scope(name: &str) -> Option<SettingScope> {
    let vars = setting_info::setting_variables();
    if vars.local.iter().any(|(n, _)| *n == name) {
        return Some(SettingScope::Local);
    }
    if vars.global.iter().any(|(n, _)| *n == name) {
        return Some(SettingScope::Global);
    }
    if name
        .strip_prefix("default.")
        .or_else(|| name.strip_prefix("force."))
        .is_some_and(|rest| original_setting_var_info(rest).is_some())
    {
        return Some(SettingScope::Local);
    }
    if setting_info::is_known_default_arg_name(name) {
        return Some(SettingScope::Local);
    }
    None
}

/// 保存済み設定値を bool として解釈する。
///
/// `Bool` と `Number` (非 0) のほか、`String` は前後の空白と大文字小文字を
/// 無視して `true`/`yes`/`on`/`1` を真、`false`/`no`/`off`/`0` を偽とする。
/// 未設定や解釈できない値 (`Null`・配列・Map・それ以外の文字列) は `None`。
pub fn setting_bool_value(value: &serde_yaml::Value) -> Option<bool> {
    match value {
        serde_yaml::Value::Bool(value) => Some(*value),
        serde_yaml::Value::Number(value) => value.as_i64().map(|value| value != 0),
        serde_yaml::Value::String(value) => match value.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// 設定 map の `key` を bool として読む。未設定・解釈不能は `default`。
pub fn bool_or(map: &HashMap<String, serde_yaml::Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(setting_bool_value).unwrap_or(default)
}

/// 環境変数スイッチの解釈 (既定 ON の機能を `0`/`false`/`no`/`off` で切る形)。
/// 前後の空白と大文字小文字を無視し、それ以外の値は有効のままにする。
pub fn flag_enabled(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// 変換済みテキストを保存するか (`convert.keep-txt`)。
///
/// `env_override` (`NAROU_RS_KEEP_TXT`) が最優先、次に設定 map、未設定は
/// `default`。文字列は [`flag_enabled`] と同じ「切る値の列挙」で解釈する
/// (空文字や解釈できない文字列は保存する側)。既定は呼び出し側が明示する
/// (native のファイル経路と `ConvertService` は `true`、Worker は `false`)。
pub fn keep_converted_text(
    map: &HashMap<String, serde_yaml::Value>,
    env_override: Option<&str>,
    default: bool,
) -> bool {
    if let Some(raw) = env_override {
        return flag_enabled(raw);
    }
    match map.get("convert.keep-txt") {
        Some(serde_yaml::Value::String(value)) => flag_enabled(value),
        Some(value) => setting_bool_value(value).unwrap_or(default),
        None => default,
    }
}

/// ブラウザ EPUB 変換 (Worker の browser-epub plan API) を有効にする設定。
pub const BROWSER_EPUB_SETTING: &str = "convert.browser-epub";

/// `convert.browser-epub` を解釈する。未設定・解釈不能は `default`。
pub fn browser_epub_enabled(
    map: &HashMap<String, serde_yaml::Value>,
    default: bool,
) -> bool {
    map.get(BROWSER_EPUB_SETTING)
        .and_then(setting_bool_value)
        .unwrap_or(default)
}

pub fn cast_setting_value(name: &str, value_str: &str) -> Result<serde_yaml::Value, String> {
    if let Some(info) = setting_info::setting_variables().get(name) {
        return cast_value_for_type(info.var_type, value_str, info.select_keys.as_deref());
    }

    if let Some(rest) = name
        .strip_prefix("default.")
        .or_else(|| name.strip_prefix("force."))
        && let Some(info) = original_setting_var_info(rest) {
            return cast_value_for_type(info.var_type, value_str, info.select_keys.as_deref());
        }

    if setting_info::is_known_default_arg_name(name) {
        return Ok(serde_yaml::Value::String(value_str.to_string()));
    }

    Err(format!("{} は不明な名前です", name))
}

pub fn coerce_json_setting_value(
    name: &str,
    value: &serde_json::Value,
) -> Result<serde_yaml::Value, String> {
    if let Some(info) = setting_info::setting_variables().get(name) {
        return coerce_value_for_type(info, value);
    }
    if let Some(base_name) = name
        .strip_prefix("default.")
        .or_else(|| name.strip_prefix("force."))
        && let Some(info) = original_setting_var_info(base_name) {
            return coerce_value_for_type(&info, value);
        }
    if setting_info::is_known_default_arg_name(name) {
        return coerce_string_value(value);
    }
    Err("不明な設定名です".to_string())
}

pub fn apply_device_related_settings(
    settings: &mut HashMap<String, serde_yaml::Value>,
) -> Option<DeviceRelatedSettingChanges> {
    let device = settings.get("device").and_then(|value| match value {
        serde_yaml::Value::String(s) => Some(s.to_string()),
        _ => None,
    })?;

    let device_key = device.to_ascii_lowercase();
    let device_display_name = match device_key.as_str() {
        "kindle" => "Kindle",
        "kobo" => "Kobo",
        "epub" => "EPUB",
        "ibunko" => "i文庫",
        "reader" => "SonyReader",
        "ibooks" => "iBooks",
        _ => return None,
    };

    let related = [(
        "default.enable_half_indent_bracket",
        serde_yaml::Value::Bool(device_key == "kindle"),
    )];

    let mut changes = Vec::new();
    for (name, new_value) in related {
        if settings.get(name) != Some(&new_value) {
            settings.insert(name.to_string(), new_value.clone());
            changes.push((name.to_string(), new_value));
        }
    }

    Some(DeviceRelatedSettingChanges {
        device_display_name,
        changes,
    })
}

pub fn yaml_value_display(v: &serde_yaml::Value) -> String {
    match v {
        serde_yaml::Value::Bool(b) => b.to_string(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Null => String::new(),
        other => format!("{:?}", other),
    }
}

pub fn var_type_description(vt: VarType) -> &'static str {
    match vt {
        VarType::Boolean => "true/false  ",
        VarType::Integer => "整数        ",
        VarType::Float => "小数点数    ",
        VarType::String | VarType::Select => "文字列      ",
        VarType::Directory => "フォルダパス",
        VarType::Multiple => "文字列(複数)",
    }
}

fn original_setting_var_info(name: &str) -> Option<VarInfo> {
    setting_info::original_setting_var_infos()
        .into_iter()
        .find(|(setting_name, _)| *setting_name == name)
        .map(|(_, info)| info)
}

fn cast_value_for_type(
    var_type: VarType,
    value_str: &str,
    select_keys: Option<&[String]>,
) -> Result<serde_yaml::Value, String> {
    match var_type {
        VarType::Select => {
            if let Some(keys) = select_keys
                && !keys.iter().any(|k| k == value_str) {
                    return Err(format!(
                        "不明な値です。{} の中から指定して下さい",
                        keys.join(", ")
                    ));
                }
            Ok(serde_yaml::Value::String(value_str.to_string()))
        }
        VarType::Multiple => {
            if let Some(keys) = select_keys {
                for part in value_str.split(',') {
                    if !keys.iter().any(|k| k == part) {
                        return Err(format!(
                            "不明な値です。{} の中から指定して下さい",
                            keys.join(", ")
                        ));
                    }
                }
            }
            Ok(serde_yaml::Value::String(value_str.to_string()))
        }
        VarType::Boolean => {
            let lower = value_str.trim().to_ascii_lowercase();
            match lower.as_str() {
                "true" => Ok(serde_yaml::Value::Bool(true)),
                "false" => Ok(serde_yaml::Value::Bool(false)),
                _ => Err(format!(
                    "値が {} ではありません",
                    var_type_description(VarType::Boolean).trim_end()
                )),
            }
        }
        VarType::Integer => parse_ruby_integer(value_str)
            .map(serde_yaml::Value::Number)
            .ok_or_else(|| {
                format!(
                    "値が {} ではありません",
                    var_type_description(VarType::Integer).trim_end()
                )
            }),
        VarType::Float => parse_ruby_float(value_str)
            .map(|f| serde_yaml::Value::Number(serde_yaml::Number::from(f)))
            .ok_or_else(|| {
                format!(
                    "値が {} ではありません",
                    var_type_description(VarType::Float).trim_end()
                )
            }),
        VarType::String => Ok(serde_yaml::Value::String(value_str.to_string())),
        VarType::Directory => {
            let path = Path::new(value_str);
            if !path.is_dir() {
                return Err(format!(
                    "値が {} ではありません",
                    var_type_description(VarType::Directory).trim_end()
                ));
            }
            let expanded = fs::canonicalize(path).map_err(|_| {
                format!(
                    "値が {} ではありません",
                    var_type_description(VarType::Directory).trim_end()
                )
            })?;
            Ok(serde_yaml::Value::String(
                strip_extended_path_prefix(expanded)
                    .to_string_lossy()
                    .to_string(),
            ))
        }
    }
}

/// Ruby の `Integer()` 相当のパース。前後の空白除去、符号、`0x`/`0o`/`0b`/`0d`
/// プレフィックス、先頭 `0` の8進数、桁の間の `_` を受理する。
fn parse_ruby_integer(value_str: &str) -> Option<serde_yaml::Number> {
    let trimmed = value_str.trim();
    let (negative, digits_str) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let (radix, digits): (u32, &str) = if let Some(rest) = digits_str.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = digits_str.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = digits_str.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = digits_str.strip_prefix("0d") {
        (10, rest)
    } else if digits_str.len() > 1 && digits_str.starts_with('0') {
        // Ruby の Integer() は先頭が 0 の数字列を8進数として解釈する
        (8, &digits_str[1..])
    } else {
        (10, digits_str)
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i128 = 0;
    let mut prev_digit = false;
    let mut chars = digits.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '_' {
            // `_` は桁と桁の間だけ許可される
            if !prev_digit || !chars.peek().is_some_and(|c| c.is_digit(radix)) {
                return None;
            }
            continue;
        }
        let d = ch.to_digit(radix)? as i128;
        value = value.checked_mul(radix as i128)?.checked_add(d)?;
        prev_digit = true;
    }
    if !prev_digit {
        return None;
    }
    let signed = if negative { -value } else { value };
    if let Ok(v) = i64::try_from(signed) {
        return Some(serde_yaml::Number::from(v));
    }
    if negative {
        return None;
    }
    // YAML の整数は u64 まで表せるので、正の値は i64 を超えても受理する
    u64::try_from(signed).ok().map(serde_yaml::Number::from)
}

/// Ruby の `Float()` 相当のパース。`Integer()` と同じく桁の間の `_` を許し、
/// `NaN` / `Infinity` (大小無視) を受理する。`0x` などの基数指定は受理しない。
fn parse_ruby_float(value_str: &str) -> Option<f64> {
    let trimmed = value_str.trim();
    // `_` は数字と数字の間だけ許可される
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut prev_digit = false;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '_' {
            if !prev_digit || !chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            continue;
        }
        prev_digit = ch.is_ascii_digit();
        cleaned.push(ch);
    }
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<f64>().ok()
}

fn coerce_value_for_type(
    info: &VarInfo,
    value: &serde_json::Value,
) -> Result<serde_yaml::Value, String> {
    match info.var_type {
        VarType::Boolean => coerce_bool_value(value),
        VarType::Integer => coerce_integer_value(value),
        VarType::Float => coerce_float_value(value),
        VarType::String => coerce_string_value(value),
        VarType::Select => coerce_select_value(value, info.select_keys.as_deref()),
        VarType::Multiple => coerce_multiple_value(value, info.select_keys.as_deref()),
        VarType::Directory => coerce_directory_value(value),
    }
}

fn coerce_bool_value(value: &serde_json::Value) -> Result<serde_yaml::Value, String> {
    match value {
        serde_json::Value::Bool(flag) => Ok(serde_yaml::Value::Bool(*flag)),
        serde_json::Value::String(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Ok(serde_yaml::Value::Bool(true)),
            "false" => Ok(serde_yaml::Value::Bool(false)),
            _ => Err("true か false を指定して下さい".to_string()),
        },
        _ => Err("true か false を指定して下さい".to_string()),
    }
}

fn coerce_integer_value(value: &serde_json::Value) -> Result<serde_yaml::Value, String> {
    let number = match value {
        serde_json::Value::Number(raw) => raw
            .as_i64()
            .map(serde_yaml::Number::from)
            .ok_or_else(|| "整数を指定して下さい".to_string())?,
        serde_json::Value::String(raw) => parse_ruby_integer(raw)
            .ok_or_else(|| "整数を指定して下さい".to_string())?,
        _ => return Err("整数を指定して下さい".to_string()),
    };
    Ok(serde_yaml::Value::Number(number))
}

fn coerce_float_value(value: &serde_json::Value) -> Result<serde_yaml::Value, String> {
    let number = match value {
        serde_json::Value::Number(raw) => raw
            .as_f64()
            .ok_or_else(|| "数値を指定して下さい".to_string())?,
        serde_json::Value::String(raw) => parse_ruby_float(raw)
            .ok_or_else(|| "数値を指定して下さい".to_string())?,
        _ => return Err("数値を指定して下さい".to_string()),
    };
    Ok(serde_yaml::Value::Number(serde_yaml::Number::from(number)))
}

fn coerce_string_value(value: &serde_json::Value) -> Result<serde_yaml::Value, String> {
    match value {
        serde_json::Value::String(raw) => Ok(serde_yaml::Value::String(raw.clone())),
        serde_json::Value::Number(raw) => Ok(serde_yaml::Value::String(raw.to_string())),
        serde_json::Value::Bool(raw) => Ok(serde_yaml::Value::String(raw.to_string())),
        _ => Err("文字列を指定して下さい".to_string()),
    }
}

fn coerce_select_value(
    value: &serde_json::Value,
    select_keys: Option<&[String]>,
) -> Result<serde_yaml::Value, String> {
    let selected = match value {
        serde_json::Value::String(raw) => raw.clone(),
        _ => return Err("選択肢の中から指定して下さい".to_string()),
    };
    if let Some(keys) = select_keys
        && !keys.iter().any(|key| key == &selected) {
            return Err(format!(
                "不明な値です。{} の中から指定して下さい",
                keys.join(", ")
            ));
        }
    Ok(serde_yaml::Value::String(selected))
}

fn coerce_multiple_value(
    value: &serde_json::Value,
    select_keys: Option<&[String]>,
) -> Result<serde_yaml::Value, String> {
    let raw = match value {
        serde_json::Value::String(raw) => raw.clone(),
        serde_json::Value::Array(values) => values
            .iter()
            .map(|item| match item {
                serde_json::Value::String(text) => Ok(text.clone()),
                _ => Err("複数選択の値が不正です".to_string()),
            })
            .collect::<Result<Vec<_>, _>>()?
            .join(","),
        _ => return Err("複数選択の値が不正です".to_string()),
    };
    if let Some(keys) = select_keys {
        for part in raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            if !keys.iter().any(|key| key == part) {
                return Err(format!(
                    "不明な値です。{} の中から指定して下さい",
                    keys.join(", ")
                ));
            }
        }
    }
    Ok(serde_yaml::Value::String(raw))
}

fn coerce_directory_value(value: &serde_json::Value) -> Result<serde_yaml::Value, String> {
    let raw = match value {
        serde_json::Value::String(raw) => raw.trim(),
        _ => return Err("存在するフォルダを指定して下さい".to_string()),
    };
    let path = Path::new(raw);
    if !path.is_dir() {
        return Err("存在するフォルダを指定して下さい".to_string());
    }
    let canonical =
        fs::canonicalize(path).map_err(|_| "存在するフォルダを指定して下さい".to_string())?;
    Ok(serde_yaml::Value::String(
        strip_extended_path_prefix(canonical)
            .to_string_lossy()
            .to_string(),
    ))
}

fn strip_extended_path_prefix(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_dynamic_setting_names_are_validated() {
        assert!(matches!(
            setting_scope("default.enable_auto_indent"),
            Some(SettingScope::Local)
        ));
        assert!(matches!(
            setting_scope("force.enable_auto_indent"),
            Some(SettingScope::Local)
        ));
        assert!(matches!(
            setting_scope("default_args.trace"),
            Some(SettingScope::Local)
        ));
        assert!(matches!(
            setting_scope("default_args.console"),
            Some(SettingScope::Local)
        ));

        assert!(setting_scope("default.not_exists").is_none());
        assert!(setting_scope("force.not_exists").is_none());
        assert!(setting_scope("default_args.not_exists").is_none());
    }

    #[test]
    fn unknown_dynamic_values_are_rejected() {
        assert!(cast_setting_value("default_args.not_exists", "-n").is_err());
        assert!(cast_setting_value("default.not_exists", "true").is_err());
        assert!(cast_setting_value("webui.table.reload-timing", "invalid").is_err());
        assert!(cast_setting_value("webui.table.reload-timing", "every").is_ok());
        assert!(cast_setting_value("webui.theme", "unknown").is_err());
        assert!(cast_setting_value("webui.theme", "Cerulean").is_ok());
        assert!(cast_setting_value("webui.new-tag-color", "purple").is_err());
        assert!(cast_setting_value("webui.new-tag-color", "default").is_ok());
        assert!(cast_setting_value("webui.new-tag-color", "white").is_ok());
        assert!(cast_setting_value("default.title_date_align", "middle").is_err());
        assert!(cast_setting_value("default.title_date_align", "left").is_ok());
    }

    #[test]
    fn json_coercion_supports_web_input_shapes() {
        let value =
            coerce_json_setting_value("update.interval", &serde_json::json!("1.5")).unwrap();
        assert_eq!(
            value,
            serde_yaml::Value::Number(serde_yaml::Number::from(1.5))
        );

        let value = coerce_json_setting_value(
            "convert.copy-to-grouping",
            &serde_json::json!(["device", "site"]),
        )
        .unwrap();
        assert_eq!(value, serde_yaml::Value::String("device,site".to_string()));
    }

    #[test]
    fn json_coercion_rejects_unknown_select_value() {
        assert!(
            coerce_json_setting_value("webui.table.reload-timing", &serde_json::json!("invalid"))
                .is_err()
        );
        assert!(
            coerce_json_setting_value("webui.new-tag-color", &serde_json::json!("purple"))
                .is_err()
        );
        assert!(
            coerce_json_setting_value("webui.new-tag-color", &serde_json::json!("white"))
                .is_ok()
        );
    }

    #[cfg(windows)]
    #[test]
    fn strip_extended_path_prefix_restores_unc_prefix() {
        assert_eq!(
            strip_extended_path_prefix(std::path::PathBuf::from(
                r"\\?\UNC\hostname\path\to\noveldir"
            )),
            std::path::PathBuf::from(r"\\hostname\path\to\noveldir")
        );
    }

    #[cfg(windows)]
    #[test]
    fn strip_extended_path_prefix_restores_drive_path() {
        assert_eq!(
            strip_extended_path_prefix(std::path::PathBuf::from(r"\\?\C:\noveldir")),
            std::path::PathBuf::from(r"C:\noveldir")
        );
    }

    #[test]
    fn device_related_settings_update_half_indent() {
        let mut settings = HashMap::from([(
            "device".to_string(),
            serde_yaml::Value::String("kobo".to_string()),
        )]);
        let changed = apply_device_related_settings(&mut settings).unwrap();

        assert_eq!(changed.device_display_name, "Kobo");
        assert_eq!(
            settings.get("default.enable_half_indent_bracket"),
            Some(&serde_yaml::Value::Bool(false))
        );
    }

    #[test]
    fn setting_bool_value_accepts_ruby_style_values() {
        for (value, expected) in [
            (serde_yaml::Value::Bool(true), Some(true)),
            (serde_yaml::Value::Bool(false), Some(false)),
            (serde_yaml::Value::Number(1.into()), Some(true)),
            (serde_yaml::Value::Number(0.into()), Some(false)),
            (serde_yaml::Value::String("true".into()), Some(true)),
            (serde_yaml::Value::String("TRUE".into()), Some(true)),
            (serde_yaml::Value::String(" yes ".into()), Some(true)),
            (serde_yaml::Value::String("On".into()), Some(true)),
            (serde_yaml::Value::String("1".into()), Some(true)),
            (serde_yaml::Value::String("false".into()), Some(false)),
            (serde_yaml::Value::String("NO".into()), Some(false)),
            (serde_yaml::Value::String("off".into()), Some(false)),
            (serde_yaml::Value::String("0".into()), Some(false)),
            (serde_yaml::Value::String("maybe".into()), None),
            (serde_yaml::Value::Null, None),
            (serde_yaml::Value::Sequence(Vec::new()), None),
        ] {
            assert_eq!(setting_bool_value(&value), expected, "{value:?}");
        }
    }

    #[test]
    fn bool_or_uses_the_explicit_default() {
        let map = HashMap::from([
            (
                "enabled".to_string(),
                serde_yaml::Value::String(" on ".into()),
            ),
            (
                "broken".to_string(),
                serde_yaml::Value::String("maybe".into()),
            ),
        ]);
        assert!(bool_or(&map, "enabled", false));
        assert!(!bool_or(&map, "broken", false));
        assert!(bool_or(&map, "broken", true));
        assert!(bool_or(&map, "missing", true));
        assert!(!bool_or(&map, "missing", false));
    }

    #[test]
    fn flag_enabled_only_treats_off_values_as_disabled() {
        for disabled in ["0", "false", "FALSE", " no ", "off"] {
            assert!(!flag_enabled(disabled), "{disabled:?}");
        }
        for enabled in ["1", "true", "", "yes", "on", "other"] {
            assert!(flag_enabled(enabled), "{enabled:?}");
        }
    }

    #[test]
    fn browser_epub_setting_is_boolean_with_default_fallback() {
        let setting = |value: serde_yaml::Value| {
            HashMap::from([("convert.browser-epub".to_string(), value)])
        };
        assert!(browser_epub_enabled(&setting(serde_yaml::Value::Bool(true)), false));
        assert!(!browser_epub_enabled(&setting(serde_yaml::Value::Bool(false)), true));
        assert!(!browser_epub_enabled(&setting(serde_yaml::Value::String("off".into())), true));
        assert!(browser_epub_enabled(&setting(serde_yaml::Value::String("yes".into())), false));
        assert!(browser_epub_enabled(&HashMap::new(), true));
        assert!(!browser_epub_enabled(&HashMap::new(), false));
        assert!(browser_epub_enabled(&setting(serde_yaml::Value::String("unexpected".into())), true));
    }

    #[test]
    fn keep_converted_text_prefers_env_then_setting_then_default() {
        let setting = |value: serde_yaml::Value| {
            HashMap::from([("convert.keep-txt".to_string(), value)])
        };
        let enabled = setting(serde_yaml::Value::Bool(true));
        let disabled = setting(serde_yaml::Value::Bool(false));
        // env が最優先 (設定が true でも env の 0/off で切れる)。
        assert!(!keep_converted_text(&enabled, Some(" 0 "), true));
        assert!(!keep_converted_text(&enabled, Some("off"), true));
        assert!(keep_converted_text(&disabled, Some("1"), false));
        // 設定は Bool と Number (非 0) を解釈する。
        assert!(!keep_converted_text(&disabled, None, true));
        assert!(keep_converted_text(&enabled, None, false));
        assert!(!keep_converted_text(
            &setting(serde_yaml::Value::Number(0.into())),
            None,
            true
        ));
        assert!(keep_converted_text(
            &setting(serde_yaml::Value::Number(1.into())),
            None,
            false
        ));
        // 文字列は「切る値の列挙」だけで解釈する (解釈できない文字列は保存する側)。
        assert!(keep_converted_text(
            &setting(serde_yaml::Value::String("maybe".into())),
            None,
            false
        ));
        assert!(!keep_converted_text(
            &setting(serde_yaml::Value::String("0".into())),
            None,
            true
        ));
        // 未設定・解釈不能は呼び出し側の既定 (native true / Worker false)。
        assert!(keep_converted_text(&HashMap::new(), None, true));
        assert!(!keep_converted_text(&HashMap::new(), None, false));
        assert!(keep_converted_text(
            &setting(serde_yaml::Value::Null),
            None,
            true
        ));
    }
}
