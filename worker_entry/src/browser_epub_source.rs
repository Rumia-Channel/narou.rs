//! Browser EPUB source lane: build a schema-2 plan that renders the
//! converted text from raw TOC + section inputs in the browser wasm engine.
//!
//! Used whenever the cached converted-text lane cannot serve the request:
//! virtual novels, a saved custom EPUB order, `convert.keep-txt` off, or a
//! missing/non-S3 `novel.txt`. Resolution mirrors the Worker server-side
//! lanes exactly (`convert_only` / `convert_ordered_epub` / virtual `load`):
//! settings come from the per-novel `setting.ini` + `replace.txt` +
//! `converter.yaml`, sections are the raw stored YAML bodies verified
//! against their TOC generation, and illustrations are discovered from the
//! stored listing, the illustration index and the raw section references.
//! Anything that exists but cannot be presigned (legacy D1 rows, transfer
//! references to a non-S3 backend) falls back to the server-side EPUB path
//! with a structured reason instead of failing the request.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::SecondsFormat;
use narou_rs::application::browser_epub::{
    BrowserEpubEngine, BrowserEpubInput, BrowserEpubNovel, BrowserEpubPlan,
    BrowserEpubPlanResponse, BrowserEpubRenderSource, BrowserEpubSectionInput,
    BrowserEpubVirtualMember, BrowserEpubVirtualTransform, BROWSER_EPUB_MAX_ILLUSTRATIONS,
    BROWSER_EPUB_SCHEMA_VERSION, BROWSER_EPUB_URL_TTL_SECONDS,
};
use narou_rs::application::novel_access::{NovelAccess, NovelReadScope};
use narou_rs::converter::ini::IniData;
use narou_rs::converter::settings::{parse_replace_patterns, NovelSettings};
use narou_rs::db::NovelRecord;
use narou_rs::downloader::persistence::{
    deserialize_section, section_matches_generation, PersistenceService,
};
use narou_rs::platform::{NovelObjectKeys, ObjectEncoding, ObjectKey, ObjectPrefix};
use worker::{Env, Response, Result};

use crate::d1_object_store::{D1ObjectStore, TransferReference};
use crate::epub_stream::{
    browser_epub_options, browser_epub_plan_json, browser_input, collect_stored_illustrations,
    non_empty, resolve_illustration_inputs, IllustrationLookup, StoredIllustrations,
};
use crate::{epub_download_filename, epub_image_key, load_illustration_index, stream_error};

const SECTIONS_NOT_S3: &str = "sections_not_s3";
const ILLUSTRATIONS_NOT_S3: &str = "illustrations_not_s3";
const SECTION_MISSING: &str = "section_missing";
const SECTION_CHANGED: &str = "section_changed";
const TOC_MISSING: &str = "toc_missing";
const ILLUSTRATION_LIMIT: &str = "illustration_limit";

/// Raw-section prefetch window. The lease/store caps each response at the
/// byte budget and may return a shorter prefix, so callers advance by the
/// returned count instead of assuming all requested keys were consumed.
const SOURCE_SECTION_BATCH_KEYS: usize = 64;
const SOURCE_SECTION_BATCH_BYTES: u64 = 4 * 1024 * 1024;

type LocalMap = HashMap<String, serde_yaml::Value>;

/// Source-lane plan entry point. The caller has already applied the global
/// browser-EPUB toggle and resolved the engine/expiry; `access` holds the
/// novel read lease and `scope` is the shared multi-novel read scope (used
/// only as the base for the virtual-lane clone).
pub(crate) async fn browser_epub_source_plan(
    env: &Env,
    services: &crate::composition::ReadServices,
    access: &mut NovelAccess,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    is_virtual: bool,
    order: Option<&narou_rs::application::epub_order::SavedOrder>,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
    expires_at: &str,
) -> Result<Response> {
    let d1 = D1ObjectStore::new(services.db.clone());
    let (settings, converter_yaml) = source_settings(access, record, keys, local_map).await?;
    if is_virtual {
        virtual_source_plan(env, services, &d1, scope, record, keys, &settings, converter_yaml, order, local_map, global_map, engine, expires_at).await
    } else {
        normal_source_plan(services, &d1, access, record, keys, &settings, converter_yaml, order, local_map, global_map, engine, expires_at).await
    }
}

