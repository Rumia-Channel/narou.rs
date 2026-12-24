//! rusqlite-backed [`NovelRepository`] and freeze stores.
//!
//! Native SQLite owns its fast paths here: fixed point-query SQL, cached
//! prepared statements, direct row decoding and borrowed UPSERT binds. The
//! worker D1 adapter keeps its own column-name codec and query conversion;
//! dynamic filters still share the semantics builder in `db::novel_query`.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{params_from_iter, Connection, Row};

use crate::db::NovelRecord;
use crate::db::novel_codec::{dedup_tags, fold, NOVEL_SELECT_SQL, NOVEL_UPSERT_SQL};
use crate::db::novel_query::{self, SqlQuery};
use crate::error::{NarouError, Result};
use crate::native::sqlite::record_map::{query_bind, record_from_row, UpsertParams};
use crate::platform::{NovelFilter, NovelId, NovelMutation, NovelQuery, NovelRepository};

// Drive both primary-key probes from the selected namespaces, never from the
// binding table: legacy rows may not have a binding yet. SQL→FS handoffs retire
// SQL admission even when a stale/open gate row remains.
const UNAVAILABLE_METADATA_PREFIX_SQL: &str = "
    SELECT selected.value
    FROM json_each(?1) AS selected
    LEFT JOIN novel_access_gates AS gate ON gate.prefix = selected.value
    LEFT JOIN fs_gate_handoffs AS handoff ON handoff.prefix = selected.value
    WHERE gate.closed <> 0 OR handoff.prefix IS NOT NULL
    ORDER BY CAST(selected.key AS INTEGER)
    LIMIT 1";

/// Shared guarded connection. Every operation runs on a blocking thread; the
/// mutex serializes writers, matching the single-writer policy in the plan.
#[derive(Clone)]
pub struct SqliteNovelRepository {
    conn: Arc<Mutex<Connection>>,
    /// Native read-only WAL pool; `None` for in-memory/test repositories.
    readers: Option<Arc<super::ReadPool>>,
}

impl SqliteNovelRepository {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn, readers: None }
    }

    /// Attach the native read pool. Reads may use a WAL reader connection;
    /// writes always stay on the single writer connection.
    pub(crate) fn with_readers(mut self, readers: Option<Arc<super::ReadPool>>) -> Self {
        self.readers = readers;
        self
    }

    pub(crate) fn read_pool(&self) -> Option<Arc<super::ReadPool>> {
        self.readers.clone()
    }
}

static SELECT_BY_ID_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} WHERE n.id = ? LIMIT 1"));
static SELECT_BY_TOC_URL_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} WHERE n.toc_url_fold = ? ORDER BY n.id LIMIT 1"));
static SELECT_BY_TITLE_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} WHERE n.title_fold = ? ORDER BY n.id LIMIT 1"));
static SELECT_BY_NCODE_NATIVE_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!("{NOVEL_SELECT_SQL} WHERE n.ncode_fold = ? OR substr(rtrim(n.toc_url_fold, '/'), -(length(?) + 1)) = '/' || ? ORDER BY n.id LIMIT 1")
});
static SELECT_BY_IDS_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} WHERE n.id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))"));
static SELECT_BY_GATE_PREFIX_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} WHERE n.id IN (SELECT novel_id FROM novel_gate_bindings WHERE prefix=?1) ORDER BY n.id LIMIT 1"));
pub(crate) static SELECT_ALL_NATIVE_SQL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{NOVEL_SELECT_SQL} ORDER BY n.id"));
static REFRESH_STATUS_SORT_NATIVE_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!("UPDATE novels AS n SET status_sort = {} WHERE n.id = ?", novel_query::STATUS_SORT_EXPRESSION)
});

async fn blocking<T, F>(conn: Arc<Mutex<Connection>>, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce(&mut Connection) -> T + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut guard = conn.lock();
        f(&mut guard)
    })
    .await
    .expect("sqlite blocking task panicked")
}

fn column<T: rusqlite::types::FromSql>(row: &Row<'_>, index: usize) -> Result<T> {
    row.get(index)
        .map_err(|error| NarouError::Platform(format!("sqlite column {index}: {error}")))
}

