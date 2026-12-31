use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::de;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NovelRecord {
    pub id: i64,
    pub author: String,
    pub title: String,
    pub file_title: String,
    pub toc_url: String,
    pub sitename: String,
    #[serde(default)]
    pub novel_type: u8,
    #[serde(default, deserialize_with = "deserialize_nilable_bool")]
    pub end: bool,
    #[serde(with = "crate::db::ruby_time")]
    pub last_update: DateTime<Utc>,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub new_arrivals_date: Option<DateTime<Utc>>,
    #[serde(default)]
    pub use_subdirectory: bool,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub general_firstup: Option<DateTime<Utc>>,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub novelupdated_at: Option<DateTime<Utc>>,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub general_lastup: Option<DateTime<Utc>>,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub last_mail_date: Option<DateTime<Utc>>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub ncode: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub general_all_no: Option<i64>,
    #[serde(default)]
    pub length: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_nilable_bool")]
    pub suspend: bool,
    #[serde(default, deserialize_with = "deserialize_nilable_bool")]
    pub is_narou: bool,
    #[serde(with = "crate::db::ruby_time::option", default)]
    pub last_check_date: Option<DateTime<Utc>>,
    #[serde(
        default,
        deserialize_with = "deserialize_nilable_bool",
        skip_serializing_if = "std::ops::Not::not",
        rename = "_convert_failure"
    )]
    pub convert_failure: bool,
    /// Set once a fetch failed without a login cookie but succeeded with it.
    /// Novels flagged here send the stored login cookie up front; every other
    /// novel stays anonymous until a fetch actually needs authentication.
    #[serde(
        default,
        deserialize_with = "deserialize_nilable_bool",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub requires_login: bool,
    /// Identifier of the stored login credential that made this novel's fetch
    /// work. `requires_login` says a cookie is needed; this says *which* one,
    /// so a site with several logins (a main account and the one in a マイピク)
    /// does not walk the whole list on every run. Absent until one succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_session: Option<String>,
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_fields: BTreeMap<String, serde_yaml::Value>,
}

impl NovelRecord {
    pub const RAW_TITLE_KEY: &'static str = "raw_title";

    /// Classification is metadata, not a user-editable tag.
    pub fn attribute_tag(&self) -> Option<&str> {
        self.extra_fields.get("attribute_tag")
            .and_then(serde_yaml::Value::as_str)
            .filter(|tag| crate::attribute_tag::is_attribute_tag(tag))
    }

    pub fn set_attribute_tag(&mut self, tag: &str) {
        assert!(crate::attribute_tag::is_attribute_tag(tag));
        self.extra_fields.insert(
            "attribute_tag".to_string(),
            serde_yaml::Value::String(tag.to_string()),
        );
    }

    pub fn average_length(&self) -> i64 {
        match (self.length, self.general_all_no) {
            (Some(length), Some(episodes)) if length > 0 && episodes > 0 => length / episodes,
            _ => 0,
        }
    }

    pub fn raw_title(&self) -> &str {
        self.extra_fields
            .get(Self::RAW_TITLE_KEY)
            .and_then(serde_yaml::Value::as_str)
            .filter(|title| !title.is_empty())
            .unwrap_or(&self.title)
    }

    pub fn has_raw_title(&self) -> bool {
        self.extra_fields
            .get(Self::RAW_TITLE_KEY)
            .and_then(serde_yaml::Value::as_str)
            .is_some()
    }

    pub fn set_raw_title(&mut self, raw_title: impl Into<String>) {
        self.extra_fields.insert(
            Self::RAW_TITLE_KEY.to_string(),
            serde_yaml::Value::String(raw_title.into()),
        );
    }

    /// Page the novel was registered from, when it differs from `toc_url`.
    ///
    /// `toc_url` is what gets fetched and is not always the page a reader
    /// knows: Pixiv keeps the API endpoint there, so the page the user typed
    /// (`/novel/series/<id>`, `/works/<id>`) is remembered separately and shown
    /// as the link in the Web UI.
    pub const ORIGINAL_URL_KEY: &'static str = "original_url";

    pub(crate) fn is_page_url(url: &str) -> bool {
        url.split_once("://").is_some_and(|(scheme, address)| {
            !address.is_empty()
                && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        })
    }

    pub fn original_url(&self) -> Option<&str> {
        self.extra_fields
            .get(Self::ORIGINAL_URL_KEY)
            .and_then(serde_yaml::Value::as_str)
            .filter(|url| Self::is_page_url(url))
    }

    /// Remember page URLs only; ID/N-code/alias updates must not replace them.
    pub fn set_original_url(&mut self, url: &str) {
        if !Self::is_page_url(url) {
            return;
        }
        self.extra_fields.insert(
            Self::ORIGINAL_URL_KEY.to_string(),
            serde_yaml::Value::String(url.to_string()),
        );
    }