/// Per-novel conversion inputs exactly like `ConvertService::convert_inner`:
/// `setting.ini` for the record's own namespace, `replace.txt` patterns and
/// the raw `converter.yaml`, with the fresh local settings map.
async fn source_settings(
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    local_map: &LocalMap,
) -> Result<(NovelSettings, Option<String>)> {
    let converter_key = ObjectKey::try_new(format!("{}/converter.yaml", keys.prefix())).map_err(stream_error)?;
    let controls = [keys.setting(), keys.replace(), converter_key];
    // Mirror ConvertService::conversion_inputs: share admission checks and
    // transfer resolution for the three small controls, then read any suffix
    // left past the byte budget through the lease.
    let mut prefetched = {
        let lease = access.read().map_err(stream_error)?;
        lease.read_small_many(&controls, narou_rs::platform::staging::ASSET_CHUNK_BYTES as u64).await.map_err(stream_error)?
    }.into_iter();
    let ini_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read().map_err(stream_error)?.read_small(&controls[0]).await.map_err(stream_error)?,
    };
    let replace_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read().map_err(stream_error)?.read_small(&controls[1]).await.map_err(stream_error)?,
    };
    let yaml_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read().map_err(stream_error)?.read_small(&controls[2]).await.map_err(stream_error)?,
    };
    let ini = ini_bytes.map_or_else(IniData::new, |bytes| IniData::load(&String::from_utf8_lossy(&bytes)));
    let settings = build_source_settings(record, &ini, replace_bytes.as_deref(), local_map);
    let converter_yaml = yaml_bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    Ok((settings, converter_yaml))
}

fn build_source_settings(
    record: &NovelRecord,
    ini: &IniData,
    replace: Option<&[u8]>,
    local_map: &LocalMap,
) -> NovelSettings {
    let mut settings = NovelSettings::from_sources(
        Some(record.id),
        &record.title,
        &record.author,
        ini,
        local_map,
        false,
        false,
    );
    if let Some(bytes) = replace {
        settings.replace_patterns = parse_replace_patterns(&String::from_utf8_lossy(bytes));
    }
    settings
}

/// A transfer-reference row wins over every ordinary tier. Only an `s3`
/// backend can be presigned; `d1`/`deleted` (and anything else) cannot.
fn section_backend_fallback(backend: &str) -> Option<&'static str> {
    if backend == "s3" { None } else { Some(SECTIONS_NOT_S3) }
}

/// Resolve one raw section input from prefetched references: transfer
/// reference first, then the `content_objects` row. No legacy D1 fallback
/// is presignable, so anything else is `sections_not_s3`.
fn section_input_from(
    services: &crate::composition::ReadServices,
    key: &ObjectKey,
    transfer: Option<&TransferReference>,
    content: Option<&crate::content_store::ContentObjectReference>,
    expires_at: &str,
) -> std::result::Result<BrowserEpubInput, &'static str> {
    if let Some(row) = transfer {
        if let Some(reason) = section_backend_fallback(&row.backend) { return Err(reason); }
        let Some(s3) = &services.s3_presign else { return Err(SECTIONS_NOT_S3); };
        let url = s3.presign_storage_key(&row.blob_key, BROWSER_EPUB_URL_TTL_SECONDS);
        return Ok(browser_input(key, "section", url, row.size, row.size, "none", 0, non_empty(row.sha256.clone()), expires_at));
    }
    let Some(reference) = content else { return Err(SECTIONS_NOT_S3); };
    let Some(s3) = &services.s3_presign else { return Err(SECTIONS_NOT_S3); };
    let encoding = match ObjectEncoding::parse(&reference.encoding) {
        Ok(encoding) => encoding.as_str().to_string(),
        Err(_) => return Err(SECTIONS_NOT_S3),
    };
    let url = s3.presign_storage_key(&reference.blob_key, BROWSER_EPUB_URL_TTL_SECONDS);
    Ok(browser_input(key, "section", url, reference.size, reference.stored_size, &encoding, reference.crc32, non_empty(reference.sha256.clone()), expires_at))
}

