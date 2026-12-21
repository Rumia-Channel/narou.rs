//! Native-only record <-> SQLite row codec.
//!
//! Worker D1 keeps its column-name based codec in `crate::db::novel_codec`.
//! Native SQLite has a fixed positional SELECT and a fixed UPSERT column
//! order, so this module decodes rows directly from `rusqlite::Row` and binds
//! record fields by reference. No intermediate `NovelBind` vectors,
//! `BTreeMap` column maps or per-upsert SQL parsing are involved.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rusqlite::types::Value;
use rusqlite::{params, Row};
use serde::ser::SerializeMap;

use crate::db::novel_codec::{self, fold, format_time, NovelBind, MAX_EXTRA_FIELDS_BYTES};
use crate::db::NovelRecord;
use crate::error::{NarouError, Result};

fn text_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<String> {
    row.get(index).map_err(|error| NarouError::Platform(format!("sqlite column {name}: {error}")))
}

fn opt_text_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<Option<String>> {
    row.get(index).map_err(|error| NarouError::Platform(format!("sqlite column {name}: {error}")))
}

fn int_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<i64> {
    row.get(index).map_err(|error| NarouError::Platform(format!("sqlite column {name}: {error}")))
}

fn opt_int_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<Option<i64>> {
    row.get(index).map_err(|error| NarouError::Platform(format!("sqlite column {name}: {error}")))
}

fn flag_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<bool> {
    Ok(int_at(row, index, name)? != 0)
}

fn time_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<DateTime<Utc>> {
    novel_codec::parse_time(text_at(row, index, name)?)
}

fn opt_time_at(row: &Row<'_>, index: usize, name: &'static str) -> Result<Option<DateTime<Utc>>> {
    novel_codec::parse_optional_time(opt_text_at(row, index, name)?)
}

/// Decode one fixed-order `NOVEL_SELECT_SQL` row straight into `NovelRecord`.
/// Column positions are pinned by `NOVEL_SELECT_SQL` and native tests.
pub(crate) fn record_from_row(row: &Row<'_>) -> Result<NovelRecord> {
    // Column 2 is `author_fold`, which the record does not carry: skip it.
    let tags_json = text_at(row, 16, "tags_json")?;
    let tags: Vec<String> = serde_json::from_str(&tags_json)
        .map_err(|error| NarouError::Platform(format!("invalid tags JSON: {error}")))?;
    let mut extra_fields = novel_codec::parse_extra_fields(&text_at(row, 25, "extra_fields_yaml")?)?;
    if let Some(tag) = opt_text_at(row, 28, "attribute_tag")? {
        extra_fields.insert("attribute_tag".to_string(), serde_yaml::Value::String(tag));
    }
    Ok(NovelRecord {
        id: int_at(row, 0, "id")?,
        author: text_at(row, 1, "author")?,
        title: text_at(row, 3, "title")?,
        file_title: text_at(row, 4, "file_title")?,
        toc_url: text_at(row, 5, "toc_url")?,
        sitename: text_at(row, 6, "sitename")?,
        novel_type: u8::try_from(int_at(row, 7, "novel_type")?).unwrap_or_default(),
        end: flag_at(row, 8, "end")?,
        last_update: time_at(row, 9, "last_update")?,
        new_arrivals_date: opt_time_at(row, 10, "new_arrivals_date")?,
        use_subdirectory: flag_at(row, 11, "use_subdirectory")?,
        general_firstup: opt_time_at(row, 12, "general_firstup")?,
        novelupdated_at: opt_time_at(row, 13, "novelupdated_at")?,
        general_lastup: opt_time_at(row, 14, "general_lastup")?,
        last_mail_date: opt_time_at(row, 15, "last_mail_date")?,
        tags,
        ncode: opt_text_at(row, 17, "ncode")?,
        domain: opt_text_at(row, 18, "domain")?,
        general_all_no: opt_int_at(row, 19, "general_all_no")?,
        length: opt_int_at(row, 20, "length")?,
        suspend: flag_at(row, 21, "suspend")?,
        is_narou: flag_at(row, 22, "is_narou")?,
        last_check_date: opt_time_at(row, 23, "last_check_date")?,
        convert_failure: flag_at(row, 24, "convert_failure")?,
        requires_login: flag_at(row, 26, "requires_login")?,
        login_session: opt_text_at(row, 27, "login_session")?,
        extra_fields,
    })
}

/// Convert one filter bind (`crate::db::novel_query`) to a `rusqlite::types::Value`.
pub(crate) fn query_bind(bind: NovelBind) -> Value {
    match bind {
        NovelBind::Text(text) => Value::Text(text),
        NovelBind::Int(int) => Value::Integer(int),
        NovelBind::Null => Value::Null,
    }
}

