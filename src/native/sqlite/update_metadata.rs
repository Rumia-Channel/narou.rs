//! Column-limited metadata projections for the update command.
//!
//! The update child only needs a few columns at a time. These helpers avoid
//! decoding full `NovelRecord` rows (including large unknown YAML fields) when
//! finding title-repair candidates, partitioning API targets, sorting IDs, or
//! grouping domains.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, Row};

use crate::db::NovelRecord;
use crate::db::novel_codec;
use crate::error::{NarouError, Result};
use crate::native::novel_repository::UpdateMetadataRow;

use super::sqlite_error;

fn text_at(row: &Row<'_>, index: usize) -> Result<String> {
    row.get(index).map_err(sqlite_error)
}

fn opt_text_at(row: &Row<'_>, index: usize) -> Result<Option<String>> {
    row.get(index).map_err(sqlite_error)
}

fn int_at(row: &Row<'_>, index: usize) -> Result<i64> {
    row.get(index).map_err(sqlite_error)
}

fn opt_int_at(row: &Row<'_>, index: usize) -> Result<Option<i64>> {
    row.get(index).map_err(sqlite_error)
}

fn flag_at(row: &Row<'_>, index: usize) -> Result<bool> {
    Ok(int_at(row, index)? != 0)
}

fn time_at(row: &Row<'_>, index: usize) -> Result<DateTime<Utc>> {
    novel_codec::parse_time(text_at(row, index)?)
}

fn opt_time_at(row: &Row<'_>, index: usize) -> Result<Option<DateTime<Utc>>> {
    novel_codec::parse_optional_time(opt_text_at(row, index)?)
}

fn tags_at(row: &Row<'_>, index: usize) -> Result<Vec<String>> {
    serde_json::from_str(&text_at(row, index)?)
        .map_err(|error| NarouError::Platform(format!("invalid tags JSON: {error}")))
}

/// IDs whose stored title or author is empty, in ascending ID order.
pub(crate) fn empty_title_or_author_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut statement = conn
        .prepare_cached("SELECT id FROM novels WHERE title = '' OR author = '' ORDER BY id")
        .map_err(sqlite_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(sqlite_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sqlite_error)
}

/// Stream the compact metadata needed by API grouping one row at a time.
pub(crate) fn visit_update_metadata_rows(
    conn: &Connection,
    visit: &mut dyn FnMut(UpdateMetadataRow) -> Result<()>,
) -> Result<()> {
    let mut statement = conn
        .prepare_cached("SELECT id, toc_url, ncode, title, author, domain, extra_fields_yaml FROM novels ORDER BY id")
        .map_err(sqlite_error)?;
    let mut rows = statement.query([]).map_err(sqlite_error)?;
    while let Some(row) = rows.next().map_err(sqlite_error)? {
        let extra_yaml = text_at(row, 6)?;
        let extra = novel_codec::parse_extra_fields(&extra_yaml)?;
        let original_url = extra
            .get(NovelRecord::ORIGINAL_URL_KEY)
            .and_then(serde_yaml::Value::as_str)
            .map(str::to_owned);
        visit(UpdateMetadataRow {
            id: int_at(row, 0)?,
            toc_url: text_at(row, 1)?,
            ncode: opt_text_at(row, 2)?,
            title: text_at(row, 3)?,
            author: text_at(row, 4)?,
            domain: opt_text_at(row, 5)?,
            original_url,
        })?;
    }
    Ok(())
}

/// Load only the columns consumed by `compare_records_by_key` for `key`.
pub(crate) fn sort_metadata_by_ids(
    conn: &Connection,
    ids: &[i64],
    key: &str,
) -> Result<HashMap<i64, NovelRecord>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json =
        serde_json::to_string(ids).map_err(|error| NarouError::Platform(error.to_string()))?;
    let sql = sort_projection_sql(key);
    let mut statement = conn.prepare_cached(sql).map_err(sqlite_error)?;
    let mut rows = statement.query([ids_json.as_str()]).map_err(sqlite_error)?;
    let mut records = HashMap::new();
    while let Some(row) = rows.next().map_err(sqlite_error)? {
        let record = decode_sort_projection(row, key)?;
        records.insert(record.id, record);
    }
    Ok(records)
}