impl SqliteNovelRepository {
    pub(crate) fn query_snapshot_sql(conn:&Connection,sql:&str,binds:&[rusqlite::types::Value])->Result<Vec<NovelRecord>>{
        let mut statement=conn.prepare_cached(sql).map_err(super::sqlite_error)?;let mut rows=statement.query(params_from_iter(binds.iter())).map_err(super::sqlite_error)?;let mut records=Vec::new();while let Some(row)=rows.next().map_err(super::sqlite_error)?{records.push(record_from_row(row)?);}Ok(records)
    }
    pub(crate) fn point_snapshot_conn(conn:&Connection,id:NovelId)->Result<Option<NovelRecord>>{
        let mut statement=conn.prepare_cached(&SELECT_BY_ID_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([id.0]).map_err(super::sqlite_error)?;rows.next().map_err(super::sqlite_error)?.map(record_from_row).transpose()
    }
    pub(crate) fn query_snapshot_conn(conn:&Connection,query:&NovelQuery)->Result<Vec<NovelRecord>>{let SqlQuery{sql,binds}=novel_query::query_sql(query,query_bind);Self::query_snapshot_sql(conn,&sql,&binds)}
    pub(crate) fn many_snapshot_conn(conn:&Connection,ids:&[NovelId])->Result<Vec<Option<NovelRecord>>>{
        if ids.is_empty(){return Ok(Vec::new());}let ids_json=serde_json::to_string(ids).map_err(|error|NarouError::Platform(error.to_string()))?;
        let mut statement=conn.prepare_cached(&SELECT_BY_IDS_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([ids_json.as_str()]).map_err(super::sqlite_error)?;let mut records=Vec::new();while let Some(row)=rows.next().map_err(super::sqlite_error)?{records.push(record_from_row(row)?);}
        Ok(crate::platform::repository::align_current_records(ids,records))
    }
    pub(crate) fn prefix_snapshot_conn(conn:&Connection,prefix:&crate::platform::ObjectKey)->Result<Option<NovelRecord>>{let mut statement=conn.prepare_cached(&SELECT_BY_GATE_PREFIX_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([prefix.as_ref()]).map_err(super::sqlite_error)?;rows.next().map_err(super::sqlite_error)?.map(record_from_row).transpose()}
    pub(crate) fn url_snapshot_conn(conn:&Connection,url:&str)->Result<Option<NovelRecord>>{let folded=crate::db::novel_codec::fold(url);let mut statement=conn.prepare_cached(&SELECT_BY_TOC_URL_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([folded.as_str()]).map_err(super::sqlite_error)?;rows.next().map_err(super::sqlite_error)?.map(record_from_row).transpose()}
    pub(crate) fn title_snapshot_conn(conn:&Connection,title:&str)->Result<Option<NovelRecord>>{let folded=fold(title);let mut statement=conn.prepare_cached(&SELECT_BY_TITLE_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([folded.as_str()]).map_err(super::sqlite_error)?;rows.next().map_err(super::sqlite_error)?.map(record_from_row).transpose()}
    pub(crate) fn ncode_snapshot_conn(conn:&Connection,ncode:&str)->Result<Option<NovelRecord>>{let folded=fold(ncode);let mut statement=conn.prepare_cached(&SELECT_BY_NCODE_NATIVE_SQL).map_err(super::sqlite_error)?;let mut rows=statement.query([folded.as_str();3]).map_err(super::sqlite_error)?;rows.next().map_err(super::sqlite_error)?.map(record_from_row).transpose()}
    pub(crate) fn count_snapshot_conn(conn:&Connection,filter:&NovelFilter)->Result<u64>{let SqlQuery{sql,binds}=novel_query::count_sql(filter,query_bind);let mut statement=conn.prepare_cached(&sql).map_err(super::sqlite_error)?;let count:i64=statement.query_row(params_from_iter(binds.iter()),|row|row.get(0)).map_err(super::sqlite_error)?;u64::try_from(count).map_err(|_|NarouError::Platform("negative record count".into()))}
    pub(crate) fn scan_snapshot_conn(conn:&Connection,filter:&NovelFilter,after:Option<NovelId>,limit:usize)->Result<Vec<NovelId>>{let SqlQuery{sql,binds}=novel_query::scan_ids_sql(filter,after,limit,query_bind);let mut statement=conn.prepare_cached(&sql).map_err(super::sqlite_error)?;statement.query_map(params_from_iter(binds.iter()),|row|row.get::<_,i64>(0).map(NovelId)).map_err(super::sqlite_error)?.collect::<std::result::Result<_,_>>().map_err(super::sqlite_error)}

    fn frozen_snapshot_conn(conn: &Connection) -> Result<HashSet<i64>> {
        let mut statement = conn.prepare_cached("SELECT novel_id FROM frozen_novels")
            .map_err(super::sqlite_error)?;
        statement.query_map([], |row| row.get::<_, i64>(0))
            .map_err(super::sqlite_error)?
            .collect::<rusqlite::Result<HashSet<_>>>()
            .map_err(super::sqlite_error)
    }

    pub(crate) fn check_metadata_prefixes_open(
        conn: &rusqlite::Connection,
        records: &[NovelRecord],
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let prefixes = records.iter().map(|record| {
            crate::platform::NovelObjectKeys::new(
                &record.sitename, &record.file_title, record.use_subdirectory,
            ).map(|keys| keys.prefix().as_ref().trim_end_matches('/').to_owned())
        }).collect::<Result<Vec<_>>>()?;
        let prefixes = serde_json::to_string(&prefixes)
            .map_err(|error| NarouError::Platform(error.to_string()))?;
        use rusqlite::OptionalExtension;
        let unavailable: Option<String> = conn.query_row(
            UNAVAILABLE_METADATA_PREFIX_SQL, [prefixes], |row| row.get(0),
        ).optional().map_err(super::sqlite_error)?;
        if let Some(prefix) = unavailable {
            return Err(crate::platform::access_fence::gate_closed_error(
                &crate::platform::ObjectPrefix::new(prefix)?,
            ));
        }
        Ok(())
    }

    /// The caller owns one read transaction for records, counts, freeze state
    /// and admission. No content is opened and no durable reader lease is needed:
    /// a concurrent close/publication/delete is either entirely before this
    /// snapshot (and rejected when closed), or entirely after its metadata view.
    pub(crate) fn metadata_page_snapshot_conn(
        transaction: &rusqlite::Transaction<'_>,
        query: &NovelQuery,
        frozen_ids: HashSet<i64>,
    ) -> Result<crate::platform::repository::NovelMetadataPage> {
        let records = Self::query_snapshot_conn(transaction, query)?;
        let unbounded = query.offset == 0 && query.limit == usize::MAX;
        let unrestricted = query.filter.is_unrestricted();
        let records_total = if unbounded && unrestricted {
            records.len() as u64
        } else {
            Self::count_snapshot_conn(transaction, &NovelFilter::all())?
        };
        let records_filtered = if unrestricted {
            records_total
        } else if unbounded {
            records.len() as u64
        } else {
            Self::count_snapshot_conn(transaction, &query.filter)?
        };
        Self::check_metadata_prefixes_open(transaction, &records)?;
        Ok(crate::platform::repository::NovelMetadataPage {
            records_total, records_filtered, records, frozen_ids,
        })
    }
    /// Raw connection handle for `bulk` persistence helpers.
    pub(crate) fn conn_handle(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    fn one(&self, sql: String, params: Vec<rusqlite::types::Value>) -> impl Future<Output = Result<Option<NovelRecord>>> + Send {
        let sql_clone = sql;
        blocking(self.conn.clone(), move |conn| {
            let mut statement = conn.prepare_cached(&sql_clone).map_err(super::sqlite_error)?;
            let mut rows = statement
                .query(params_from_iter(params.iter()))
                .map_err(super::sqlite_error)?;
            match rows.next().map_err(super::sqlite_error)? {
                Some(row) => record_from_row(row).map(Some),
                None => Ok(None),
            }
        })
    }

    fn many(&self, sql: String, params: Vec<rusqlite::types::Value>) -> impl Future<Output = Result<Vec<NovelRecord>>> + Send {
        let sql_clone = sql;
        blocking(self.conn.clone(), move |conn| {
            let mut statement = conn.prepare_cached(&sql_clone).map_err(super::sqlite_error)?;
            let mut rows = statement
                .query(params_from_iter(params.iter()))
                .map_err(super::sqlite_error)?;
            let mut records = Vec::new();
            while let Some(row) = rows.next().map_err(super::sqlite_error)? {
                records.push(record_from_row(row)?);
            }
            Ok(records)
        })
    }

}

// Snapshot persistence still visits all records, but unchanged rows must not
// rewrite the novel, tag indexes and derived status on every single-field edit.
static UPSERT_CHANGED_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let comparisons = crate::db::novel_codec::NOVEL_COLUMNS.iter()
        .filter(|column| **column != "id")
        .map(|column| format!("novels.{column} IS NOT excluded.{column}"))
        .collect::<Vec<_>>().join(" OR ");
    format!("{NOVEL_UPSERT_SQL} WHERE {comparisons}")
});

pub(crate) fn bind_existing_record_origin(conn:&Connection,id:i64)->Result<()>{
    use rusqlite::OptionalExtension;let old:Option<(String,String,bool)>=conn.prepare_cached("SELECT sitename,file_title,use_subdirectory FROM novels WHERE id=?").map_err(super::sqlite_error)?.query_row([id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional().map_err(super::sqlite_error)?;
    if let Some((site,title,subdirectory))=old{let keys=crate::platform::NovelObjectKeys::new(&site,&title,subdirectory)?;conn.prepare_cached("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES(?,?) ON CONFLICT(novel_id) DO UPDATE SET prefix=excluded.prefix WHERE novel_gate_bindings.prefix IS NOT excluded.prefix").map_err(super::sqlite_error)?.execute(rusqlite::params![id,keys.prefix().as_ref()]).map_err(super::sqlite_error)?;}Ok(())
}

pub(crate) fn upsert_record_conn(conn: &Connection, record: &NovelRecord) -> Result<()> {
    upsert_record_conn_with_id(conn, record.id, record)
}

pub(crate) fn upsert_record_conn_with_id(conn: &Connection, id: i64, record: &NovelRecord) -> Result<()> {
    let keys=crate::platform::NovelObjectKeys::new(&record.sitename,&record.file_title,record.use_subdirectory)?;
    conn.prepare_cached("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES (?,?) ON CONFLICT(novel_id) DO UPDATE SET prefix=excluded.prefix WHERE novel_gate_bindings.prefix IS NOT excluded.prefix").map_err(super::sqlite_error)?.execute(rusqlite::params![id,keys.prefix().as_ref()]).map_err(super::sqlite_error)?;
    // A re-registered novel can receive the same tag from multiple sources.
    // Normalize before encoding tags_json/tags_sort as well as novel_tags, so
    // the denormalized and indexed representations never disagree.
    let duplicate_tags = { let mut seen = HashSet::with_capacity(record.tags.len()); record.tags.iter().any(|tag| !seen.insert(tag.as_str())) };
    let normalized;
    let record = if duplicate_tags { normalized = { let mut cloned = record.clone(); dedup_tags(&mut cloned.tags); cloned }; &normalized } else { record };
    let params = UpsertParams::new(id, record, &record.tags)?;
    let changed = { let mut statement = conn.prepare_cached(&UPSERT_CHANGED_SQL).map_err(super::sqlite_error)?; params.execute(&mut statement)? };
    if changed != 0 {
        conn.prepare_cached(novel_query::DELETE_NOVEL_TAGS_SQL).map_err(super::sqlite_error)?
            .execute([id]).map_err(super::sqlite_error)?;
        let mut insert = conn.prepare_cached(novel_query::INSERT_NOVEL_TAG_SQL)
            .map_err(super::sqlite_error)?;
        for (position, tag) in record.tags.iter().enumerate() {
            insert.execute(rusqlite::params![id, position as i64, tag, fold(tag)])
                .map_err(super::sqlite_error)?;
        }
        refresh_status_sort(conn, id)?;
    }
    conn.prepare_cached(novel_query::BUMP_SEQUENCE_SQL).map_err(super::sqlite_error)?
        .execute(rusqlite::params![id.saturating_add(1), id.saturating_add(1)])
        .map_err(super::sqlite_error)?;
    conn.prepare_cached(novel_query::COMMIT_ID_RESERVATION_SQL).map_err(super::sqlite_error)?
        .execute([id]).map_err(super::sqlite_error)?;
    Ok(())
}

pub(crate) fn refresh_status_sort(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached(&REFRESH_STATUS_SORT_NATIVE_SQL).map_err(super::sqlite_error)?
        .execute([id])
        .map_err(super::sqlite_error)?;
    Ok(())
}

/// Project the freeze inventory (`app_state('inv','freeze')` / `freeze.yaml`)
/// onto the relational `frozen_novels` table.
///
/// The payload stays canonical — native reads freeze state through
/// `Inventory` (see `NativeFreezeStore`) — while the shared status *search*
/// expression (`crate::db::novel_query::STATUS_SEARCH_EXPRESSION`, also used
/// by the Worker D1 adapter where `frozen_novels` *is* the store) queries the
/// table. Without
/// this projection the table stayed empty and status filtering silently
/// disagreed with `narou list`.
///
/// `novels.status_sort` needs no refresh: the sort expression deliberately
/// covers only 完結 / 削除 / 中断, not 凍結.
///
/// IDs without a `novels` row are dropped: the table has a foreign key to
/// `novels`, and the payload may outlive a removed novel.
pub(crate) fn sync_frozen_novels(conn: &rusqlite::Transaction<'_>, frozen_ids: &[i64]) -> Result<()> {
    let mut current: Vec<i64> = Vec::new();
    {
        let mut statement = conn
            .prepare("SELECT novel_id FROM frozen_novels")
            .map_err(super::sqlite_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(super::sqlite_error)?;
        for row in rows {
            current.push(row.map_err(|error| NarouError::Platform(error.to_string()))?);
        }
    }

    let desired: HashSet<i64> = frozen_ids.iter().copied().collect();
    let current_set: HashSet<i64> = current.iter().copied().collect();
    if desired == current_set {
        return Ok(());
    }

    for id in current_set.difference(&desired) {
        conn.execute("DELETE FROM frozen_novels WHERE novel_id = ?", [id])
            .map_err(super::sqlite_error)?;
    }
    for id in desired.difference(&current_set) {
        conn.execute(
            "INSERT OR IGNORE INTO frozen_novels (novel_id)
             SELECT id FROM novels WHERE id = ?",
            [id],
        )
        .map_err(super::sqlite_error)?;
    }
    Ok(())
}

impl NovelRepository for SqliteNovelRepository {
    fn remove_closed<'a>(&'a self,prefix:&'a crate::platform::ObjectPrefix,owner:&'a str,epoch:u64,id:NovelId)->crate::platform::PlatformFuture<'a,Result<()>>{
        let prefix=prefix.clone();let owner=owner.to_owned();Box::pin(blocking(self.conn.clone(),move|conn|{
            if crate::platform::access_fence::parse_removal_owner(&owner)?.0!=id{return Err(NarouError::Platform("removal owner ID mismatch".into()));}let tx=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;super::object_store::require_transfer_epoch(&tx,&prefix,Some(&owner),epoch,true)?;
            if let Some(record)=Self::point_snapshot_conn(&tx,id)?{let keys=crate::platform::NovelObjectKeys::new(&record.sitename,&record.file_title,record.use_subdirectory)?;if keys.prefix().as_ref()!=prefix.as_ref().trim_end_matches('/'){return Err(NarouError::Platform("removal record identity changed".into()));}bind_existing_record_origin(&tx,id.0)?;tx.execute(novel_query::DELETE_NOVEL_SQL,[id.0]).map_err(super::sqlite_error)?;}
            tx.commit().map_err(super::sqlite_error)
        }))
    }
    fn get_current<'a>(&'a self,id:NovelId)->crate::platform::PlatformFuture<'a,Result<Option<NovelRecord>>>{Box::pin(blocking(self.conn.clone(),move|conn|Self::point_snapshot_conn(conn,id)))}
    fn get_many_current<'a>(&'a self,ids:&'a [NovelId])->crate::platform::PlatformFuture<'a,Result<Vec<Option<NovelRecord>>>>{let ids=ids.to_vec();Box::pin(blocking(self.conn.clone(),move|conn|Self::many_snapshot_conn(conn,&ids)))}
    fn query_current<'a>(&'a self,query:&'a NovelQuery)->crate::platform::PlatformFuture<'a,Result<Vec<NovelRecord>>>{self.query(query)}
    fn metadata_page_snapshot<'a>(
        &'a self,
        query: &'a NovelQuery,
    ) -> crate::platform::PlatformFuture<'a, Result<Option<crate::platform::repository::NovelMetadataPage>>> {
        let query = query.clone();
        Box::pin(blocking(self.conn.clone(), move |conn| {
            let transaction = conn.transaction().map_err(super::sqlite_error)?;
            let frozen_ids = Self::frozen_snapshot_conn(&transaction)?;
            let page = Self::metadata_page_snapshot_conn(&transaction, &query, frozen_ids)?;
            transaction.commit().map_err(super::sqlite_error)?;
            Ok(Some(page))
        }))
    }
    fn find_by_toc_url_current<'a>(&'a self,url:&'a str)->crate::platform::PlatformFuture<'a,Result<Option<NovelRecord>>>{self.find_by_toc_url(url)}
    fn find_by_storage_prefix_current<'a>(&'a self,prefix:&'a crate::platform::ObjectKey)->crate::platform::PlatformFuture<'a,Result<Option<NovelRecord>>>{let prefix=prefix.clone();Box::pin(blocking(self.conn.clone(),move|conn|Self::prefix_snapshot_conn(conn,&prefix)))}
    fn apply_batch_guarded_many<'a>(&'a self,fences:&'a [crate::platform::WriteFence],mutations:Vec<NovelMutation>)->crate::platform::PlatformFuture<'a,Result<()>>{
        let fences=fences.to_vec();Box::pin(blocking(self.conn.clone(),move|conn|{
            if fences.is_empty()&&!mutations.is_empty(){return Err(NarouError::Platform("record mutation has no writer fence".into()));}
            let invalidate=mutations.iter().any(|mutation|matches!(mutation,NovelMutation::Remove(_)));
            let tx=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;for fence in &fences{super::object_store::require_transfer_epoch(&tx,&fence.prefix,None,fence.epoch,false)?;}
            for mutation in &mutations{let id=match mutation{NovelMutation::Upsert(record)=>record.id,NovelMutation::Remove(id)=>id.0};use rusqlite::OptionalExtension;
                let previous:Option<(String,String,bool)>=tx.query_row("SELECT sitename,file_title,use_subdirectory FROM novels WHERE id=?",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional().map_err(super::sqlite_error)?;
                if let Some((site,title,subdirectory))=previous{let keys=crate::platform::NovelObjectKeys::new(&site,&title,subdirectory)?;if !fences.iter().any(|fence|keys.prefix().as_ref()==fence.prefix.as_ref().trim_end_matches('/')){return Err(NarouError::Platform("previous record origin outside captured fence".into()));}}
            }
            for mutation in mutations{match mutation{NovelMutation::Upsert(record)=>{let keys=crate::platform::NovelObjectKeys::new(&record.sitename,&record.file_title,record.use_subdirectory)?;if !fences.iter().any(|fence|keys.prefix().as_ref()==fence.prefix.as_ref().trim_end_matches('/')){return Err(NarouError::Platform("record outside captured fence".into()));}upsert_record_conn(&tx,&record)?;},NovelMutation::Remove(id)=>{
                use rusqlite::OptionalExtension;let prefix:Option<String>=tx.query_row("SELECT prefix FROM novel_gate_bindings WHERE novel_id=?",[id.0],|row|row.get(0)).optional().map_err(super::sqlite_error)?;if prefix.as_deref().is_some_and(|prefix|!fences.iter().any(|fence|prefix==fence.prefix.as_ref().trim_end_matches('/'))){return Err(NarouError::Platform("record outside captured fence".into()));}
                bind_existing_record_origin(&tx,id.0)?;
                tx.execute(novel_query::DELETE_NOVEL_SQL,[id.0]).map_err(super::sqlite_error)?;}}}
            if invalidate{for fence in &fences{tx.execute("UPDATE novel_access_gates SET epoch=CASE WHEN epoch<9223372036854775807 THEN epoch+1 ELSE abs(-9223372036854775808) END,updated_at=unixepoch() WHERE prefix=? AND epoch=? AND closed=0",rusqlite::params![fence.prefix.as_ref().trim_end_matches('/'),fence.epoch as i64]).map_err(super::sqlite_error)?;}}
            tx.commit().map_err(super::sqlite_error)
        }))
    }

    fn get<'a>(
        &'a self,
        id: NovelId,
    ) -> crate::platform::PlatformFuture<'a, Result<Option<NovelRecord>>> {
        Box::pin(self.one(SELECT_BY_ID_NATIVE_SQL.clone(), vec![rusqlite::types::Value::Integer(id.0)]))
    }

    fn find_by_toc_url<'a>(
        &'a self,
        url: &'a str,
    ) -> crate::platform::PlatformFuture<'a, Result<Option<NovelRecord>>> {
        Box::pin(self.one(
            SELECT_BY_TOC_URL_NATIVE_SQL.clone(),
            vec![rusqlite::types::Value::Text(fold(url))],
        ))
    }

    fn find_by_title<'a>(
        &'a self,
        title: &'a str,
    ) -> crate::platform::PlatformFuture<'a, Result<Option<NovelRecord>>> {
        Box::pin(self.one(
            SELECT_BY_TITLE_NATIVE_SQL.clone(),
            vec![rusqlite::types::Value::Text(fold(title))],
        ))
    }

    fn find_by_ncode<'a>(
        &'a self,
        ncode: &'a str,
    ) -> crate::platform::PlatformFuture<'a, Result<Option<NovelRecord>>> {
        let folded = fold(ncode);
        Box::pin(self.one(
            SELECT_BY_NCODE_NATIVE_SQL.clone(),
            vec![
                rusqlite::types::Value::Text(folded.clone()),
                rusqlite::types::Value::Text(folded.clone()),
                rusqlite::types::Value::Text(folded),
            ],
        ))
    }

    fn count<'a>(
        &'a self,
        filter: &'a NovelFilter,
    ) -> crate::platform::PlatformFuture<'a, Result<u64>> {
        let SqlQuery { sql, binds } = novel_query::count_sql(filter, query_bind);
        Box::pin(blocking(self.conn.clone(), move |conn| {
            let count: i64 = conn
                .prepare_cached(&sql).map_err(super::sqlite_error)?
                .query_row(params_from_iter(binds.iter()), |row| row.get(0))
                .map_err(super::sqlite_error)?;
            u64::try_from(count)
                .map_err(|_| NarouError::Platform("sqlite count was negative".to_string()))
        }))
    }

    fn query<'a>(
        &'a self,
        query: &'a NovelQuery,
    ) -> crate::platform::PlatformFuture<'a, Result<Vec<NovelRecord>>> {
        let SqlQuery { sql, binds } = novel_query::query_sql(query, query_bind);
        Box::pin(self.many(sql, binds))
    }

    fn scan_ids<'a>(
        &'a self,
        filter: &'a NovelFilter,
        after_id: Option<NovelId>,
        limit: usize,
    ) -> crate::platform::PlatformFuture<'a, Result<Vec<NovelId>>> {
        let SqlQuery { sql, binds } = novel_query::scan_ids_sql(filter, after_id, limit, query_bind);
        Box::pin(blocking(self.conn.clone(), move |conn| {
            let mut statement = conn.prepare(&sql).map_err(super::sqlite_error)?;
            let mut rows = statement
                .query(params_from_iter(binds.iter()))
                .map_err(super::sqlite_error)?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next().map_err(super::sqlite_error)? {
                ids.push(NovelId(column(row, 0)?));
            }
            Ok(ids)
        }))
    }

    fn allocate_id(&self) -> crate::platform::PlatformFuture<'_, Result<crate::platform::NovelIdReservation>> {
        Box::pin(blocking(self.conn.clone(), |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;
            tx.execute(novel_query::ALLOCATE_STEP_SQL, [])
                .map_err(super::sqlite_error)?;
            tx.execute(novel_query::ALLOCATE_BUMP_SQL, [])
                .map_err(super::sqlite_error)?;
            let (id, generation): (i64, i64) = tx
                .query_row(novel_query::ALLOCATE_READ_SQL, [], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(super::sqlite_error)?;
            tx.commit().map_err(super::sqlite_error)?;
            Ok(crate::platform::NovelIdReservation::new(NovelId(id), generation))
        }))
    }

    fn release_id(&self, reservation: crate::platform::NovelIdReservation) -> crate::platform::PlatformFuture<'_, Result<()>> {
        Box::pin(blocking(self.conn.clone(), move |conn| {
            conn.execute(novel_query::RELEASE_ID_SQL, [reservation.id().0, reservation.generation()])
                .map_err(super::sqlite_error)?;
            Ok(())
        }))
    }

    fn apply_batch<'a>(
        &'a self,
        mutations: Vec<NovelMutation>,
    ) -> crate::platform::PlatformFuture<'a, Result<()>> {
        Box::pin(blocking(self.conn.clone(), move |conn| {
            if mutations.is_empty() {
                return Ok(());
            }
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;
            for mutation in mutations {
                match mutation {
                    NovelMutation::Upsert(record) => upsert_record_conn(&tx, &record)?,
                    NovelMutation::Remove(id) => {
                        tx.execute(novel_query::DELETE_NOVEL_SQL, [id.0])
                            .map_err(super::sqlite_error)?;
                    }
                }
            }
            tx.commit().map_err(super::sqlite_error)
        }))
    }
}