    /// Link to show for this novel: the page it was registered from, falling
    /// back to `toc_url`.
    pub fn display_url(&self) -> &str {
        self.original_url().unwrap_or(&self.toc_url)
    }
}

fn deserialize_nilable_bool<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct NilableBoolVisitor;

    impl<'de> de::Visitor<'de> for NilableBoolVisitor {
        type Value = bool;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a boolean, a bool-like string/number, or null")
        }

        fn visit_bool<E>(self, value: bool) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            Ok(value)
        }

        fn visit_i64<E>(self, value: i64) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            Ok(value != 0)
        }

        fn visit_u64<E>(self, value: u64) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            Ok(value != 0)
        }

        fn visit_str<E>(self, value: &str) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            match value.trim().to_ascii_lowercase().as_str() {
                "" | "no" | "false" | "off" | "0" => Ok(false),
                "yes" | "true" | "on" | "1" => Ok(true),
                _ => Err(de::Error::invalid_value(de::Unexpected::Str(value), &self)),
            }
        }

        fn visit_none<E>(self) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            Ok(false)
        }

        fn visit_unit<E>(self) -> std::result::Result<bool, E>
        where
            E: de::Error,
        {
            Ok(false)
        }
    }

    deserializer.deserialize_any(NilableBoolVisitor)
}

#[cfg(test)]
mod tests {
    use super::NovelRecord;

    #[test]
    fn deserialize_blank_end_as_false() {
        let _global = crate::test_support::global_state_guard();
        let yaml = r#"---
id: 115
author: 風見鶏
title: 異世界に来たけど至って普通に喫茶店とかやってますが何か問題でも？
file_title: 6858 異世界に来たけど至って普通に喫茶店とかやってますが何か問題でも？
toc_url: http://www.mai-net.net/bbs/sst/sst.php?act=dump&cate=all&all=6858&n=0&count=1
sitename: Arcadia
novel_type: 1
end:
last_update: 2023-08-04 19:40:38.885197200 +09:00
new_arrivals_date: 2023-08-04 19:40:38.885199900 +09:00
use_subdirectory: false
general_firstup:
novelupdated_at: 2023-08-01 18:25:00.000000000 +09:00
general_lastup: 2023-08-01 18:25:00.000000000 +09:00
length: 123
suspend: false
is_narou: false
last_check_date:
tags: []
"#;
        let record: NovelRecord = serde_yaml::from_str(yaml).unwrap();
        assert!(!record.end);
    }

    #[test]
    fn database_parity_preserves_unknown_fields_during_round_trip() {
        let _global = crate::test_support::global_state_guard();
        let yaml = r#"---
id: 0
author: author
title: title
file_title: file title
toc_url: https://example.com/0/
sitename: Example
last_update: 2026-04-20 00:00:00.000000000 +09:00
custom_flag: true
custom_map:
  answer: 42
"#;
        let record: NovelRecord = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            record.extra_fields.get("custom_flag"),
            Some(&serde_yaml::Value::Bool(true))
        );
        let nested = record.extra_fields.get("custom_map").unwrap();
        assert_eq!(nested["answer"].as_i64(), Some(42));

        let dumped = serde_yaml::to_string(&record).unwrap();
        assert!(dumped.contains("custom_flag: true"));
        assert!(dumped.contains("answer: 42"));
    }

    #[test]
    fn raw_title_uses_compatible_flattened_field() {
        let _global = crate::test_support::global_state_guard();
        let yaml = r#"---
id: 0
author: author
title: 作品名
raw_title: 【書籍化】作品名
file_title: file title
toc_url: https://example.com/0/
sitename: Example
last_update: 2026-04-20 00:00:00.000000000 +09:00
"#;
        let mut record: NovelRecord = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(record.raw_title(), "【書籍化】作品名");

        record.set_raw_title("【発売中】作品名");
        let dumped = serde_yaml::to_string(&record).unwrap();
        assert!(dumped.contains("raw_title: 【発売中】作品名"));
    }

    #[test]
    fn original_url_does_not_turn_download_identifiers_into_links() {
        let mut record: NovelRecord = serde_yaml::from_str(r#"---
id: 42
author: author
title: title
file_title: file title
toc_url: https://example.com/api/novels/42
original_url: '42'
sitename: Example
last_update: 2026-04-20 00:00:00.000000000 +09:00
"#).unwrap();
        assert_eq!(record.display_url(), record.toc_url);

        record.extra_fields.remove(NovelRecord::ORIGINAL_URL_KEY);
        record.set_original_url("n0000aa");
        assert!(!record.extra_fields.contains_key(NovelRecord::ORIGINAL_URL_KEY));
        assert_eq!(record.display_url(), record.toc_url);

        let page_url = "HTTP://example.com/novels/42";
        record.set_original_url(page_url);
        record.set_original_url("42");
        assert_eq!(record.display_url(), page_url);
    }
}