/// Batch-resolve transfer references and `content_objects` rows for the
/// section keys (100/90-key IN chunks inside the stores).
async fn section_references(
    services: &crate::composition::ReadServices,
    d1: &D1ObjectStore,
    keys: &[ObjectKey],
) -> Result<(HashMap<String, TransferReference>, HashMap<String, crate::content_store::ContentObjectReference>)> {
    let transfers = d1.transfer_references_many(keys).await.map_err(stream_error)?;
    let contents = match &services.s3_presign {
        Some(s3) => crate::content_store::ContentStore::new(services.db.clone(), s3.clone(), s3.clone())
            .content_object_references_many(keys).await.map_err(stream_error)?,
        None => HashMap::new(),
    };
    Ok((transfers, contents))
}

/// Append one candidate, remembering its first position; a later raw
/// reference upgrades the provenance without moving it.
fn add_candidate(
    candidates: &mut Vec<(ObjectKey, bool)>,
    positions: &mut HashMap<String, usize>,
    key: ObjectKey,
    referenced: bool,
) {
    let key_string = key.as_ref().to_string();
    if let Some(&index) = positions.get(&key_string) {
        if referenced { candidates[index].1 = true; }
        return;
    }
    positions.insert(key_string, candidates.len());
    candidates.push((key, referenced));
}

struct SourceParts {
    inputs: Vec<BrowserEpubInput>,
    sections: Vec<BrowserEpubSectionInput>,
    toc: serde_json::Value,
    virtual_members: Vec<BrowserEpubVirtualMember>,
    illustration_sources: BTreeMap<String, String>,
    illustration_index: Option<serde_json::Value>,
    stored_illustrations: Vec<String>,
    cover_image: Option<String>,
}

fn finish_source_plan(
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    parts: SourceParts,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
) -> Result<Response> {
    let filename = epub_download_filename(record, settings, local_map);
    let options = browser_epub_options(record, settings, parts.cover_image.as_deref(), local_map, global_map);
    let SourceParts {
        inputs, sections, toc, virtual_members, illustration_sources,
        illustration_index, stored_illustrations, cover_image,
    } = parts;
    browser_epub_plan_json(BrowserEpubPlanResponse::supported(BrowserEpubPlan {
        schema_version: BROWSER_EPUB_SCHEMA_VERSION,
        engine,
        novel: BrowserEpubNovel {
            id: record.id,
            revision: record.last_update.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            title: record.title.clone(),
            author: record.author.clone(),
            filename,
        },
        options,
        illustration_index,
        stored_illustrations,
        cover_image,
        object_prefix: keys.prefix().as_ref().to_owned(),
        inputs,
        max_images: BROWSER_EPUB_MAX_ILLUSTRATIONS,
        url_ttl_seconds: BROWSER_EPUB_URL_TTL_SECONDS,
        source: Some(BrowserEpubRenderSource {
            record: serde_json::to_value(record).map_err(stream_error)?,
            settings: serde_json::to_value(settings).map_err(stream_error)?,
            converter_yaml,
            toc,
            sections,
            virtual_members,
        }),
        illustration_sources,
    }))
}

