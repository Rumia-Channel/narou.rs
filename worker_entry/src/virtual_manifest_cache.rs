//! Immutable S3 manifest cache for virtual-novel browser EPUB plans.
//!
//! Manifests are derived metadata (TOCs, synthetic order, illustration
//! candidates) keyed by a content fingerprint. Writers store them under
//! `virtual-cache/<virtual_id>/<fingerprint>/manifest.json`; readers only GET.
//! Each successful store prunes that virtual novel to its newest K manifests
//! (creation timestamp embedded in the manifest, newest first).

use std::collections::HashMap;
use std::num::NonZeroUsize;

use chrono::{SecondsFormat, Utc};
use narou_rs::application::epub_order::SavedOrder;
use narou_rs::application::virtual_book::{
    load_member_records, VirtualManifest, VIRTUAL_MANIFEST_SCHEMA_VERSION,
};
use narou_rs::db::NovelRecord;
use narou_rs::error::{NarouError, Result};
use narou_rs::platform::{
    NovelObjectKeys, NovelRepository, ObjectKey, ObjectListRequest, ObjectPrefix, ObjectStore,
    S3Store,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use worker::{Env, Method, Request, Response};

use crate::composition::ReadServices;

pub(crate) const CONTROL_PATH: &str = "/api/control/virtual-manifest";
const CACHE_ROOT: &str = "virtual-cache";
/// Number of newest manifests retained for each virtual novel.
pub(crate) const KEEP_LATEST: usize = 8;

fn platform(error: impl std::fmt::Display) -> NarouError {
    NarouError::Platform(error.to_string())
}

fn now_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

#[derive(Serialize)]
struct FingerprintInput {
    schema_version: u32,
    virtual_id: i64,
    virtual_title: String,
    virtual_author: String,
    virtual_toc_url: String,
    virtual_novel_type: u8,
    members: Vec<FingerprintMember>,
}

#[derive(Serialize)]
struct FingerprintMember {
    id: i64,
    sitename: String,
    file_title: String,
    use_subdirectory: bool,
    title: String,
    last_update: String,
    content_revision: u64,
}

#[derive(Deserialize)]
struct RevisionRow {
    prefix: String,
    content_revision: u64,
}

/// Compute the cache fingerprint from member metadata and gate revisions.
/// Returns `Ok(None)` when the cache must be skipped: custom interleaving
/// order, missing member records, or a member without a gate revision row.
pub(crate) async fn fingerprint(
    db: &crate::db_handle::DbHandle,
    repository: &dyn NovelRepository,
    record: &NovelRecord,
    member_ids: &[i64],
    order: Option<&SavedOrder>,
) -> Result<Option<String>> {
    if member_ids.is_empty() || order.is_some_and(|saved| saved.is_custom()) {
        return Ok(None);
    }
    let records = match load_member_records(repository, member_ids).await {
        Ok(records) => records,
        Err(_) => return Ok(None),
    };
    let primary = db.primary_view();
    let mut revisions: HashMap<String, u64> = HashMap::new();
    for chunk in member_ids.chunks(80) {
        let mut prefixes = Vec::with_capacity(chunk.len());
        for id in chunk {
            let Some(member) = records.get(id) else { return Ok(None); };
            let Ok(keys) = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory) else {
                return Ok(None);
            };
            prefixes.push(keys.prefix().as_ref().to_owned());
        }
        let mut query = String::from("SELECT prefix, content_revision FROM novel_access_gates WHERE prefix IN (");
        for index in 0..prefixes.len() {
            if index != 0 { query.push(','); }
            query.push('?');
        }
        query.push(')');
        let values: Vec<worker::wasm_bindgen::JsValue> = prefixes.iter().map(|prefix| prefix.as_str().into()).collect();
        let rows = primary.prepare(&query).bind(&values).map_err(platform)?
            .all().await.map_err(platform)?
            .results::<RevisionRow>().map_err(platform)?;
        for row in rows { revisions.insert(row.prefix, row.content_revision); }
    }
    let mut members = Vec::with_capacity(member_ids.len());
    for id in member_ids {
        let Some(member) = records.get(id) else { return Ok(None); };
        let Ok(keys) = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory) else {
            return Ok(None);
        };
        let content_revision = revisions.get(keys.prefix().as_ref()).copied().unwrap_or(0);
        members.push(FingerprintMember {
            id: *id,
            sitename: member.sitename.clone(),
            file_title: member.file_title.clone(),
            use_subdirectory: member.use_subdirectory,
            title: member.title.clone(),
            last_update: member.last_update.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            content_revision,
        });
    }
    let input = FingerprintInput {
        schema_version: VIRTUAL_MANIFEST_SCHEMA_VERSION,
        virtual_id: record.id,
        virtual_title: record.title.clone(),
        virtual_author: record.author.clone(),
        virtual_toc_url: record.toc_url.clone(),
        virtual_novel_type: record.novel_type,
        members,
    };
    let bytes = serde_json::to_vec(&input).map_err(platform)?;
    Ok(Some(hex::encode(Sha256::digest(&bytes))))
}