struct NativeExtraFields<'a>(&'a BTreeMap<String, serde_yaml::Value>);

impl serde::Serialize for NativeExtraFields<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut mapping = serializer.serialize_map(Some(
            self.0.len() - usize::from(self.0.contains_key("attribute_tag")),
        ))?;
        for (key, value) in self.0 {
            if key != "attribute_tag" {
                mapping.serialize_entry(key, value)?;
            }
        }
        mapping.end()
    }
}

/// Borrowed, pre-folded values for one `NOVEL_UPSERT_SQL` execution.
///
/// The SQL still writes native sentinel values (`""` / `-1`) for NULLIF
/// columns and `""` for an absent `login_session`, exactly like the shared
/// codec did, so stored rows are byte-for-byte identical.
pub(crate) struct UpsertParams<'a> {
    id: i64,
    record: &'a NovelRecord,
    author_fold: String,
    title_fold: String,
    toc_url_fold: String,
    sitename_fold: String,
    last_update: String,
    new_arrivals_date: String,
    general_firstup: String,
    novelupdated_at: String,
    general_lastup: String,
    last_mail_date: String,
    tags_json: String,
    tags_fold: String,
    tags_sort: String,
    ncode_fold: String,
    domain_fold: String,
    last_check_date: String,
    extra_fields_yaml: String,
    extra_fields_bytes: i64,
}

impl<'a> UpsertParams<'a> {
    pub(crate) fn new(id: i64, record: &'a NovelRecord, tags: &'a [String]) -> Result<Self> {
        let tags_json = serde_json::to_string(tags)
            .map_err(|error| NarouError::Platform(format!("cannot serialize tags: {error}")))?;
        let mut tags_fold = String::new();
        let mut tags_sort = String::new();
        for (index, tag) in tags.iter().enumerate() {
            let folded = fold(tag);
            if index > 0 {
                tags_fold.push('\n');
                tags_sort.push('\u{1f}');
            }
            tags_fold.push_str(&folded);
            tags_sort.push_str(&folded);
        }
        let extra_fields_yaml = serde_yaml::to_string(&NativeExtraFields(&record.extra_fields))
            .map_err(|error| NarouError::Platform(format!("cannot serialize extra fields: {error}")))?;
        let extra_fields_bytes = extra_fields_yaml.len() as i64;
        if extra_fields_bytes as usize > MAX_EXTRA_FIELDS_BYTES {
            return Err(NarouError::Platform("extra fields payload exceeds limit".to_string()));
        }
        Ok(Self {
            id,
            record,
            author_fold: fold(&record.author),
            title_fold: fold(&record.title),
            toc_url_fold: fold(&record.toc_url),
            sitename_fold: fold(&record.sitename),
            last_update: format_time(Some(record.last_update)).unwrap_or_default(),
            new_arrivals_date: format_time(record.new_arrivals_date).unwrap_or_default(),
            general_firstup: format_time(record.general_firstup).unwrap_or_default(),
            novelupdated_at: format_time(record.novelupdated_at).unwrap_or_default(),
            general_lastup: format_time(record.general_lastup).unwrap_or_default(),
            last_mail_date: format_time(record.last_mail_date).unwrap_or_default(),
            tags_json,
            tags_fold,
            tags_sort,
            ncode_fold: record.ncode.as_deref().map(fold).unwrap_or_default(),
            domain_fold: record.domain.as_deref().map(fold).unwrap_or_default(),
            last_check_date: format_time(record.last_check_date).unwrap_or_default(),
            extra_fields_yaml,
            extra_fields_bytes,
        })
    }