/// Ordinary novel: final TOC (custom order applied when the sidecar is
/// custom; a reset/empty sidecar renders the original order like
/// `convert_only`), raw sections in that order, and a superset of
/// illustration candidates. Headings are overridden only for a custom
/// order, exactly like `stream_reordered_snapshot`.
async fn normal_source_plan(
    services: &crate::composition::ReadServices,
    d1: &D1ObjectStore,
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    order: Option<&narou_rs::application::epub_order::SavedOrder>,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
    expires_at: &str,
) -> Result<Response> {
    let persistence = PersistenceService::new(services.objects.clone());
    let toc = {
        let lease = access.read().map_err(stream_error)?;
        persistence.load_toc(lease, keys).await.map_err(stream_error)?
    };
    let Some(mut toc) = toc else {
        return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(TOC_MISSING));
    };
    if toc.subtitles.is_empty() {
        return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_MISSING));
    }
    let custom = order.is_some_and(|o| o.is_custom());
    if let Some(order) = order.filter(|o| o.is_custom()) {
        order.apply(record.id, &mut toc.subtitles, |_, _| {});
    }
    let index = {
        let lease = access.read().map_err(stream_error)?;
        load_illustration_index(lease, keys).await.map_err(stream_error)?
    };
    let mut section_keys: Vec<ObjectKey> = Vec::with_capacity(toc.subtitles.len());
    let mut raw_refs: Vec<String> = Vec::new();
    let mut seen_refs: HashSet<String> = HashSet::new();
    let mut offset = 0usize;
    while offset < toc.subtitles.len() {
        let end = (offset + SOURCE_SECTION_BATCH_KEYS).min(toc.subtitles.len());
        let batch = &toc.subtitles[offset..end];
        let canonical: Vec<ObjectKey> = batch.iter()
            .map(|subtitle| keys.section(&subtitle.index, &subtitle.file_subtitle)).collect();
        let mut loaded = {
            let lease = access.read().map_err(stream_error)?;
            lease.read_small_many(&canonical, SOURCE_SECTION_BATCH_BYTES).await.map_err(stream_error)?
        };
        if loaded.is_empty() || loaded.len() > canonical.len() {
            return Err(stream_error("leased section batch returned an invalid result length"));
        }
        let consumed = loaded.len();
        for (position, canonical_bytes) in loaded.drain(..).enumerate() {
            let subtitle = &batch[position];
            let (bytes, actual_key) = match canonical_bytes {
                Some(bytes) => (bytes, canonical[position].clone()),
                None => {
                    let mut found = None;
                    for fallback in keys.legacy_section_fallbacks(&subtitle.index, &subtitle.file_subtitle) {
                        let lease = access.read().map_err(stream_error)?;
                        if let Some(bytes) = lease.read_small(&fallback).await.map_err(stream_error)? {
                            found = Some((bytes, fallback));
                            break;
                        }
                    }
                    match found {
                        Some(found) => found,
                        None => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_MISSING)),
                    }
                }
            };
            let section = match deserialize_section(&bytes) {
                Ok(section) => section,
                Err(_) => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_CHANGED)),
            };
            if !section_matches_generation(&section, subtitle) {
                return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_CHANGED));
            }
            for text in [&section.element.introduction, &section.element.body, &section.element.postscript] {
                for reference in narou_rs::illustration_refs::collect(text) {
                    if seen_refs.insert(reference.clone()) { raw_refs.push(reference); }
                }
            }
            section_keys.push(actual_key);
        }
        offset += consumed;
    }
    let (transfers, contents) = section_references(services, d1, &section_keys).await?;
    let mut inputs: Vec<BrowserEpubInput> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sections: Vec<BrowserEpubSectionInput> = Vec::with_capacity(section_keys.len());
    for key in &section_keys {
        sections.push(BrowserEpubSectionInput {
            input_key: key.as_ref().to_string(),
            override_headings: custom,
            virtual_transform: None,
        });
        if !seen_keys.insert(key.as_ref().to_string()) { continue; }
        match section_input_from(services, key, transfers.get(key.as_ref()), contents.get(key.as_ref()), expires_at) {
            Ok(input) => inputs.push(input),
            Err(reason) => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(reason)),
        }
    }
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
    let (names, cover) = match collect_stored_illustrations(services, keys, &illust_prefix, false, settings.enable_illust).await? {
        StoredIllustrations::OverBudget => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT)),
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    // Candidate superset: the stored listing (+ cover), every illustration
    // index filename, and every raw section reference mapped through the
    // shared virtual-book `image_key`. Missing candidates are omitted;
    // existing-but-unpresignable candidates fail only when a raw section
    // actually references them (a merely listed/indexed legacy object
    // must not block the plan).
    let empty_sources: BTreeMap<String, ObjectKey> = BTreeMap::new();
    let mut candidates: Vec<(ObjectKey, bool)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for name in &names {
        if let Ok(key) = epub_image_key(keys, &empty_sources, name) {
            add_candidate(&mut candidates, &mut positions, key.into_owned(), false);
        }
    }
    if let Some(index) = &index {
        for filename in index.filenames() {
            if let Ok(key) = keys.illustration(&filename) {
                add_candidate(&mut candidates, &mut positions, key, false);
            }
        }
    }
    for reference in &raw_refs {
        if let Some(key) = narou_rs::application::virtual_book::image_key(keys, index.as_ref(), reference) {
            add_candidate(&mut candidates, &mut positions, key, true);
        }
    }
    let candidate_keys: Vec<ObjectKey> = candidates.iter().map(|(key, _)| key.clone()).collect();
    let resolved = resolve_illustration_inputs(services, d1, &candidate_keys, expires_at, true).await?;
    let mut illustration_inputs = 0usize;
    for ((_, referenced), state) in candidates.into_iter().zip(resolved) {
        match state {
            IllustrationLookup::Missing | IllustrationLookup::Tombstone => continue,
            IllustrationLookup::Ready(input) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT));
                }
                inputs.push(input);
                illustration_inputs += 1;
            }
            IllustrationLookup::Unavailable(_) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT));
                }
                if referenced {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATIONS_NOT_S3));
                }
            }
        }
    }
    let illustration_index = index.as_ref().and_then(|value| serde_json::to_value(value).ok());
    finish_source_plan(record, keys, settings, converter_yaml, SourceParts {
        inputs,
        sections,
        toc: serde_json::to_value(&toc).map_err(stream_error)?,
        virtual_members: Vec::new(),
        illustration_sources: BTreeMap::new(),
        illustration_index,
        stored_illustrations: names,
        cover_image: cover.map(str::to_owned),
    }, local_map, global_map, engine)
}