pub(crate) fn cache_key(virtual_id: i64, fingerprint: &str) -> Result<ObjectKey> {
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {
        return Err(platform("invalid virtual manifest fingerprint"));
    }
    ObjectKey::try_new(format!("{CACHE_ROOT}/{virtual_id}/{fingerprint}/manifest.json"))
}

fn virtual_prefix(virtual_id: i64) -> Result<ObjectPrefix> {
    ObjectPrefix::new(format!("{CACHE_ROOT}/{virtual_id}"))
}

/// Read and deserialize a cached manifest. Any storage or decode failure is a
/// cache miss; callers rebuild from source metadata.
pub(crate) async fn read(services: &ReadServices, key: &ObjectKey) -> Option<VirtualManifest> {
    let store = services.s3_presign.as_ref()?;
    let bytes = store.read_small(key).await.ok()??;
    serde_json::from_slice(&bytes).ok()
}

/// Store a manifest from the current role. Writers write directly; readers
/// forward the write to the writer service binding so the delivery Worker
/// never writes shared storage. Best-effort: failures never fail a read.
pub(crate) async fn store(
    env: &Env,
    services: &ReadServices,
    key: &ObjectKey,
    manifest: &VirtualManifest,
) -> Result<()> {
    let Some(store) = &services.s3_presign else { return Ok(()); };
    if crate::worker_role::is_reader(env).map_err(platform)? {
        store_via_writer(env, key, manifest).await
    } else {
        let mut manifest = manifest.clone();
        manifest.created_at_ms = now_ms();
        write_and_prune(store, key, &manifest).await
    }
}

async fn write_and_prune(store: &S3Store, key: &ObjectKey, manifest: &VirtualManifest) -> Result<()> {
    let bytes = serde_json::to_vec(manifest).map_err(platform)?;
    ObjectStore::write_small(store, key, bytes).await?;
    let _ = prune_manifests(store, manifest.virtual_id, KEEP_LATEST, Some(key)).await;
    Ok(())
}

/// Keep only the newest `keep` manifests for one virtual novel. Ordering uses
/// the manifest's own `created_at_ms` so S3-compatible stores with coarse or
/// missing listing timestamps still prune deterministically.
pub(crate) async fn prune_manifests(store: &S3Store, virtual_id: i64, keep: usize, protected: Option<&ObjectKey>) -> Result<usize> {
    let prefix = virtual_prefix(virtual_id)?;
    let mut request = ObjectListRequest::new(prefix, NonZeroUsize::new(1000).unwrap());
    let mut objects = Vec::new();
    loop {
        let page = ObjectStore::list_page(store, &request).await?;
        objects.extend(page.objects);
        match page.next_cursor {
            Some(cursor) => request.cursor = Some(cursor),
            None => break,
        }
    }
    let mut entries: Vec<(u64, String, ObjectKey)> = Vec::new();
    for metadata in objects {
        if !metadata.key.as_ref().ends_with("/manifest.json") { continue; }
        match ObjectStore::read_small(store, &metadata.key).await {
            Ok(Some(bytes)) => match serde_json::from_slice::<VirtualManifest>(&bytes) {
                Ok(manifest) if manifest.virtual_id == virtual_id
                    && manifest.schema_version == VIRTUAL_MANIFEST_SCHEMA_VERSION => {
                    entries.push((manifest.created_at_ms, manifest.fingerprint, metadata.key));
                }
                _ => entries.push((0, String::new(), metadata.key)),
            },
            _ => entries.push((0, String::new(), metadata.key)),
        }
    }
    entries.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    // The write that triggered this prune must remain even when two manifests
    // were created in the same millisecond or clocks are coarse.
    if let Some(protected) = protected
        && let Some(position) = entries.iter().position(|(_, _, key)| key == protected)
    {
        let entry = entries.remove(position);
        entries.insert(0, entry);
    }
    let mut deleted = 0usize;
    for (_, _, key) in entries.into_iter().skip(keep) {
        ObjectStore::delete(store, &key).await?;
        deleted += 1;
    }
    Ok(deleted)
}