    /// Execute `NOVEL_UPSERT_SQL` on a prepared statement. Parameter order
    /// mirrors `src/db/sql/upsert.sql` exactly; a native test compares all
    /// stored columns against the shared codec encoder.
    pub(crate) fn execute(&self, statement: &mut rusqlite::Statement<'_>) -> Result<usize> {
        let record = self.record;
        statement
            .execute(params![
                self.id,
                record.author,
                self.author_fold,
                record.title,
                self.title_fold,
                record.file_title,
                record.toc_url,
                self.toc_url_fold,
                record.sitename,
                self.sitename_fold,
                i64::from(record.novel_type),
                record.end as i64,
                self.last_update,
                self.new_arrivals_date,
                record.use_subdirectory as i64,
                self.general_firstup,
                self.novelupdated_at,
                self.general_lastup,
                self.last_mail_date,
                self.tags_json,
                self.tags_fold,
                self.tags_sort,
                record.ncode.as_deref().unwrap_or(""),
                self.ncode_fold,
                record.domain.as_deref().unwrap_or(""),
                self.domain_fold,
                record.general_all_no.unwrap_or(-1),
                record.length.unwrap_or(-1),
                record.suspend as i64,
                record.is_narou as i64,
                self.last_check_date,
                record.convert_failure as i64,
                self.extra_fields_yaml,
                self.extra_fields_bytes,
                record.requires_login as i64,
                record.login_session.as_deref().unwrap_or(""),
                record.attribute_tag(),
            ])
            .map_err(super::sqlite_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::novel_codec::{self, NovelBind, NOVEL_SELECT_COLUMNS, NOVEL_SELECT_SQL, NOVEL_UPSERT_SQL};
    use chrono::TimeZone;

    fn sample_full() -> NovelRecord {
        let mut extra_fields = BTreeMap::new();
        extra_fields.insert("rating".to_string(), serde_yaml::Value::Number(serde_yaml::Number::from(5_i64)));
        extra_fields.insert("memo".to_string(), serde_yaml::Value::String("日本語メモ".to_string()));
        extra_fields.insert("attribute_tag".to_string(), serde_yaml::Value::String("漫画".to_string()));
        NovelRecord {
            id: 7,
            author: "Author".to_string(),
            title: "Title".to_string(),
            file_title: "file_title".to_string(),
            toc_url: "https://example.test/7/".to_string(),
            sitename: "site".to_string(),
            novel_type: 1,
            end: true,
            last_update: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
            new_arrivals_date: Some(Utc.with_ymd_and_hms(2026, 2, 3, 4, 5, 6).unwrap()),
            use_subdirectory: true,
            general_firstup: Some(Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap()),
            novelupdated_at: Some(Utc.with_ymd_and_hms(2026, 1, 1, 1, 1, 1).unwrap()),
            general_lastup: Some(Utc.with_ymd_and_hms(2026, 1, 2, 2, 2, 2).unwrap()),
            last_mail_date: Some(Utc.with_ymd_and_hms(2026, 1, 3, 3, 3, 3).unwrap()),
            tags: vec!["Alpha".to_string(), "beta".to_string(), "Alpha".to_string()],
            ncode: Some("N1234AB".to_string()),
            domain: Some("example.test".to_string()),
            general_all_no: Some(12),
            length: Some(3456),
            suspend: false,
            is_narou: true,
            last_check_date: Some(Utc.with_ymd_and_hms(2026, 1, 4, 4, 4, 4).unwrap()),
            convert_failure: false,
            requires_login: true,
            login_session: Some("session-id".to_string()),
            extra_fields,
        }
    }

    fn sample_minimal() -> NovelRecord {
        NovelRecord {
            id: 1,
            author: "".to_string(),
            title: "".to_string(),
            file_title: "".to_string(),
            toc_url: "".to_string(),
            sitename: "".to_string(),
            novel_type: 3,
            end: false,
            last_update: Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: Vec::new(),
            ncode: None,
            domain: None,
            general_all_no: None,
            length: None,
            suspend: true,
            is_narou: false,
            last_check_date: None,
            convert_failure: true,
            requires_login: false,
            login_session: None,
            extra_fields: BTreeMap::new(),
        }
    }

    fn sample_zeroes() -> NovelRecord {
        let mut record = sample_minimal();
        record.id = 42;
        record.ncode = Some("".to_string());
        record.domain = Some("".to_string());
        record.general_all_no = Some(0);
        record.length = Some(0);
        record.login_session = Some(String::new());
        record.tags = vec!["終了".to_string(), "お気に入り".to_string(), "終了".to_string()];
        record
    }

    fn decode_shared_reference(row: &Row<'_>) -> Result<NovelRecord> {
        let mut columns = Vec::with_capacity(NOVEL_SELECT_COLUMNS.len());
        for (index, name) in NOVEL_SELECT_COLUMNS.iter().enumerate() {
            let value: rusqlite::types::Value = row
                .get(index)
                .map_err(|error| NarouError::Platform(format!("sqlite column {name}: {error}")))?;
            let bind = match value {
                rusqlite::types::Value::Null => NovelBind::Null,
                rusqlite::types::Value::Integer(value) => NovelBind::Int(value),
                rusqlite::types::Value::Text(value) => NovelBind::Text(value),
                rusqlite::types::Value::Real(value) => {
                    return Err(NarouError::Platform(format!("sqlite novels.{name} is a real: {value}")));
                }
                rusqlite::types::Value::Blob(_) => {
                    return Err(NarouError::Platform(format!("sqlite novels.{name} is a blob")));
                }
            };
            columns.push((*name, bind));
        }
        novel_codec::record_from_columns(columns, novel_codec::parse_extra_fields)
    }

    fn shared_params(record: &NovelRecord) -> Vec<rusqlite::types::Value> {
        let binds = novel_codec::novel_binds(record).unwrap();
        novel_codec::check_extra_fields_limit(&binds, MAX_EXTRA_FIELDS_BYTES).unwrap();
        novel_codec::ordered_binds(NOVEL_UPSERT_SQL, &binds)
            .unwrap()
            .into_iter()
            .map(|(name, bind)| match bind {
                NovelBind::Text(text) => rusqlite::types::Value::Text(text.clone()),
                NovelBind::Int(int) => rusqlite::types::Value::Integer(*int),
                NovelBind::Null if name == "login_session" => rusqlite::types::Value::Text(String::new()),
                NovelBind::Null => rusqlite::types::Value::Null,
            })
            .collect()
    }

    #[test]
    fn native_decode_matches_shared_codec_and_roundtrips() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let conn = conn.lock();
        for record in [sample_full(), sample_minimal(), sample_zeroes()] {
            crate::native::sqlite::repository::upsert_record_conn(&conn, &record).unwrap();
            let mut statement = conn.prepare(&format!("{NOVEL_SELECT_SQL} WHERE n.id = ?")).unwrap();
            let mut rows = statement.query([record.id]).unwrap();
            let row = rows.next().unwrap().expect("inserted row");
            let native = record_from_row(row).unwrap();
            let shared = decode_shared_reference(row).unwrap();
            assert_eq!(native, shared, "native decoder drifted for id {}", record.id);
            assert_eq!(native.author, record.author);
            assert_eq!(native.title, record.title);
            assert_eq!(native.tags, {
                let mut expected = record.tags.clone();
                novel_codec::dedup_tags(&mut expected);
                expected
            });
            assert_eq!(native.novel_type, record.novel_type);
            assert_eq!(native.extra_fields, record.extra_fields);
            assert_eq!(native.login_session, Some(record.login_session.clone().unwrap_or_default()));
        }
    }

    #[test]
    fn native_upsert_binds_produce_identical_novels_rows_to_shared_codec() {
        for record in [sample_full(), sample_minimal(), sample_zeroes()] {
            let native = crate::native::sqlite::open_in_memory().unwrap();
            let shared = crate::native::sqlite::open_in_memory().unwrap();
            crate::native::sqlite::repository::upsert_record_conn(&native.lock(), &record).unwrap();
            {
                let mut normalized = record.clone();
                novel_codec::dedup_tags(&mut normalized.tags);
                let params = shared_params(&normalized);
                shared.lock().execute(NOVEL_UPSERT_SQL, rusqlite::params_from_iter(params.iter())).unwrap();
                crate::native::sqlite::repository::refresh_status_sort(&shared.lock(), record.id).unwrap();
            }
            let native_row: Vec<rusqlite::types::Value> = native
                .lock()
                .query_row("SELECT * FROM novels WHERE id = ?", [record.id], |row| {
                    (0..row.as_ref().column_count()).map(|index| row.get(index)).collect()
                })
                .unwrap();
            let shared_row: Vec<rusqlite::types::Value> = shared
                .lock()
                .query_row("SELECT * FROM novels WHERE id = ?", [record.id], |row| {
                    (0..row.as_ref().column_count()).map(|index| row.get(index)).collect()
                })
                .unwrap();
            assert_eq!(native_row, shared_row, "stored columns drifted for id {}", record.id);
        }
    }

    #[test]
    fn native_upsert_rejects_oversized_extra_fields() {
        let mut record = sample_minimal();
        record.extra_fields.insert("payload".to_string(), serde_yaml::Value::String("x".repeat(MAX_EXTRA_FIELDS_BYTES + 1)));
        let error = match UpsertParams::new(record.id, &record, &record.tags) {
            Ok(_) => panic!("oversized extra fields must be rejected"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("extra fields payload exceeds limit"), "unexpected: {error}");
    }

    #[test]
    fn native_decode_clamps_out_of_range_novel_type_like_shared_codec() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let conn = conn.lock();
        crate::native::sqlite::repository::upsert_record_conn(&conn, &sample_minimal()).unwrap();
        conn.execute("UPDATE novels SET novel_type = 300 WHERE id = 1", []).unwrap();
        let mut statement = conn.prepare(&format!("{NOVEL_SELECT_SQL} WHERE n.id = 1")).unwrap();
        let mut rows = statement.query([]).unwrap();
        let row = rows.next().unwrap().unwrap();
        let native = record_from_row(row).unwrap();
        let shared = decode_shared_reference(row).unwrap();
        assert_eq!(native.novel_type, 0);
        assert_eq!(native, shared);
    }
}