/// SQLite implementation of the application-layer freeze stores.
pub struct SqliteFreezeStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteFreezeStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }
}

impl crate::application::events::FreezeStore for SqliteFreezeStore {
    fn frozen_ids<'a>(
        &'a self,
    ) -> crate::platform::PlatformFuture<'a, Result<HashSet<i64>>> {
        Box::pin(blocking(self.conn.clone(), |conn| {
            let mut statement = conn
                .prepare("SELECT novel_id FROM frozen_novels")
                .map_err(super::sqlite_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, i64>(0))
                .map_err(super::sqlite_error)?;
            let mut ids = HashSet::new();
            for id in rows {
                ids.insert(id.map_err(|error| NarouError::Platform(error.to_string()))?);
            }
            Ok(ids)
        }))
    }
}

impl crate::application::novel_actions::FreezeMutationStore for SqliteFreezeStore {
    fn set_frozen_guarded_many<'a>(&'a self,fences:&'a [crate::platform::WriteFence],ids:&'a [NovelId],frozen:bool)->crate::platform::PlatformFuture<'a,Result<()>>{
        let fences=fences.to_vec();let ids=ids.to_vec();Box::pin(blocking(self.conn.clone(),move|conn|{
            if ids.is_empty(){return Ok(());}
            if fences.is_empty(){return Err(NarouError::Platform("freeze has no captured fence".into()));}
            let tx=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;
            for fence in &fences{super::object_store::require_transfer_epoch(&tx,&fence.prefix,None,fence.epoch,false)?;}
            for id in ids{bind_existing_record_origin(&tx,id.0)?;let prefix:String=tx.query_row("SELECT prefix FROM novel_gate_bindings WHERE novel_id=?",[id.0],|row|row.get(0)).map_err(super::sqlite_error)?;
                if !fences.iter().any(|fence|prefix==fence.prefix.as_ref().trim_end_matches('/')){return Err(NarouError::Platform("freeze outside captured fences".into()));}
                tx.execute(if frozen{"INSERT OR IGNORE INTO frozen_novels(novel_id) VALUES (?)"}else{"DELETE FROM frozen_novels WHERE novel_id=?"},[id.0]).map_err(super::sqlite_error)?;refresh_status_sort(&tx,id.0)?;
            }tx.commit().map_err(super::sqlite_error)
        }))
    }

    fn set_frozen<'a>(
        &'a self,
        ids: &'a [NovelId],
        frozen: bool,
    ) -> crate::platform::PlatformFuture<'a, Result<()>> {
        let ids = ids.to_vec();
        Box::pin(blocking(self.conn.clone(), move |conn| {
            if ids.is_empty() {
                return Ok(());
            }
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(super::sqlite_error)?;
            for id in &ids {
                if frozen {
                    tx.execute(
                        "INSERT OR IGNORE INTO frozen_novels (novel_id) VALUES (?)",
                        [id.0],
                    )
                    .map_err(super::sqlite_error)?;
                } else {
                    tx.execute("DELETE FROM frozen_novels WHERE novel_id = ?", [id.0])
                        .map_err(super::sqlite_error)?;
                }
                refresh_status_sort(&tx, id.0)?;
            }
            tx.commit().map_err(super::sqlite_error)
        }))
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::events::FreezeStore as _;
    use crate::application::novel_actions::FreezeMutationStore as _;
    use crate::platform::mocks::MemoryNovelRepository;
    use crate::platform::{NovelFilter, NovelQuery, NovelSort, NovelSortKey, SearchField};
    use chrono::{TimeZone, Utc};

    pub(super) fn record(id: i64, title: &str, author: &str, toc_url: &str, tags: &[&str]) -> NovelRecord {
        let mut record = NovelRecord {
            id,
            author: author.to_string(),
            title: title.to_string(),
            file_title: format!("[{author}] {title}"),
            toc_url: toc_url.to_string(),
            sitename: "小説家になろう".to_string(),
            novel_type: 0,
            end: false,
            last_update: Utc.with_ymd_and_hms(2026, 8, 1, 12, 0, 0).unwrap(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()),
            novelupdated_at: None,
            general_lastup: Some(Utc.with_ymd_and_hms(2026, 7, 30, 0, 0, 0).unwrap()),
            last_mail_date: None,
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            ncode: None,
            domain: None,
            general_all_no: Some(100 + id),
            length: Some(1000 * id),
            suspend: false,
            is_narou: true,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: Default::default(),
        };
        if toc_url.contains("syosetu") {
            record.ncode = Some(format!("n{id:06}"));
            record.domain = Some("ncode.syosetu.com".to_string());
        }
        record
    }

    pub(super) fn fixtures() -> Vec<NovelRecord> {
        vec![
            record(1, "Alpha物語", "作者壱", "https://ncode.syosetu.com/n000001/", &["end"]),
            record(2, "beta行", "作者弐", "https://ncode.syosetu.com/n000002/", &["進行中", "frozen"]),
            {
                // legacy row without ncode: ncode lookup falls back to URL suffix
                let mut r = record(3, "Gamma記", "作者参", "https://syosetu.org/novel/300000/", &[]);
                r.is_narou = false;
                r.new_arrivals_date = Some(Utc.with_ymd_and_hms(2026, 5, 5, 5, 5, 5).unwrap());
                r
            },
        ]
    }

    async fn seed_both() -> (SqliteNovelRepository, MemoryNovelRepository) {
        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        let memory = MemoryNovelRepository::new();
        let mutations = fixtures()
            .into_iter()
            .map(NovelMutation::Upsert)
            .collect::<Vec<_>>();
        sqlite.apply_batch(mutations.clone()).await.unwrap();
        memory.apply_batch(mutations).await.unwrap();
        (sqlite, memory)
    }

    #[tokio::test]
    async fn any_search_matches_virtual_parent_through_member_ncodes_on_sqlite_and_memory() {
        let (sqlite, memory) = seed_both().await;
        let mut parent = record(10, "合本", "作者合集", "https://narou.rs/virtual/10", &["vs_10"]);
        parent.ncode = Some("vs_10".into());
        parent.domain = None;
        parent.is_narou = false;
        let parent = NovelMutation::Upsert(parent);
        sqlite.apply_batch(vec![parent.clone()]).await.unwrap();
        memory.apply_batch(vec![parent]).await.unwrap();

        let mut groups = crate::virtual_novel::VirtualNovelMembers::default();
        groups.insert(10, vec![1, 2]).unwrap();
        let ncodes = groups.member_ncodes(|id| match id {
            1 => Some("n000001"),
            2 => Some("n000002"),
            _ => None,
        });
        let filter = |terms: Vec<crate::platform::SearchTerm>| NovelFilter {
            terms,
            exclude_ids: vec![1, 2, 3],
            virtual_member_ncodes: Some(ncodes.clone()),
            ..Default::default()
        };
        let single = filter(vec![crate::platform::SearchTerm::new(
            SearchField::Any, false, vec!["n000001".into()],
        )]);
        let or_values = filter(vec![crate::platform::SearchTerm::new(
            SearchField::Any, false, vec!["missing".into(), "000002".into()],
        )]);
        let both = filter(vec![
            crate::platform::SearchTerm::new(SearchField::Any, false, vec!["n000001".into()]),
            crate::platform::SearchTerm::new(SearchField::Any, false, vec!["002".into()]),
        ]);
        let negated = filter(vec![crate::platform::SearchTerm::new(
            SearchField::Any, true, vec!["n000001".into()],
        )]);
        let negated_or = filter(vec![crate::platform::SearchTerm::new(
            SearchField::Any, true, vec!["n000001".into(), "missing".into()],
        )]);
        let title_only = filter(vec![crate::platform::SearchTerm::new(
            SearchField::Title, false, vec!["n000001".into()],
        )]);
        for (filter, expected) in [
            (single, vec![10]),
            (or_values, vec![10]),
            (both, vec![10]),
            (negated, vec![]),
            (negated_or, vec![]),
            (title_only, vec![]),
        ] {
            let query = NovelQuery::page(filter.clone(), NovelSort::default(), 0, 100);
            let memory_ids: Vec<i64> = memory.query(&query).await.unwrap().iter().map(|r| r.id).collect();
            assert_eq!(memory_ids, expected, "in-memory Any matching");
            assert_eq!(memory.count(&filter).await.unwrap(), expected.len() as u64);
            let page = sqlite.metadata_page_snapshot(&query).await.unwrap().unwrap();
            let sqlite_ids: Vec<i64> = page.records.iter().map(|r| r.id).collect();
            assert_eq!(sqlite_ids, expected, "SQLite Any matching");
            assert_eq!(page.records_filtered, expected.len() as u64);
        }
    }

    #[tokio::test]
    async fn ncode_filter_matches_virtual_parent_through_member_ncode_on_sqlite_and_memory() {
        use crate::platform::NovelRepository as _;
        let (sqlite, memory) = seed_both().await;
        let mut parent = record(10, "合本", "作者合集", "https://narou.rs/virtual/10", &["vs_10"]);
        parent.ncode = Some("vs_10".into());
        parent.domain = None;
        parent.is_narou = false;
        let parent = NovelMutation::Upsert(parent);
        sqlite.apply_batch(vec![parent.clone()]).await.unwrap();
        memory.apply_batch(vec![parent]).await.unwrap();

        let mut groups = crate::virtual_novel::VirtualNovelMembers::default();
        groups.insert(10, vec![1, 2]).unwrap();
        let ncodes = groups.member_ncodes(|id| match id {
            1 => Some("n000001"),
            2 => Some("n000002"),
            _ => None,
        });
        for (ncode, expected) in [
            ("n000001", vec![10]),
            ("N000002", vec![10]),
            ("vs_10", vec![10]),
            ("n999999", vec![]),
        ] {
            let filter = NovelFilter {
                ncode: Some(ncode.into()),
                exclude_ids: vec![1, 2, 3],
                virtual_member_ncodes: Some(ncodes.clone()),
                ..Default::default()
            };
            let query = NovelQuery::page(filter.clone(), NovelSort::default(), 0, 100);
            let memory_ids: Vec<i64> = memory.query(&query).await.unwrap().iter().map(|r| r.id).collect();
            assert_eq!(memory_ids, expected, "in-memory ncode filter {ncode}");
            assert_eq!(memory.count(&filter).await.unwrap(), expected.len() as u64, "count {ncode}");
            let page = sqlite.metadata_page_snapshot(&query).await.unwrap().unwrap();
            let sqlite_ids: Vec<i64> = page.records.iter().map(|r| r.id).collect();
            assert_eq!(sqlite_ids, expected, "SQLite ncode filter {ncode}");
            assert_eq!(page.records_filtered, expected.len() as u64, "SQLite filtered count {ncode}");
            let scanned: Vec<i64> = sqlite
                .scan_ids(&filter, None, 100)
                .await
                .unwrap()
                .into_iter()
                .map(|id| id.0)
                .collect();
            assert_eq!(scanned, expected, "SQLite scan ncode filter {ncode}");
        }
    }

    #[tokio::test]
    async fn metadata_page_preserves_filters_counts_pagination_and_freeze_without_writes() {
        let (sqlite, memory) = seed_both().await;
        let freeze = SqliteFreezeStore::new(sqlite.conn.clone());
        freeze.set_frozen(&[NovelId(1)], true).await.unwrap();
        let before = sqlite.conn.lock().total_changes();
        for mut filter in [
            NovelFilter::all(),
            NovelFilter { ids: Some(Vec::new()), ..Default::default() },
            NovelFilter { exclude_ids: vec![2], ..Default::default() },
            NovelFilter {
                terms: vec![crate::platform::SearchTerm::new(
                    SearchField::Status, false, vec!["凍結".into()],
                )],
                ..Default::default()
            },
        ] {
            filter.frozen_ids = Some(HashSet::from([1]));
            let total_filtered = memory.count(&filter).await.unwrap();
            for (offset, limit) in [(0, 0), (0, 1), (1, 1), (0, usize::MAX), (1, usize::MAX), (99, 50)] {
                let query = NovelQuery::page(filter.clone(), NovelSort::default(), offset, limit);
                let page = sqlite.metadata_page_snapshot(&query).await.unwrap().unwrap();
                let expected = memory.query(&query).await.unwrap();
                assert_eq!(page.records_total, 3);
                assert_eq!(page.records_filtered, total_filtered);
                assert_eq!(page.records.iter().map(|record| record.id).collect::<Vec<_>>(),
                    expected.iter().map(|record| record.id).collect::<Vec<_>>());
                assert_eq!(page.frozen_ids, HashSet::from([1]));
            }
        }
        let conn = sqlite.conn.lock();
        assert_eq!(conn.total_changes(), before, "metadata lists must not write gates or leases");
        let leases: i64 = conn.query_row("SELECT count(*) FROM novel_reader_leases", [], |row| row.get(0)).unwrap();
        assert_eq!(leases, 0);
    }

    #[tokio::test]
    async fn metadata_page_checks_actual_selected_prefixes_without_requiring_bindings() {
        let (sqlite, _) = seed_both().await;
        let record = sqlite.get(NovelId(2)).await.unwrap().unwrap();
        let prefix = crate::platform::NovelObjectKeys::new(
            &record.sitename, &record.file_title, record.use_subdirectory,
        ).unwrap().prefix().to_string();
        {
            let conn = sqlite.conn.lock();
            conn.execute("DELETE FROM novel_gate_bindings WHERE novel_id=2", []).unwrap();
            conn.execute(
                "INSERT INTO novel_access_gates(prefix,closed,owner,updated_at) VALUES(?1,1,'publication',0)",
                [&prefix],
            ).unwrap();
        }
        let query = |ids: Vec<NovelId>, offset, limit| NovelQuery::page(
            NovelFilter { ids: Some(ids), ..Default::default() },
            NovelSort::default(), offset, limit,
        );
        // A closed row outside the requested page must not fail the whole library.
        let page = sqlite.metadata_page_snapshot(&query(vec![NovelId(1)], 0, 1)).await.unwrap().unwrap();
        assert_eq!(page.records_total, 3);
        assert_eq!(page.records[0].id, 1);
        let selected = query(vec![NovelId(2)], 0, 1);
        let expected_error = crate::platform::access_fence::gate_closed_error(
            &crate::platform::ObjectPrefix::new(&prefix).unwrap(),
        ).to_string();
        let error = sqlite.metadata_page_snapshot(&selected).await.err().expect("closed selected gate");
        assert_eq!(error.to_string(), expected_error);
        for (offset, limit) in [(0, 0), (1, 1)] {
            let page = sqlite.metadata_page_snapshot(&query(vec![NovelId(2)], offset, limit)).await.unwrap().unwrap();
            assert_eq!(page.records_filtered, 1);
            assert!(page.records.is_empty());
        }
        {
            let conn = sqlite.conn.lock();
            conn.execute("UPDATE novel_access_gates SET closed=0,owner=NULL WHERE prefix=?1", [&prefix]).unwrap();
            // A wrong/stale binding cannot hide a retired actual namespace.
            conn.execute("INSERT INTO novel_gate_bindings(novel_id,prefix) VALUES(2,'novels/wrong/binding')", []).unwrap();
            conn.execute(
                "INSERT INTO fs_gate_handoffs(prefix,sql_epoch,fs_epoch) VALUES(?1,0,1)",
                [&prefix],
            ).unwrap();
        }
        let error = sqlite.metadata_page_snapshot(&selected).await.err().expect("retired SQL admission");
        assert_eq!(error.to_string(), expected_error);
        sqlite.conn.lock().execute("DELETE FROM novel_access_gates WHERE prefix=?1", [&prefix]).unwrap();
        let error = sqlite.metadata_page_snapshot(&selected).await.err().expect("handoff without SQL row");
        assert_eq!(error.to_string(), expected_error);

        let other = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        let page = other.metadata_page_snapshot(&selected).await.unwrap().unwrap();
        assert_eq!(page.records_total, 0, "snapshots must stay scoped to their connection");
        assert!(page.records.is_empty());
    }

    #[test]
    fn metadata_page_snapshot_pins_rows_counts_freeze_and_gates_across_publication_and_delete() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("library.sqlite");
        let connection = crate::native::sqlite::open(&path).unwrap();
        let original = record(1, "before", "author", "https://example.test/1", &[]);
        let removed = record(2, "removed", "author", "https://example.test/2", &[]);
        let prefix = crate::platform::NovelObjectKeys::new(
            &original.sitename, &original.file_title, original.use_subdirectory,
        ).unwrap().prefix().to_string();
        let mut conn = connection.lock();
        upsert_record_conn(&conn, &original).unwrap();
        upsert_record_conn(&conn, &removed).unwrap();
        conn.execute("INSERT INTO frozen_novels(novel_id) VALUES(1)", []).unwrap();
        conn.execute("INSERT INTO novel_access_gates(prefix,updated_at) VALUES(?1,0)", [&prefix]).unwrap();
        let transaction = conn.transaction().unwrap();
        // Pin the pre-publication WAL view before another connection commits.
        assert_eq!(SqliteNovelRepository::count_snapshot_conn(&transaction, &NovelFilter::all()).unwrap(), 2);
        let mut writer = Connection::open(&path).unwrap();
        let write = writer.transaction().unwrap();
        write.execute("UPDATE novel_access_gates SET closed=1,owner='publication',epoch=epoch+1 WHERE prefix=?1", [&prefix]).unwrap();
        write.execute("UPDATE novels SET title='after',title_fold='after' WHERE id=1", []).unwrap();
        write.execute("DELETE FROM novels WHERE id=2", []).unwrap();
        write.execute("DELETE FROM frozen_novels", []).unwrap();
        write.commit().unwrap();
        let query = NovelQuery::page(NovelFilter::all(), NovelSort::default(), 0, 50);
        let frozen = SqliteNovelRepository::frozen_snapshot_conn(&transaction).unwrap();
        let page = SqliteNovelRepository::metadata_page_snapshot_conn(&transaction, &query, frozen).unwrap();
        assert_eq!((page.records_total, page.records_filtered), (2, 2));
        assert_eq!(page.records.iter().map(|record| record.title.as_str()).collect::<Vec<_>>(), ["before", "removed"]);
        assert_eq!(page.frozen_ids, HashSet::from([1]));
        transaction.commit().unwrap();
        let transaction = conn.transaction().unwrap();
        let frozen = SqliteNovelRepository::frozen_snapshot_conn(&transaction).unwrap();
        let error = SqliteNovelRepository::metadata_page_snapshot_conn(&transaction, &query, frozen)
            .err().expect("the new snapshot must reject the closed publication");
        assert!(error.to_string().contains("novel_recovering:"));
        transaction.commit().unwrap();
        writer.execute("UPDATE novel_access_gates SET closed=0,owner=NULL WHERE prefix=?1", [&prefix]).unwrap();
        let transaction = conn.transaction().unwrap();
        let frozen = SqliteNovelRepository::frozen_snapshot_conn(&transaction).unwrap();
        let page = SqliteNovelRepository::metadata_page_snapshot_conn(&transaction, &query, frozen).unwrap();
        assert_eq!((page.records_total, page.records_filtered), (1, 1));
        assert_eq!(page.records[0].title, "after");
        assert!(page.frozen_ids.is_empty());
        transaction.commit().unwrap();
    }

    #[test]
    fn metadata_page_gate_plan_uses_selected_prefix_primary_key_probes() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let conn = conn.lock();
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {UNAVAILABLE_METADATA_PREFIX_SQL}")).unwrap();
        let plan = statement.query_map(["[\"novels/site/book\"]"], |row| row.get::<_, String>(3))
            .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap().join("\n");
        assert!(plan.contains("SEARCH gate USING PRIMARY KEY (prefix=?)"), "{plan}");
        assert!(plan.contains("SEARCH handoff USING PRIMARY KEY (prefix=?)"), "{plan}");
        assert!(!plan.contains("SCAN gate") && !plan.contains("SCAN handoff"), "{plan}");
        eprintln!("{plan}");
    }

    #[test]
    fn snapshot_edit_only_writes_changed_records_and_preserves_tag_order() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let mut guard = conn.lock();
        let mut records = (1..=200).map(|id| (id, record(id, "title", "author",
            &format!("https://example.test/{id}"), &["first", "second"])))
            .collect::<std::collections::BTreeMap<_, _>>();
        super::super::bulk::replace_all_records(&mut guard, &records).unwrap();
        let before = guard.total_changes();
        records.get_mut(&100).unwrap().tags.reverse();
        records.get_mut(&100).unwrap().title = "changed".into();
        records.remove(&101);
        records.insert(201, record(201, "new", "author", "https://example.test/201", &["new"]));
        super::super::bulk::replace_all_records(&mut guard, &records).unwrap();
        let writes = guard.total_changes() - before;
        assert!(writes < 30, "single snapshot edit rewrote {writes} rows");
        let stored = super::super::bulk::load_all_records(&guard).unwrap();
        assert_eq!(stored[&100].title, "changed");
        assert_eq!(stored[&100].tags, vec!["second", "first"]);
        assert!(!stored.contains_key(&101));
        assert_eq!(stored[&201].tags, vec!["new"]);
        assert_eq!(stored[&99].title, "title");
    }

    #[test]
    fn selective_tag_query_seeks_matching_ids_instead_of_scanning_the_library() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let guard = conn.lock();
        guard.execute_batch(
            "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<30000)
             INSERT INTO novels(id,author,author_fold,title,title_fold,file_title,toc_url,toc_url_fold,
                 sitename,sitename_fold,last_update)
             SELECT i,'a','a','t','t','t','url/'||i,'url/'||i,'s','s','now' FROM ids;
             INSERT INTO novel_tags VALUES (30000,0,'rare','rare'),(1,0,'Rare','rare');
             UPDATE novels SET attribute_tag='漫画' WHERE id=29999;",
        ).unwrap();
        for (tag, attributes, expected) in [
            ("rare", false, vec![30000]), ("Rare", false, vec![1]),
            ("漫画", true, vec![29999]), ("漫画", false, vec![]),
        ] {
            let filter = NovelFilter { tag: Some(tag.into()), attribute_tags_enabled: attributes,
                ..NovelFilter::default() };
            let query = novel_query::scan_ids_sql(&filter, None, 100, query_bind);
            let mut statement = guard.prepare(&query.sql).unwrap();
            let ids = statement.query_map(params_from_iter(query.binds.iter()), |row| row.get::<_, i64>(0))
                .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
            assert_eq!(ids, expected);
            let steps = statement.get_status(rusqlite::StatementStatus::VmStep);
            assert!(steps < 2000, "selective tag query used {steps} VM steps");
        }
    }

    #[tokio::test]
    async fn roundtrip_get_and_finders_match_memory_backend() {
        let (sqlite, _memory) = seed_both().await;

        let got = sqlite.get(NovelId(2)).await.unwrap().expect("row 2");
        assert_eq!(got.title, "beta行");
        assert_eq!(got.tags, vec!["進行中".to_string(), "frozen".to_string()]);

        // folded lookups are case/space-insensitive like the D1 backend
        assert!(sqlite.find_by_toc_url("  https://NCODE.syosetu.com/n000001/ ").await.unwrap().is_some());
        assert!(sqlite.find_by_title("Alpha物語").await.unwrap().is_some());
        assert!(sqlite.find_by_title("  alpha物語  ").await.unwrap().is_some());

        let by_ncode = sqlite.find_by_ncode("n000002").await.unwrap().unwrap();
        assert_eq!(by_ncode.id, 2);

        // legacy fallback: no ncode column, match by trailing URL segment
        let legacy = sqlite.find_by_ncode("300000").await.unwrap().unwrap();
        assert_eq!(legacy.id, 3);
    }

    #[tokio::test]
    async fn attribute_search_is_separate_and_obeys_global_switch() {
        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        let memory = MemoryNovelRepository::new();
        let mut manga = record(1, "絵", "作者", "https://example.test/1", &["手動"]);
        manga.set_attribute_tag("漫画");
        let mut novel = record(2, "文", "作者", "https://example.test/2", &["手動"]);
        novel.set_attribute_tag("小説");
        let writes = vec![NovelMutation::Upsert(manga), NovelMutation::Upsert(novel)];
        sqlite.apply_batch(writes.clone()).await.unwrap();
        memory.apply_batch(writes).await.unwrap();

        for enabled in [false, true] {
            let direct = NovelFilter { tag: Some("漫画".into()), attribute_tags_enabled: enabled, ..Default::default() };
            let search = NovelFilter {
                terms: vec![crate::platform::SearchTerm::new(SearchField::Tag, false, vec!["漫画".into()])],
                attribute_tags_enabled: enabled, ..Default::default()
            };
            let any = NovelFilter {
                terms: vec![crate::platform::SearchTerm::new(SearchField::Any, false, vec!["漫画".into()])],
                attribute_tags_enabled: enabled, ..Default::default()
            };
            let negated = NovelFilter {
                terms: vec![crate::platform::SearchTerm::new(SearchField::Tag, true, vec!["漫画".into()])],
                attribute_tags_enabled: enabled, ..Default::default()
            };
            let excluded = NovelFilter { exclude_tags: vec!["漫画".into()], attribute_tags_enabled: enabled, ..Default::default() };
            for (filter, expected) in [(direct, u64::from(enabled)), (search, u64::from(enabled)), (any, u64::from(enabled)), (negated, if enabled { 1 } else { 2 }), (excluded, if enabled { 1 } else { 2 })] {
                assert_eq!(sqlite.count(&filter).await.unwrap(), expected);
                assert_eq!(memory.count(&filter).await.unwrap(), expected);
            }
        }
        let stored = sqlite.get(NovelId(1)).await.unwrap().unwrap();
        assert_eq!(stored.attribute_tag(), Some("漫画"));
        assert_eq!(stored.tags, vec!["手動"]);
    }

    #[tokio::test]
    async fn sqlite_search_matches_url_ncode_and_numeric_id() {
        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        sqlite
            .apply_batch(vec![NovelMutation::Upsert(record(
                42,
                "検索対象",
                "作者",
                "https://ncode.syosetu.com/n1980en/",
                &[],
            ))])
            .await
            .unwrap();

        for keyword in [
            "https://ncode.syosetu.com/n1980en/",
            "n1980en",
            "42",
        ] {
            let mut filter = NovelFilter::all();
            filter.terms.push(crate::platform::SearchTerm::new(
                SearchField::Any,
                false,
                vec![keyword.to_string()],
            ));
            assert_eq!(
                sqlite.count(&filter).await.unwrap(),
                1,
                "search value={keyword}"
            );
        }
    }

    #[tokio::test]
    async fn dual_run_query_sort_filter_scan_count_agree() {
        let (sqlite, memory) = seed_both().await;

        let cases = [
            (NovelFilter::all(), NovelSort { key: NovelSortKey::Id, reverse: false }),
            (NovelFilter::all(), NovelSort { key: NovelSortKey::LastUpdate, reverse: true }),
            (
                NovelFilter::all(),
                NovelSort { key: NovelSortKey::NewArrivalsDate, reverse: false },
            ),
            (
                NovelFilter::all(),
                NovelSort { key: NovelSortKey::GeneralAllNo, reverse: true },
            ),
        ];
        for (filter, sort) in cases {
            let query = NovelQuery { filter: filter.clone(), sort, offset: 0, limit: 10 };
            let from_sqlite = sqlite.query(&query).await.unwrap();
            let from_memory = memory.query(&query).await.unwrap();
            let ids_sqlite: Vec<i64> = from_sqlite.iter().map(|r| r.id).collect();
            let ids_memory: Vec<i64> = from_memory.iter().map(|r| r.id).collect();
            assert_eq!(ids_sqlite, ids_memory, "sort {:?}/{:?}", sort.key, sort.reverse);
        }

        // keyword substring search (folded) matches the same rows
        let mut filter = NovelFilter::all();
        filter.keyword = Some("beta".to_string());
        let query = NovelQuery { filter, sort: NovelSort::default(), offset: 0, limit: 10 };
        assert_eq!(sqlite.query(&query).await.unwrap().len(), 1);
        assert_eq!(memory.query(&query).await.unwrap().len(), 1);

        // tag + count agreement
        let mut tag_filter = NovelFilter::all();
        tag_filter.tag = Some("frozen".to_string());
        assert_eq!(sqlite.count(&tag_filter).await.unwrap(), 1);
        assert_eq!(memory.count(&tag_filter).await.unwrap(), 1);

        // keyset scan in ascending order
        let scanned = sqlite.scan_ids(&NovelFilter::all(), Some(NovelId(1)), 10).await.unwrap();
        assert_eq!(scanned, vec![NovelId(2), NovelId(3)]);

        // pagination offset
        let page = NovelQuery { filter: NovelFilter::all(), sort: NovelSort { key: NovelSortKey::Id, reverse: false }, limit: 2, offset: 1 };
        assert_eq!(
            sqlite.query(&page).await.unwrap()[0].id,
            memory.query(&page).await.unwrap()[0].id
        );
    }

    /// `tag_groups` は集合ごとに AND、集合の中は OR。SQLite と memory の
    /// 両バックエンドで同じ行が返ること。
    #[tokio::test]
    async fn dual_run_tag_groups_and_of_or_sets_agree() {
        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        let memory = MemoryNovelRepository::new();
        let mutations = vec![
            NovelMutation::Upsert(record(1, "A", "作者", "https://example.test/1", &["sf", "ファンタジー"])),
            NovelMutation::Upsert(record(2, "B", "作者", "https://example.test/2", &["sf"])),
            NovelMutation::Upsert(record(3, "C", "作者", "https://example.test/3", &["恋愛"])),
            NovelMutation::Upsert(record(4, "D", "作者", "https://example.test/4", &["sf", "r15"])),
        ];
        sqlite.apply_batch(mutations.clone()).await.unwrap();
        memory.apply_batch(mutations).await.unwrap();

        let cases: Vec<(Vec<Vec<&str>>, Vec<i64>)> = vec![
            // 1 集合 1 候補は従来の完全一致と同じ。
            (vec![vec!["sf"]], vec![1, 2, 4]),
            // 集合の中は OR: sf または恋愛。
            (vec![vec!["sf", "恋愛"]], vec![1, 2, 3, 4]),
            // 集合ごとに AND: (sf または恋愛) かつ ファンタジー。
            (vec![vec!["sf", "恋愛"], vec!["ファンタジー"]], vec![1]),
            // AND の両方に一致しない行は出ない。
            (vec![vec!["sf"], vec!["恋愛"]], vec![]),
            // 大文字小文字を区別する完全一致。
            (vec![vec!["SF"]], vec![]),
        ];
        for (groups, expected) in cases {
            let filter = NovelFilter {
                tag_groups: groups
                    .iter()
                    .map(|group| group.iter().map(|tag| tag.to_string()).collect())
                    .collect(),
                ..NovelFilter::default()
            };
            let scan_sqlite = sqlite.scan_ids(&filter, None, 100).await.unwrap();
            let scan_memory = memory.scan_ids(&filter, None, 100).await.unwrap();
            let expected_ids: Vec<NovelId> = expected.iter().map(|id| NovelId(*id)).collect();
            assert_eq!(scan_sqlite, expected_ids, "sqlite groups={groups:?}");
            assert_eq!(scan_memory, expected_ids, "memory groups={groups:?}");
        }

        // exclude_tags (not_tag) との組み合わせ: sf 持ちから r15 を除く。
        let filter = NovelFilter {
            tag_groups: vec![vec!["sf".to_string()]],
            exclude_tags: vec!["r15".to_string()],
            ..NovelFilter::default()
        };
        let scan_sqlite = sqlite.scan_ids(&filter, None, 100).await.unwrap();
        let scan_memory = memory.scan_ids(&filter, None, 100).await.unwrap();
        assert_eq!(scan_sqlite, vec![NovelId(1), NovelId(2)]);
        assert_eq!(scan_memory, vec![NovelId(1), NovelId(2)]);
    }

    /// 状態ソートは SQL 側の materialized 値 (`status_sort` =
    /// `novel_query::STATUS_SORT_EXPRESSION`) と可搬な比較器 (`db::sort` の
    /// `status` = `record_status_key`) が同じ順序を返すこと。片方だけ更新すると
    /// native の `list --sort-by status` と Web/Worker 側の並びがずれる。
    #[tokio::test]
    async fn dual_run_status_sort_matches_the_materialized_key() {
        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        let memory = MemoryNovelRepository::new();
        // 完結 (tag / end フラグ) ・削除 (404) ・中断 (suspend) の組み合わせを用意する。
        let variants: [(Vec<&str>, bool, bool); 6] = [
            (vec!["end"], false, false),
            (vec!["404"], false, false),
            (vec!["end", "404"], true, false),
            (vec![], false, true),
            (vec!["404"], false, true),
            (vec![], false, false),
        ];
        let mutations: Vec<NovelMutation> = variants
            .iter()
            .enumerate()
            .map(|(index, (tags, end, suspend))| {
                let mut record = record(
                    index as i64 + 1,
                    &format!("status-{index}"),
                    "作者",
                    &format!("https://ncode.syosetu.com/n{:06}/", index + 1),
                    tags,
                );
                record.end = *end;
                record.suspend = *suspend;
                NovelMutation::Upsert(record)
            })
            .collect();
        sqlite.apply_batch(mutations.clone()).await.unwrap();
        memory.apply_batch(mutations).await.unwrap();

        for reverse in [false, true] {
            let query = NovelQuery {
                filter: NovelFilter::all(),
                sort: NovelSort { key: NovelSortKey::Status, reverse },
                offset: 0,
                limit: 10,
            };
            let from_sqlite: Vec<i64> = sqlite.query(&query).await.unwrap().iter().map(|r| r.id).collect();
            let from_memory: Vec<i64> = memory.query(&query).await.unwrap().iter().map(|r| r.id).collect();
            assert_eq!(from_sqlite, from_memory, "status sort reverse={reverse}");
        }
    }

    fn reservation_backends() -> [Arc<dyn NovelRepository>; 2] {
        [
            Arc::new(MemoryNovelRepository::new()),
            Arc::new(SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap())),
        ]
    }

    #[tokio::test]
    async fn unused_ids_are_reused_without_freeing_live_or_committed_owners() {
        for repository in reservation_backends() {
            repository.apply_batch(vec![NovelMutation::Upsert(record(5,"seed","a","seed",&[]))]).await.unwrap();
            let failed = repository.allocate_id().await.unwrap();
            let stale = crate::platform::NovelIdReservation::new(failed.id(),failed.generation());
            let live = repository.allocate_id().await.unwrap();
            repository.release_id(failed).await.unwrap();
            let retry = repository.allocate_id().await.unwrap();
            assert_eq!(retry.id(),NovelId(6));
            assert_eq!(live.id(),NovelId(7));
            assert_ne!(retry.generation(),stale.generation());
            repository.release_id(stale).await.unwrap();
            assert_eq!(repository.allocate_id().await.unwrap().id(),NovelId(8));
            let after_commit = crate::platform::NovelIdReservation::new(retry.id(),retry.generation());
            repository.apply_batch(vec![NovelMutation::Upsert(record(retry.id().0,"registered","a","registered",&[]))]).await.unwrap();
            repository.release_id(retry).await.unwrap();
            assert_eq!(repository.get(NovelId(6)).await.unwrap().unwrap().title,"registered");
            repository.apply_batch(vec![NovelMutation::Remove(NovelId(6))]).await.unwrap();
            repository.release_id(after_commit).await.unwrap();
            assert_eq!(repository.allocate_id().await.unwrap().id(),NovelId(9));
            repository.apply_batch(vec![NovelMutation::Upsert(record(30,"manual","a","manual",&[]))]).await.unwrap();
            assert_eq!(repository.allocate_id().await.unwrap().id(),NovelId(31));
            assert_eq!(repository.get(NovelId(5)).await.unwrap().unwrap().title,"seed");
        }
    }

    #[tokio::test]
    async fn concurrent_allocations_only_reuse_released_unpublished_ids() {
        for repository in reservation_backends() {
            let reservations = futures::future::try_join_all((0..16).map(|_|repository.allocate_id())).await.unwrap();
            let ids: std::collections::BTreeSet<_> = reservations.iter().map(|reservation|reservation.id().0).collect();
            assert_eq!(ids.len(),16,"simultaneous reservations must be distinct");
            let mut released = std::collections::BTreeSet::new();
            for reservation in reservations {
                if reservation.id().0%2==0 {
                    released.insert(reservation.id().0);
                    repository.release_id(reservation).await.unwrap();
                } else {
                    repository.apply_batch(vec![NovelMutation::Upsert(record(reservation.id().0,"committed","a","committed",&[]))]).await.unwrap();
                }
            }
            let reused = futures::future::try_join_all((0..released.len()).map(|_|repository.allocate_id())).await.unwrap();
            let ids: std::collections::BTreeSet<_> = reused.iter().map(|reservation|reservation.id().0).collect();
            assert_eq!(ids,released);
        }
    }

    #[tokio::test]
    async fn remove_cascades_tags_and_freeze_rows() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let sqlite = SqliteNovelRepository::new(conn.clone());
        let freeze = SqliteFreezeStore::new(conn.clone());
        sqlite
            .apply_batch(vec![NovelMutation::Upsert(record(9, "消える", "a", "u9", &["x"]))])
            .await
            .unwrap();
        freeze.set_frozen(&[NovelId(9)], true).await.unwrap();

        sqlite.apply_batch(vec![NovelMutation::Remove(NovelId(9))]).await.unwrap();

        assert!(sqlite.get(NovelId(9)).await.unwrap().is_none());
        let tags_left: i64 = {
            let guard = conn.lock();
            guard.query_row("SELECT COUNT(*) FROM novel_tags WHERE novel_id = 9", [], |r| r.get(0)).unwrap()
        };
        assert_eq!(tags_left, 0);
        assert!(freeze.frozen_ids().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn removed_novel_can_be_reregistered_with_duplicate_tags() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let sqlite = SqliteNovelRepository::new(conn.clone());
        let original = record(9, "以前の登録", "a", "u9", &["end", "favorite"]);
        sqlite
            .apply_batch(vec![NovelMutation::Upsert(original)])
            .await
            .unwrap();
        sqlite
            .apply_batch(vec![NovelMutation::Remove(NovelId(9))])
            .await
            .unwrap();

        // Registration paths may merge default tags with tags retained from
        // the previous download. SQLite must not reject the duplicate names.
        let replacement = record(
            9,
            "再登録",
            "a",
            "u9",
            &["favorite", "end", "favorite", "end"],
        );
        sqlite
            .apply_batch(vec![NovelMutation::Upsert(replacement)])
            .await
            .unwrap();

        let loaded = sqlite.get(NovelId(9)).await.unwrap().unwrap();
        assert_eq!(loaded.title, "再登録");
        assert_eq!(loaded.tags, vec!["favorite", "end"]);
        let indexed_tags: Vec<(i64, String)> = {
            let guard = conn.lock();
            let mut stmt = guard
                .prepare("SELECT position, tag FROM novel_tags WHERE novel_id = 9 ORDER BY position")
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert_eq!(
            indexed_tags,
            vec![(0, "favorite".to_string()), (1, "end".to_string())]
        );
    }

    #[tokio::test]
    async fn freeze_updates_status_search_expression() {
        let conn = crate::native::sqlite::open_in_memory().unwrap();
        let sqlite = SqliteNovelRepository::new(conn.clone());
        let freeze = SqliteFreezeStore::new(conn);
        sqlite.apply_batch(vec![NovelMutation::Upsert(record(4, "凍結対象", "a", "u4", &[]))]).await.unwrap();
        freeze.set_frozen(&[NovelId(4)], true).await.unwrap();

        let mut filter = NovelFilter::all();
        filter.terms.push(crate::platform::SearchTerm {
            field: SearchField::Status,
            values: vec!["凍結".to_string()],
            negated: false,
        });
        let hits = sqlite.scan_ids(&filter, None, 10).await.unwrap();
        assert_eq!(hits, vec![NovelId(4)]);
    }
}