/// Map a virtual discovery failure to the structured plan fallback the
/// client understands (it then uses the server-side EPUB path, which
/// surfaces the underlying error itself).
fn virtual_plan_fallback(error: &narou_rs::error::NarouError) -> &'static str {
    use narou_rs::error::NarouError;
    match error {
        NarouError::NotFound(_) | NarouError::InvalidTarget(_) => SECTION_MISSING,
        _ => SECTION_CHANGED,
    }
}

/// Virtual novel: discovery (member TOCs/sections, alias assignment, EPUB
/// order) runs server-side in core `load_plan`; this lane only resolves
/// the resulting logical keys to presigned S3 inputs. Section transforms
/// carry the synthetic index/href/chapter and per-member image aliases.
async fn virtual_source_plan(
    env: &Env,
    services: &crate::composition::ReadServices,
    d1: &D1ObjectStore,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    order: Option<&narou_rs::application::epub_order::SavedOrder>,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
    expires_at: &str,
) -> Result<Response> {
    let groups = crate::virtual_novels::load_from_env(env).await.map_err(stream_error)?;
    let Some(member_ids) = groups.get(record.id) else {
        return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("virtual_not_supported"));
    };
    let member_ids: Vec<i64> = member_ids.to_vec();
    let persistence = PersistenceService::new(services.objects.clone());
    // Schema-3 fast lane: member order can be planned from TOCs/metadata and
    // presigned inputs without reading every section body on the Worker. A
    // custom interleaving order or any legacy/non-S3 input falls back to the
    // discovery lane below.
    if let Some(response) = virtual_metadata_plan(
        env, services, d1, scope, record, keys, settings, converter_yaml.clone(), &member_ids,
        order, local_map, global_map, engine.clone(), expires_at,
    ).await? {
        return Ok(response);
    }
    let plan = match narou_rs::application::virtual_book::load_plan(
        scope.clone(), record, &member_ids, services.novels.as_ref(), &persistence, order,
    ).await {
        Ok(plan) => plan,
        Err(error) => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(virtual_plan_fallback(&error))),
    };
    if plan.sections.is_empty() {
        return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_MISSING));
    }
    let section_keys: Vec<ObjectKey> = plan.sections.iter().map(|section| section.key.clone()).collect();
    let (transfers, contents) = section_references(services, d1, &section_keys).await?;
    let mut inputs: Vec<BrowserEpubInput> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sections: Vec<BrowserEpubSectionInput> = Vec::with_capacity(plan.sections.len());
    for section in &plan.sections {
        sections.push(BrowserEpubSectionInput {
            input_key: section.key.as_ref().to_string(),
            override_headings: false,
            virtual_transform: Some(BrowserEpubVirtualTransform {
                member_index: section.member_index,
                index: section.index.clone(),
                href: section.href.clone(),
                chapter: section.chapter.clone(),
            }),
        });
        if !seen_keys.insert(section.key.as_ref().to_string()) { continue; }
        match section_input_from(services, &section.key, transfers.get(section.key.as_ref()), contents.get(section.key.as_ref()), expires_at) {
            Ok(input) => inputs.push(input),
            Err(reason) => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(reason)),
        }
    }
    let illustration_sources: BTreeMap<String, String> = plan.illustrations.iter()
        .map(|(alias, key)| (alias.clone(), key.as_ref().to_string())).collect();
    let mut images: Vec<ObjectKey> = Vec::new();
    let mut seen_images: HashSet<String> = HashSet::new();
    for key in plan.illustrations.values() {
        if seen_images.insert(key.as_ref().to_string()) { images.push(key.clone()); }
    }
    let resolved = resolve_illustration_inputs(services, d1, &images, expires_at, true).await?;
    let mut illustration_inputs = 0usize;
    for state in resolved {
        match state {
            IllustrationLookup::Missing | IllustrationLookup::Tombstone => continue,
            IllustrationLookup::Ready(input) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT));
                }
                inputs.push(input);
                illustration_inputs += 1;
            }
            IllustrationLookup::Unavailable(_) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT));
                }
                return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATIONS_NOT_S3));
            }
        }
    }
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
    let (names, cover) = match collect_stored_illustrations(services, keys, &illust_prefix, true, settings.enable_illust).await? {
        StoredIllustrations::OverBudget => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT)),
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    let virtual_members = plan.members.iter()
        .map(|member| BrowserEpubVirtualMember {
            id: member.id,
            aliases: member.aliases.clone(),
            dynamic_aliases: false,
            sitename: String::new(),
            file_title: String::new(),
            use_subdirectory: false,
            illustration_index: None,
        })
        .collect();
    finish_source_plan(record, keys, settings, converter_yaml, SourceParts {
        inputs,
        sections,
        toc: serde_json::to_value(&plan.toc).map_err(stream_error)?,
        virtual_members,
        illustration_sources,
        illustration_index: None,
        stored_illustrations: names,
        cover_image: cover.map(str::to_owned),
    }, local_map, global_map, engine)
}