fn sort_projection_sql(key: &str) -> &'static str {
    match key {
        "title" => {
            "SELECT id, title FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "author" => {
            "SELECT id, author FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "last_update" => {
            "SELECT id, last_update FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "general_lastup" => {
            "SELECT id, general_lastup FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "sitename" => {
            "SELECT id, sitename FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "novel_type" => {
            "SELECT id, novel_type FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "length" => {
            "SELECT id, length FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "last_check_date" => {
            "SELECT id, last_check_date FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "tags" => {
            "SELECT id, tags_json FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "general_all_no" => {
            "SELECT id, general_all_no FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "status" => {
            "SELECT id, end, suspend, tags_json FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "toc_url" => {
            "SELECT id, toc_url FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "new_arrivals_date" => {
            "SELECT id, new_arrivals_date FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        "average_length" => {
            "SELECT id, length, general_all_no FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"
        }
        _ => "SELECT id FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))",
    }
}

fn decode_sort_projection(row: &Row<'_>, key: &str) -> Result<NovelRecord> {
    let id = int_at(row, 0)?;
    let mut record = NovelRecord {
        id,
        author: String::new(),
        title: String::new(),
        file_title: String::new(),
        toc_url: String::new(),
        sitename: String::new(),
        novel_type: 0,
        end: false,
        last_update: DateTime::<Utc>::from_timestamp(0, 0).expect("Unix epoch"),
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
        suspend: false,
        is_narou: false,
        last_check_date: None,
        convert_failure: false,
        requires_login: false,
        login_session: None,
        extra_fields: BTreeMap::new(),
    };
    match key {
        "title" => record.title = text_at(row, 1)?,
        "author" => record.author = text_at(row, 1)?,
        "last_update" => record.last_update = time_at(row, 1)?,
        "general_lastup" => record.general_lastup = opt_time_at(row, 1)?,
        "sitename" => record.sitename = text_at(row, 1)?,
        "novel_type" => record.novel_type = u8::try_from(int_at(row, 1)?).unwrap_or_default(),
        "length" => record.length = opt_int_at(row, 1)?,
        "last_check_date" => record.last_check_date = opt_time_at(row, 1)?,
        "tags" => record.tags = tags_at(row, 1)?,
        "general_all_no" => record.general_all_no = opt_int_at(row, 1)?,
        "status" => {
            record.end = flag_at(row, 1)?;
            record.suspend = flag_at(row, 2)?;
            record.tags = tags_at(row, 3)?;
        }
        "toc_url" => record.toc_url = text_at(row, 1)?,
        "new_arrivals_date" => record.new_arrivals_date = opt_time_at(row, 1)?,
        "average_length" => {
            record.length = opt_int_at(row, 1)?;
            record.general_all_no = opt_int_at(row, 2)?;
        }
        _ => {}
    }
    Ok(record)
}