#[cfg(test)]
mod golden_tests {
    use super::tests::{fixtures, record};
    use super::*;
    use crate::platform::{NovelFilter, NovelQuery, NovelSort};

    const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/records-a.json");

    /// Regenerate with: NAROU_WRITE_GOLDEN=1 cargo test --lib native::sqlite::golden_tests
    #[test]
    fn write_golden_when_requested() {
        if std::env::var("NAROU_WRITE_GOLDEN").is_err() {
            return;
        }
        let json = serde_json::to_string_pretty(&fixtures()).unwrap();
        std::fs::write(GOLDEN, json + "\n").unwrap();
    }

    #[tokio::test]
    async fn golden_records_seed_and_query_identically() {
        let raw = std::fs::read_to_string(GOLDEN).expect("golden fixture present");
        let records: Vec<NovelRecord> = serde_json::from_str(&raw).unwrap();
        assert_eq!(records.len(), 3);

        let sqlite = SqliteNovelRepository::new(crate::native::sqlite::open_in_memory().unwrap());
        sqlite
            .apply_batch(records.iter().cloned().map(NovelMutation::Upsert).collect())
            .await
            .unwrap();

        let query = NovelQuery {
            filter: NovelFilter::all(),
            sort: NovelSort {
                key: crate::platform::NovelSortKey::Title,
                reverse: false,
            },
            offset: 0,
            limit: 10,
        };
        let titles: Vec<String> = sqlite.query(&query).await.unwrap().into_iter().map(|r| r.title).collect();
        // Sorting uses title_fold (lowercased), matching the D1 backend.
        assert_eq!(
            titles,
            vec!["Alpha物語".to_string(), "beta行".to_string(), "Gamma記".to_string()]
        );

        // extra fields survive the round trip byte-for-byte semantics
        let gamma = sqlite.get(NovelId(3)).await.unwrap().unwrap();
        assert!(gamma.extra_fields.is_empty());
        let _ = record(0, "", "", "", &[]); // keep helper referenced for regeneration runs
    }
}