/// Schema-3 metadata-only virtual plan with an immutable S3 manifest cache.
/// Returns `Ok(None)` when the caller must use the discovery lane (custom
/// order, legacy/non-S3 section rows, missing metadata digest, or too many
/// illustration candidates).
#[allow(clippy::too_many_arguments)]
async fn virtual_metadata_plan(
    env: &Env,
    services: &crate::composition::ReadServices,
    d1: &D1ObjectStore,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    member_ids: &[i64],
    order: Option<&narou_rs::application::epub_order::SavedOrder>,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
    expires_at: &str,
) -> Result<Option<Response>> {
    let persistence = PersistenceService::new(services.objects.clone());
    let cache = match crate::virtual_manifest_cache::fingerprint(
        &services.db, services.novels.as_ref(), record, member_ids, order,
    ).await {
        Ok(Some(fingerprint)) => crate::virtual_manifest_cache::cache_key(record.id, &fingerprint)
            .ok().map(|key| (fingerprint, key)),
        _ => None,
    };
    if let Some((fingerprint, key)) = &cache
        && let Some(manifest) = crate::virtual_manifest_cache::read(services, key).await
        && manifest.schema_version == narou_rs::application::virtual_book::VIRTUAL_MANIFEST_SCHEMA_VERSION
        && manifest.virtual_id == record.id
        && manifest.fingerprint == fingerprint.as_str()
        && let Ok(metadata) = manifest.into_plan()
        && let Some(response) = virtual_plan_response_from_metadata(
            services, d1, &metadata, record, keys, settings, converter_yaml.clone(),
            local_map, global_map, engine.clone(), expires_at,
        ).await?
    {
        return Ok(Some(response));
    }
    let metadata = match narou_rs::application::virtual_book::load_browser_plan_metadata(
        scope, record, member_ids, services.novels.as_ref(), &persistence, order,
    ).await {
        Ok(Some(metadata)) => metadata,
        _ => return Ok(None),
    };
    let response = virtual_plan_response_from_metadata(
        services, d1, &metadata, record, keys, settings, converter_yaml,
        local_map, global_map, engine, expires_at,
    ).await?;
    if response.is_some() && let Some((fingerprint, key)) = cache {
        let manifest = narou_rs::application::virtual_book::VirtualManifest::from_plan(
            record.id, fingerprint, &metadata,
        );
        // Cache population is best-effort; a read never fails because the
        // writer-side manifest store is unavailable.
        let _ = crate::virtual_manifest_cache::store(env, services, &key, &manifest).await;
    }
    Ok(response)
}