/// Non-empty stored domains for the requested IDs.
pub(crate) fn domains_by_ids(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json =
        serde_json::to_string(ids).map_err(|error| NarouError::Platform(error.to_string()))?;
    let mut statement = conn
        .prepare_cached("SELECT id, domain FROM novels WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1)) AND domain IS NOT NULL AND domain <> ''")
        .map_err(sqlite_error)?;
    let mut rows = statement.query([ids_json.as_str()]).map_err(sqlite_error)?;
    let mut domains = HashMap::new();
    while let Some(row) = rows.next().map_err(sqlite_error)? {
        domains.insert(int_at(row, 0)?, text_at(row, 1)?);
    }
    Ok(domains)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SORT_KEYS;
    use crate::db::sort::compare_records_by_key;
    use chrono::TimeZone;

    fn record(id: i64) -> NovelRecord {
        NovelRecord {
            id,
            author: String::new(),
            title: String::new(),
            file_title: String::new(),
            toc_url: format!("https://example.com/{id}/"),
            sitename: String::new(),
            novel_type: 0,
            end: false,
            last_update: Utc.timestamp_opt(1_700_000_000 + id * 17, 0).unwrap(),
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
            suspend: false,
            is_narou: false,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: BTreeMap::new(),
        }
    }

    fn insert(conn: &Connection, record: &NovelRecord) {
        super::super::upsert_record_conn(conn, record).unwrap();
    }

    #[test]
    fn empty_title_or_author_ids_returns_only_sorted_candidates() {
        let conn = super::super::open_in_memory().unwrap();
        let conn = conn.lock();
        for id in 1..=6 {
            let mut value = record(id);
            value.title = format!("title-{id}");
            value.author = format!("author-{id}");
            if matches!(id, 1 | 4) {
                value.title.clear();
            }
            if matches!(id, 2 | 4) {
                value.author.clear();
            }
            if id == 5 {
                value.title = " ".into();
            }
            insert(&conn, &value);
        }
        assert_eq!(empty_title_or_author_ids(&conn).unwrap(), vec![1, 2, 4]);
    }

    #[test]
    fn projections_match_full_records_for_every_sort_key() {
        let conn = super::super::open_in_memory().unwrap();
        let conn = conn.lock();
        for id in 1..=6 {
            let mut value = record(id);
            value.title = format!("Title-{}", 7 - id);
            value.author = format!("Author-{}", id % 3);
            value.sitename = format!("Site-{}", id % 2);
            value.novel_type = (id % 3) as u8;
            value.length = (id % 2 == 0).then_some(id * 100);
            value.general_all_no = (id != 4).then_some(id % 4);
            value.general_lastup =
                (id % 2 == 1).then(|| Utc.timestamp_opt(1_700_100_000 + id * 31, 0).unwrap());
            value.last_check_date =
                (id % 2 == 0).then(|| Utc.timestamp_opt(1_700_200_000 + id * 13, 0).unwrap());
            value.new_arrivals_date =
                (id != 2).then(|| Utc.timestamp_opt(1_700_300_000 + (7 - id) * 19, 0).unwrap());
            value.toc_url = format!("https://example.com/{}/", 8 - id);
            value.end = id % 2 == 0;
            value.suspend = id == 3 || id == 5;
            value.tags = if id == 4 {
                vec!["404".into()]
            } else if id == 6 {
                vec!["end".into(), "Beta".into()]
            } else {
                vec![format!("tag-{}", id % 3), "Alpha".into()]
            };
            value.extra_fields.insert(
                "large_unknown".into(),
                serde_yaml::Value::String("x".repeat(2048)),
            );
            insert(&conn, &value);
        }
        let all = crate::native::sqlite::bulk::load_all_records(&conn).unwrap();
        let ids: Vec<i64> = vec![1, 2, 3, 4, 5, 6, 99];
        let present: Vec<i64> = vec![1, 2, 3, 4, 5, 6];
        for key in SORT_KEYS
            .iter()
            .copied()
            .chain(std::iter::once("new_arrivals_date"))
        {
            let projected = sort_metadata_by_ids(&conn, &ids, key).unwrap();
            assert_eq!(projected.len(), present.len(), "key={key}");
            assert!(!projected.contains_key(&99), "missing id must stay absent");
            for a in &present {
                for b in &present {
                    assert_eq!(
                        compare_records_by_key(&projected[a], &projected[b], key),
                        compare_records_by_key(&all[a], &all[b], key),
                        "key={key}, pair={a},{b}",
                    );
                }
            }
        }
    }

    #[test]
    fn metadata_rows_stream_in_id_order_and_preserve_display_fields() {
        let conn = super::super::open_in_memory().unwrap();
        let conn = conn.lock();
        for id in [3, 1, 2] {
            let mut value = record(id);
            value.title = format!("title-{id}");
            value.author = format!("author-{id}");
            value.ncode = (id != 2).then(|| format!("n000{id}aa"));
            value.domain = (id != 1).then(|| format!("domain-{id}.example"));
            if id == 1 {
                value.set_original_url("https://example.com/artworks/123");
            }
            if id == 2 {
                value.set_original_url("not a page url");
            }
            value.extra_fields.insert(
                "large_unknown".into(),
                serde_yaml::Value::String("x".repeat(4096)),
            );
            insert(&conn, &value);
        }
        let all = crate::native::sqlite::bulk::load_all_records(&conn).unwrap();
        let mut rows = Vec::new();
        visit_update_metadata_rows(&conn, &mut |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        for row in &rows {
            let full = &all[&row.id];
            assert_eq!(row.toc_url, full.toc_url);
            assert_eq!(row.ncode, full.ncode);
            assert_eq!(row.title, full.title);
            assert_eq!(row.author, full.author);
            assert_eq!(row.domain, full.domain);
            assert_eq!(row.display_url(), full.display_url());
        }
    }

    #[test]
    fn domains_by_ids_returns_only_requested_non_empty_domains() {
        let conn = super::super::open_in_memory().unwrap();
        let conn = conn.lock();
        for (id, domain) in [
            (1, Some("first.example")),
            (2, Some("")),
            (3, None),
            (4, Some("second.example")),
        ] {
            let mut value = record(id);
            value.title = format!("title-{id}");
            value.author = format!("author-{id}");
            value.domain = domain.map(str::to_owned);
            insert(&conn, &value);
        }
        let domains = domains_by_ids(&conn, &[1, 2, 3, 4, 99]).unwrap();
        assert_eq!(domains.len(), 2);
        assert_eq!(domains.get(&1).map(String::as_str), Some("first.example"));
        assert_eq!(domains.get(&4).map(String::as_str), Some("second.example"));
    }
}