async fn store_via_writer(env: &Env, key: &ObjectKey, manifest: &VirtualManifest) -> Result<()> {
    let service = env.service(crate::composition::WRITER_SERVICE_BINDING).map_err(platform)?;
    let mut init = worker::RequestInit::new();
    init.with_method(Method::Post);
    let headers = worker::Headers::new();
    headers.set("content-type", "application/json").map_err(platform)?;
    let required = env.var("NAROU_AUTH_REQUIRED").map(|value| value.to_string()).unwrap_or_else(|_| "true".to_string());
    if !required.eq_ignore_ascii_case("false") {
        let token = crate::secrets::value(env, "NAROU_ADMIN_TOKEN").await
            .ok_or_else(|| platform("writer admin token missing"))?;
        headers.set("authorization", &format!("Bearer {token}")).map_err(platform)?;
    }
    init.with_headers(headers);
    let body = serde_json::json!({"key": key.as_ref(), "manifest": manifest});
    init.with_body(Some(worker::wasm_bindgen::JsValue::from_str(&body.to_string())));
    let request = Request::new_with_init(&format!("https://narou-writer.invalid{CONTROL_PATH}"), &init)
        .map_err(platform)?;
    let mut response = service.fetch_request(request).await.map_err(platform)?;
    if response.status_code() != 200 {
        let detail = response.text().await.unwrap_or_default();
        return Err(platform(format!("virtual manifest store rejected ({}): {}", response.status_code(), detail.chars().take(500).collect::<String>())));
    }
    Ok(())
}

/// Writer-side control endpoint for reader-originated manifest writes.
pub(crate) async fn handle_store(mut req: Request, env: Env) -> worker::Result<Response> {
    if crate::worker_role::is_reader(&env)? {
        return Response::error("virtual manifest cache writes run on the writer", 403);
    }
    if req.method() != Method::Post {
        return Response::error("Method Not Allowed", 405);
    }
    if let Some(response) = crate::auth_failure(&req, &env).await {
        return response;
    }
    let body: serde_json::Value = match req.json().await {
        Ok(body) => body,
        Err(_) => return Response::error("invalid virtual manifest body", 400),
    };
    let key_text = body.get("key").and_then(|value| value.as_str()).unwrap_or("");
    let mut manifest: VirtualManifest = match body.get("manifest").cloned()
        .ok_or_else(|| platform("virtual manifest missing"))
        .and_then(|value| serde_json::from_value(value).map_err(platform)) {
        Ok(manifest) => manifest,
        Err(_) => return Response::error("invalid virtual manifest", 400),
    };
    if manifest.schema_version != VIRTUAL_MANIFEST_SCHEMA_VERSION {
        return Response::error("unsupported virtual manifest schema", 400);
    }
    let key = match cache_key(manifest.virtual_id, &manifest.fingerprint) {
        Ok(key) => key,
        Err(_) => return Response::error("invalid virtual manifest fingerprint", 400),
    };
    if key.as_ref() != key_text {
        return Response::error("virtual manifest key mismatch", 400);
    }
    manifest.created_at_ms = now_ms();
    let store = match crate::s3_store::store_from_env(&env, crate::budget::SubrequestBudget::new()).await {
        Ok(store) => store,
        Err(error) => return Response::error(format!("virtual manifest store unavailable: {error}"), 503),
    };
    if let Err(error) = write_and_prune(&store, &key, &manifest).await {
        return Response::error(format!("virtual manifest write failed: {error}"), 500);
    }
    Response::from_json(&serde_json::json!({"ok": true}))
}