#[allow(clippy::too_many_arguments)]
async fn virtual_plan_response_from_metadata(
    services: &crate::composition::ReadServices,
    d1: &D1ObjectStore,
    metadata: &narou_rs::application::virtual_book::BrowserVirtualPlan,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    local_map: &LocalMap,
    global_map: &LocalMap,
    engine: BrowserEpubEngine,
    expires_at: &str,
) -> Result<Option<Response>> {
    if metadata.sections.is_empty() {
        return Ok(Some(browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(SECTION_MISSING))?));
    }
    let mut candidate_keys: Vec<ObjectKey> = Vec::new();
    let mut seen_candidates: HashSet<String> = HashSet::new();
    for member in &metadata.members {
        for key in &member.candidates {
            if seen_candidates.insert(key.as_ref().to_string()) { candidate_keys.push(key.clone()); }
        }
    }
    if candidate_keys.len() > BROWSER_EPUB_MAX_ILLUSTRATIONS {
        return Ok(None);
    }
    let section_keys: Vec<ObjectKey> = metadata.sections.iter().map(|section| section.key.clone()).collect();
    let (transfers, contents) = section_references(services, d1, &section_keys).await?;
    let mut inputs: Vec<BrowserEpubInput> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sections: Vec<BrowserEpubSectionInput> = Vec::with_capacity(metadata.sections.len());
    for section in &metadata.sections {
        sections.push(BrowserEpubSectionInput {
            input_key: section.key.as_ref().to_string(),
            override_headings: false,
            virtual_transform: Some(BrowserEpubVirtualTransform {
                member_index: section.member_index,
                index: section.index.clone(),
                href: section.href.clone(),
                chapter: section.chapter.clone(),
            }),
        });
        if !seen_keys.insert(section.key.as_ref().to_string()) { continue; }
        match section_input_from(services, &section.key, transfers.get(section.key.as_ref()), contents.get(section.key.as_ref()), expires_at) {
            Ok(input) => {
                // Metadata-only planning is allowed only when every section
                // has a committed SHA-256 that wasm verifies after fetching.
                if input.sha256.is_none() { return Ok(None); }
                inputs.push(input);
            }
            Err(_) => return Ok(None),
        }
    }
    let resolved = resolve_illustration_inputs(services, d1, &candidate_keys, expires_at, false).await?;
    for state in resolved {
        if let IllustrationLookup::Ready(input) = state { inputs.push(input); }
    }
    let mut virtual_members: Vec<BrowserEpubVirtualMember> = Vec::with_capacity(metadata.members.len());
    for member in &metadata.members {
        let illustration_index = member.illustration_index.as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(stream_error)?;
        virtual_members.push(BrowserEpubVirtualMember {
            id: member.id,
            aliases: BTreeMap::new(),
            dynamic_aliases: true,
            sitename: member.sitename.clone(),
            file_title: member.file_title.clone(),
            use_subdirectory: member.use_subdirectory,
            illustration_index,
        });
    }
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
    let (names, cover) = match collect_stored_illustrations(services, keys, &illust_prefix, true, settings.enable_illust).await? {
        StoredIllustrations::OverBudget => return Ok(Some(browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(ILLUSTRATION_LIMIT))?)),
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    let response = finish_source_plan(record, keys, settings, converter_yaml, SourceParts {
        inputs,
        sections,
        toc: serde_json::to_value(&metadata.toc).map_err(stream_error)?,
        virtual_members,
        illustration_sources: BTreeMap::new(),
        illustration_index: None,
        stored_illustrations: names,
        cover_image: cover.map(str::to_owned),
    }, local_map, global_map, engine)?;
    Ok(Some(response))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> NovelRecord {
        NovelRecord {
            id: 1, author: "作者".into(), title: "題".into(), file_title: "題".into(),
            toc_url: "https://example.com/1".into(), sitename: "site".into(), novel_type: 0,
            end: false, last_update: chrono::Utc::now(), new_arrivals_date: None,
            use_subdirectory: false, general_firstup: None, novelupdated_at: None,
            general_lastup: None, last_mail_date: None, tags: Vec::new(), ncode: None,
            domain: None, general_all_no: None, length: None, suspend: false, is_narou: false,
            last_check_date: None, convert_failure: false, requires_login: false,
            login_session: None, extra_fields: Default::default(),
        }
    }

    #[test]
    fn section_backend_only_signs_s3() {
        assert_eq!(section_backend_fallback("s3"), None);
        assert_eq!(section_backend_fallback("d1"), Some(SECTIONS_NOT_S3));
        assert_eq!(section_backend_fallback("deleted"), Some(SECTIONS_NOT_S3));
        assert_eq!(section_backend_fallback(""), Some(SECTIONS_NOT_S3));
    }

    #[test]
    fn source_settings_apply_replace_patterns_like_convert_inner() {
        let record = record();
        let ini = IniData::new();
        let local = HashMap::new();
        let settings = build_source_settings(&record, &ini, Some("a\tb\n; comment\n".as_bytes()), &local);
        assert_eq!(settings.replace_patterns, vec![("a".to_string(), "b".to_string())]);
        let plain = build_source_settings(&record, &ini, None, &local);
        assert!(plain.replace_patterns.is_empty());
    }

    #[test]
    fn candidate_dedupe_upgrades_referenced_provenance() {
        let mut candidates: Vec<(ObjectKey, bool)> = Vec::new();
        let mut positions = HashMap::new();
        let key = || ObjectKey::try_new("novels/site/book/挿絵/a.png").unwrap();
        add_candidate(&mut candidates, &mut positions, key(), false);
        add_candidate(&mut candidates, &mut positions, key(), false);
        assert_eq!(candidates.len(), 1);
        assert!(!candidates[0].1);
        add_candidate(&mut candidates, &mut positions, key(), true);
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].1);
    }

    #[test]
    fn virtual_plan_errors_map_to_structured_reasons() {
        use narou_rs::error::NarouError;
        assert_eq!(virtual_plan_fallback(&NarouError::NotFound("x".into())), SECTION_MISSING);
        assert_eq!(virtual_plan_fallback(&NarouError::InvalidTarget("x".into())), SECTION_MISSING);
        assert_eq!(virtual_plan_fallback(&NarouError::Conversion("x".into())), SECTION_CHANGED);
    }
}
