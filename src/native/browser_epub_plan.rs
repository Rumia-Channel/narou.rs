//! Native browser EPUB conversion plans (schema 3 / WASM ABI 2).
//!
//! The Native server resolves the same plan contract the Cloudflare Worker
//! emits: cached converted-text lane, raw source lane (normal / custom EPUB
//! order / virtual novels) and schema-3 metadata-only virtual plans. All
//! storage inputs are presigned S3 GET URLs resolved through
//! [`PlanInputResolver`]; no input bytes are relayed by the server.
//!
//! Local (non-S3) storage is not supported and keeps returning the structured
//! `unsupported_platform` fallback. GPL engine assets are embedded only by
//! `--features lite` builds (`convert.browser-epub` OFF and non-GPL builds
//! never resolve presigned inputs).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;

use chrono::{Duration, SecondsFormat, Utc};
use futures::StreamExt;
use regex::Regex;

use crate::application::browser_epub::{
    BROWSER_EPUB_ABI_VERSION, BROWSER_EPUB_MAX_ILLUSTRATIONS, BROWSER_EPUB_SCHEMA_VERSION,
    BROWSER_EPUB_URL_TTL_SECONDS, BrowserEpubEngine, BrowserEpubInput, BrowserEpubNovel,
    BrowserEpubOptions, BrowserEpubPlan, BrowserEpubPlanResponse, BrowserEpubRenderSource,
    BrowserEpubSectionInput, BrowserEpubVirtualMember, BrowserEpubVirtualTransform,
    BrowserImageCompressOptions, FALLBACK_UNSUPPORTED_PLATFORM,
};
use crate::application::epub_order::SavedOrder;
use crate::application::novel_access::{NovelAccess, NovelReadScope};
use crate::application::virtual_book;
use crate::converter::ini::IniData;
use crate::converter::settings::{ImageRotation, NovelSettings, parse_replace_patterns};
use crate::db::NovelRecord;
use crate::downloader::persistence::{
    PersistenceService, deserialize_section, section_matches_generation,
};
use crate::error::{NarouError, Result};
use crate::illustration_store::IllustrationIndex;
use crate::platform::{
    AssetStore, NovelObjectKeys, NovelRepository, ObjectKey, ObjectListRequest, ObjectPrefix,
    ObjectStore,
};
use crate::virtual_novel::VirtualNovelMembers;

pub const FALLBACK_BROWSER_EPUB_DISABLED: &str = "browser_epub_disabled";
pub const FALLBACK_ENGINE_UNAVAILABLE: &str = "engine_unavailable";
pub const FALLBACK_S3_UNAVAILABLE: &str = "s3_unavailable";
pub const FALLBACK_TEXT_NOT_S3: &str = "text_not_s3";
pub const FALLBACK_SECTIONS_NOT_S3: &str = "sections_not_s3";
pub const FALLBACK_ILLUSTRATIONS_NOT_S3: &str = "illustrations_not_s3";
pub const FALLBACK_SECTION_MISSING: &str = "section_missing";
pub const FALLBACK_SECTION_CHANGED: &str = "section_changed";
pub const FALLBACK_TOC_MISSING: &str = "toc_missing";
pub const FALLBACK_VIRTUAL_NOT_SUPPORTED: &str = "virtual_not_supported";
pub const FALLBACK_ILLUSTRATION_LIMIT: &str = "illustration_limit";

/// Settings maps as stored by the Native settings store (`db::settings`).
pub type SettingMap = HashMap<String, serde_yaml::Value>;

const SOURCE_SECTION_BATCH_KEYS: usize = 64;
const SOURCE_SECTION_BATCH_BYTES: u64 = 4 * 1024 * 1024;
const SCAN_CHUNK_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Engine artifact identity
// ---------------------------------------------------------------------------

/// Build-time identity extracted from the generated GPL EPUB artifact manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpubArtifactIdentity {
    pub build_id: String,
    pub abi_version: u32,
    pub schema_version: u32,
    pub loader_sha256: String,
    pub wasm_sha256: String,
}

/// Parse an EPUB engine manifest (`target/epub-artifacts/manifest.json`).
///
/// Returns `None` for malformed manifests or a schema/ABI that does not match
/// this server's DTO contract, so callers fail closed with `engine_unavailable`.
pub fn artifact_identity_from_manifest(manifest_json: &str) -> Option<EpubArtifactIdentity> {
    let manifest: serde_json::Value = serde_json::from_str(manifest_json).ok()?;
    let build_id = manifest.get("build_id")?.as_str()?.trim().to_owned();
    if build_id.is_empty()
        || !build_id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let abi_version = u32::try_from(manifest.get("abi_version")?.as_u64()?).ok()?;
    let schema_version = u32::try_from(manifest.get("schema_version")?.as_u64()?).ok()?;
    if abi_version != BROWSER_EPUB_ABI_VERSION || schema_version != BROWSER_EPUB_SCHEMA_VERSION {
        return None;
    }
    let files = manifest.get("files")?.as_object()?;
    let loader = files.get("epub_wasm.js")?;
    let wasm = files.get("epub_wasm_bg.wasm")?;
    let loader_sha256 = loader.get("sha256")?.as_str()?.to_owned();
    let wasm_sha256 = wasm.get("sha256")?.as_str()?.to_owned();
    let is_digest = |value: &str| {
        value.len() == 64
            && value
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    if !is_digest(&loader_sha256) || !is_digest(&wasm_sha256) {
        return None;
    }
    Some(EpubArtifactIdentity {
        build_id,
        abi_version,
        schema_version,
        loader_sha256,
        wasm_sha256,
    })
}

/// Build the DTO engine descriptor for one request origin and manifest.
pub fn engine_for_origin_from_manifest(
    origin: &str,
    manifest_json: &str,
) -> Option<BrowserEpubEngine> {
    let identity = artifact_identity_from_manifest(manifest_json)?;
    let origin = origin.trim_end_matches('/');
    let build_id = &identity.build_id;
    Some(BrowserEpubEngine {
        build_id: identity.build_id.clone(),
        abi_version: identity.abi_version,
        schema_version: identity.schema_version,
        manifest_url: format!("{origin}/assets/epub-wasm/manifest.json?v={build_id}"),
        loader_url: format!("{origin}/assets/epub-wasm/epub_wasm.js?v={build_id}"),
        loader_sha256: identity.loader_sha256,
        wasm_url: format!("{origin}/assets/epub-wasm/epub_wasm_bg.wasm?v={build_id}"),
        wasm_sha256: identity.wasm_sha256,
    })
}

/// Artifact identity embedded in this GPL (`--features lite`) Native build.
pub fn embedded_artifact_identity() -> Option<EpubArtifactIdentity> {
    let manifest = crate::web::frontend::EPUB_ARTIFACT_MANIFEST?;
    artifact_identity_from_manifest(manifest)
}

/// Engine descriptor for this build and request origin, or `None` when this
/// is a non-GPL build (no embedded artifact) or the embedded manifest is not
/// compatible with the current schema/ABI.
pub fn embedded_engine_for_origin(origin: &str) -> Option<BrowserEpubEngine> {
    let manifest = crate::web::frontend::EPUB_ARTIFACT_MANIFEST?;
    engine_for_origin_from_manifest(origin, manifest)
}

// ---------------------------------------------------------------------------
// Input resolution abstraction (S3 presigning)
// ---------------------------------------------------------------------------

/// Metadata for one presigned browser input. The URL is short-lived and is
/// never logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedInputObject {
    pub url: String,
    /// Decoded/logical byte length.
    pub size: u64,
    /// Stored object byte length before decoding.
    pub stored_size: u64,
    /// `none` | `brotli` | `deflate`.
    pub encoding: String,
    pub crc32: Option<u32>,
    pub sha256: Option<String>,
}

/// Resolution outcome of one logical input key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputResolution {
    /// The key resolves to an S3 object with a presigned GET URL.
    Ready(PresignedInputObject),
    /// No stored object exists for the key.
    Missing,
    /// A canonical reference selects a non-S3 backend (for example `d1`).
    NotS3 { backend: String },
    /// S3 storage is not configured for this server.
    S3NotConfigured,
}

/// Storage port used by the plan builder. The production adapter is
/// `NativeStores::presigned_input_resolved`; tests inject a fake implementation.
pub trait PlanInputResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<InputResolution>> + Send + 'a>>;
}

impl PlanInputResolver for crate::native::object_store::NativeStores {
    fn resolve<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<InputResolution>> + Send + 'a>> {
        Box::pin(async move {
            let resolved = self.presigned_input_resolved(key, ttl_secs).await?;
            Ok(match resolved {
                crate::native::object_store::PresignedInput::Ready(object) => {
                    InputResolution::Ready(PresignedInputObject {
                        url: object.url,
                        size: object.size,
                        stored_size: object.stored_size,
                        encoding: object.encoding,
                        crc32: object.crc32,
                        sha256: object.sha256,
                    })
                }
                crate::native::object_store::PresignedInput::Missing => InputResolution::Missing,
                crate::native::object_store::PresignedInput::NotS3 { backend } => {
                    InputResolution::NotS3 { backend }
                }
                crate::native::object_store::PresignedInput::S3NotConfigured => {
                    InputResolution::S3NotConfigured
                }
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Plan builder
// ---------------------------------------------------------------------------

/// All storage and settings ports needed to build one plan response.
pub struct NativePlanRequest<'a> {
    pub objects: &'a std::sync::Arc<dyn ObjectStore>,
    pub assets: &'a std::sync::Arc<dyn AssetStore>,
    pub resolver: &'a dyn PlanInputResolver,
    pub repository: &'a dyn NovelRepository,
    pub virtual_members: &'a VirtualNovelMembers,
    pub local_map: &'a SettingMap,
    pub global_map: &'a SettingMap,
}

/// Build a browser EPUB plan for one existing novel record.
///
/// The caller has already applied the global `convert.browser-epub` toggle and
/// resolved the engine; an unknown record is reported by the caller as 404.
pub async fn build_plan_response(
    request: &NativePlanRequest<'_>,
    record: &NovelRecord,
    engine: BrowserEpubEngine,
) -> Result<BrowserEpubPlanResponse> {
    let expires_at = (Utc::now() + Duration::seconds(BROWSER_EPUB_URL_TTL_SECONDS as i64))
        .to_rfc3339_opts(SecondsFormat::AutoSi, true);
    let is_virtual = record
        .ncode
        .as_deref()
        .is_some_and(crate::virtual_novel::is_virtual_ncode);
    let keys = NovelObjectKeys::new(
        &record.sitename,
        &record.file_title,
        record.use_subdirectory,
    )?;
    let prefix = ObjectPrefix::from(keys.prefix().clone());
    let mut scope = NovelReadScope::new(request.objects, "browser-epub-plan");
    let lease = scope.lease_for(&prefix).await?;
    let mut access = NovelAccess::read_only(lease);
    let response = plan_with_access(
        request,
        &mut access,
        &mut scope,
        record,
        &keys,
        is_virtual,
        &engine,
        &expires_at,
    )
    .await;
    let _ = scope.release_leases().await;
    response
}

#[allow(clippy::too_many_arguments)]
async fn plan_with_access(
    request: &NativePlanRequest<'_>,
    access: &mut NovelAccess,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    is_virtual: bool,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<BrowserEpubPlanResponse> {
    let order = crate::application::epub_order::load(access.read()?, keys).await?;
    let keep_text = crate::setting_core::keep_converted_text(
        request.local_map,
        std::env::var("NAROU_RS_KEEP_TXT").ok().as_deref(),
        true,
    );
    // Cached lane only when it mirrors the server exactly AND the converted
    // text resolves to a presignable S3 input with a digest to scan.
    let cached_text = if !is_virtual && order.is_none() && keep_text {
        let text_key = keys.converted_text();
        match request
            .resolver
            .resolve(&text_key, BROWSER_EPUB_URL_TTL_SECONDS)
            .await?
        {
            InputResolution::Ready(object) if object.sha256.is_some() => Some((text_key, object)),
            _ => None,
        }
    } else {
        None
    };
    if let Some((text_key, text_object)) = cached_text {
        return cached_plan(
            request,
            access,
            record,
            keys,
            text_object,
            &text_key,
            &order,
            engine,
            expires_at,
        )
        .await;
    }
    browser_epub_source_plan(
        request,
        access,
        scope,
        record,
        keys,
        is_virtual,
        order.as_ref(),
        engine,
        expires_at,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn cached_plan(
    request: &NativePlanRequest<'_>,
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    text_object: PresignedInputObject,
    text_key: &ObjectKey,
    _order: &Option<SavedOrder>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<BrowserEpubPlanResponse> {
    let settings = load_novel_settings(access, record, keys, request.local_map).await?;
    let filename = epub_download_filename(record, &settings, request.local_map);
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref()))?;
    let index = load_illustration_index(access, keys).await?;
    let (mut names, cover) = match collect_stored_illustrations(
        request.objects,
        request.assets,
        keys,
        &illust_prefix,
        false,
        settings.enable_illust,
    )
    .await?
    {
        StoredIllustrations::OverBudget => {
            return Ok(BrowserEpubPlanResponse::unsupported(
                FALLBACK_ILLUSTRATION_LIMIT,
            ));
        }
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    let text_input = stamped(
        input_from_resolved(text_key, "text", text_object).map_err(|reason| {
            // Text input metadata was already validated by the caller.
            NarouError::Platform(format!("browser EPUB text input invalid: {reason}"))
        })?,
        expires_at,
    );
    let no_sources: BTreeMap<String, ObjectKey> = BTreeMap::new();
    let references = scan_converted_text_references(access, text_key, index.as_ref()).await?;
    let mut probed: HashSet<String> = HashSet::new();
    let mut pending: Vec<String> = Vec::new();
    for reference in references {
        if probe_should_stat(&reference, &names, &pending, &probed) {
            probed.insert(reference.clone());
            pending.push(reference);
        }
    }
    // Probe metadata in bounded groups, mirroring the Worker cached lane.
    for group in pending.chunks(4) {
        let mut results = Vec::with_capacity(group.len());
        for reference in group {
            let key = epub_image_key(keys, &no_sources, reference)?;
            results.push(request.assets.stat(&key).await?);
        }
        for (reference, stat) in group.iter().zip(results) {
            if stat.is_none() {
                continue;
            }
            if names.len() == BROWSER_EPUB_MAX_ILLUSTRATIONS {
                return Ok(BrowserEpubPlanResponse::unsupported(
                    FALLBACK_ILLUSTRATION_LIMIT,
                ));
            }
            names.push(reference.clone());
        }
    }
    drop(pending);
    let mut inputs = vec![text_input];
    let mut seen: HashSet<String> = HashSet::from([text_key.as_ref().to_string()]);
    let mut candidate_keys: Vec<ObjectKey> = Vec::new();
    let mut candidate_slots: Vec<bool> = Vec::with_capacity(names.len());
    for name in &names {
        let logical = epub_image_key(keys, &no_sources, name)?.into_owned();
        if seen.insert(logical.as_ref().to_string()) {
            candidate_keys.push(logical);
            candidate_slots.push(true);
        } else {
            candidate_slots.push(false);
        }
    }
    let resolved = resolve_illustration_inputs(request, &candidate_keys).await?;
    let mut resolved = resolved.into_iter();
    for is_new in candidate_slots {
        if inputs.len() > BROWSER_EPUB_MAX_ILLUSTRATIONS {
            return Ok(BrowserEpubPlanResponse::unsupported(
                FALLBACK_ILLUSTRATION_LIMIT,
            ));
        }
        if !is_new {
            continue;
        }
        match resolved.next().expect("illustration candidate state") {
            IllustrationLookup::Ready(input) => inputs.push(stamped(input, expires_at)),
            IllustrationLookup::Missing | IllustrationLookup::Tombstone => {
                return Ok(BrowserEpubPlanResponse::unsupported(
                    FALLBACK_ILLUSTRATIONS_NOT_S3,
                ));
            }
            IllustrationLookup::Unavailable(reason) => {
                return Ok(BrowserEpubPlanResponse::unsupported(reason));
            }
        }
    }
    let options = browser_epub_options(
        record,
        &settings,
        cover,
        request.local_map,
        request.global_map,
    );
    Ok(BrowserEpubPlanResponse::supported(BrowserEpubPlan {
        schema_version: BROWSER_EPUB_SCHEMA_VERSION,
        engine: engine.clone(),
        novel: BrowserEpubNovel {
            id: record.id,
            revision: record
                .last_update
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            title: record.title.clone(),
            author: record.author.clone(),
            filename,
        },
        options,
        illustration_index: index.and_then(|value| serde_json::to_value(&value).ok()),
        stored_illustrations: names,
        cover_image: cover.map(str::to_owned),
        object_prefix: keys.prefix().as_ref().to_owned(),
        inputs,
        max_images: BROWSER_EPUB_MAX_ILLUSTRATIONS,
        url_ttl_seconds: BROWSER_EPUB_URL_TTL_SECONDS,
        source: None,
        illustration_sources: BTreeMap::new(),
    }))
}

// ---------------------------------------------------------------------------
// Source lane (normal and virtual novels)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn browser_epub_source_plan(
    request: &NativePlanRequest<'_>,
    access: &mut NovelAccess,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    is_virtual: bool,
    order: Option<&SavedOrder>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<BrowserEpubPlanResponse> {
    let (settings, converter_yaml) =
        source_settings(access, record, keys, request.local_map).await?;
    if is_virtual {
        virtual_source_plan(
            request,
            scope,
            record,
            keys,
            &settings,
            converter_yaml,
            order,
            engine,
            expires_at,
        )
        .await
    } else {
        normal_source_plan(
            request,
            access,
            record,
            keys,
            &settings,
            converter_yaml,
            order,
            engine,
            expires_at,
        )
        .await
    }
}

/// Per-novel conversion inputs exactly like `ConvertService::convert_inner`:
/// `setting.ini` for the record's own namespace, `replace.txt` patterns and
/// the raw `converter.yaml`, with the fresh local settings map.
async fn source_settings(
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    local_map: &SettingMap,
) -> Result<(NovelSettings, Option<String>)> {
    let converter_key = ObjectKey::try_new(format!("{}/converter.yaml", keys.prefix()))?;
    let controls = [keys.setting(), keys.replace(), converter_key];
    let mut prefetched = {
        let lease = access.read()?;
        lease
            .read_small_many(
                &controls,
                crate::platform::staging::ASSET_CHUNK_BYTES as u64,
            )
            .await?
    }
    .into_iter();
    let ini_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read()?.read_small(&controls[0]).await?,
    };
    let replace_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read()?.read_small(&controls[1]).await?,
    };
    let yaml_bytes = match prefetched.next() {
        Some(bytes) => bytes,
        None => access.read()?.read_small(&controls[2]).await?,
    };
    let ini = ini_bytes.map_or_else(IniData::new, |bytes| {
        IniData::load(&String::from_utf8_lossy(&bytes))
    });
    let settings = build_source_settings(record, &ini, replace_bytes.as_deref(), local_map);
    let converter_yaml = yaml_bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    Ok((settings, converter_yaml))
}

fn build_source_settings(
    record: &NovelRecord,
    ini: &IniData,
    replace: Option<&[u8]>,
    local_map: &SettingMap,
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

/// Resolve one raw section input from a storage lookup. Only an S3 input can
/// be presigned; missing/non-S3 rows fall back with `sections_not_s3`.
fn section_input_from_resolved(
    key: &ObjectKey,
    resolution: InputResolution,
) -> std::result::Result<BrowserEpubInput, &'static str> {
    match resolution {
        InputResolution::Ready(object) => input_from_resolved(key, "section", object),
        InputResolution::Missing
        | InputResolution::NotS3 { .. }
        | InputResolution::S3NotConfigured => Err(FALLBACK_SECTIONS_NOT_S3),
    }
}

fn role_fallback(role: &str) -> &'static str {
    match role {
        "text" => FALLBACK_TEXT_NOT_S3,
        "section" => FALLBACK_SECTIONS_NOT_S3,
        _ => FALLBACK_ILLUSTRATIONS_NOT_S3,
    }
}

fn input_from_resolved(
    key: &ObjectKey,
    role: &str,
    object: PresignedInputObject,
) -> std::result::Result<BrowserEpubInput, &'static str> {
    if crate::platform::ObjectEncoding::parse(&object.encoding).is_err() {
        return Err(role_fallback(role));
    }
    let sha256 = object.sha256.filter(|value| !value.is_empty());
    Ok(BrowserEpubInput {
        key: key.as_ref().to_string(),
        role: role.to_string(),
        url: object.url,
        size: object.size,
        stored_size: object.stored_size,
        encoding: object.encoding,
        crc32: object.crc32.unwrap_or(0),
        sha256,
        expires_at: String::new(),
    })
}

/// Stamp the plan-wide expiry onto an input. The expiry text is identical for
/// every input of one plan.
fn stamped(mut input: BrowserEpubInput, expires_at: &str) -> BrowserEpubInput {
    input.expires_at = expires_at.to_string();
    input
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

#[allow(clippy::too_many_arguments)]
fn finish_source_plan(
    request: &NativePlanRequest<'_>,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    parts: SourceParts,
    engine: &BrowserEpubEngine,
) -> Result<BrowserEpubPlanResponse> {
    let filename = epub_download_filename(record, settings, request.local_map);
    let options = browser_epub_options(
        record,
        settings,
        parts.cover_image.as_deref(),
        request.local_map,
        request.global_map,
    );
    let SourceParts {
        inputs,
        sections,
        toc,
        virtual_members,
        illustration_sources,
        illustration_index,
        stored_illustrations,
        cover_image,
    } = parts;
    Ok(BrowserEpubPlanResponse::supported(BrowserEpubPlan {
        schema_version: BROWSER_EPUB_SCHEMA_VERSION,
        engine: engine.clone(),
        novel: BrowserEpubNovel {
            id: record.id,
            revision: record
                .last_update
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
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
            record: serde_json::to_value(record)
                .map_err(|error| NarouError::Platform(error.to_string()))?,
            settings: serde_json::to_value(settings)
                .map_err(|error| NarouError::Platform(error.to_string()))?,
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
/// illustration candidates. Headings are overridden only for a custom order.
#[allow(clippy::too_many_arguments)]
async fn normal_source_plan(
    request: &NativePlanRequest<'_>,
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    order: Option<&SavedOrder>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<BrowserEpubPlanResponse> {
    let persistence = PersistenceService::new(request.objects.clone());
    let toc = {
        let lease = access.read()?;
        persistence.load_toc(lease, keys).await?
    };
    let Some(mut toc) = toc else {
        return Ok(BrowserEpubPlanResponse::unsupported(FALLBACK_TOC_MISSING));
    };
    if toc.subtitles.is_empty() {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_SECTION_MISSING,
        ));
    }
    let custom = order.is_some_and(|o| o.is_custom());
    if let Some(order) = order.filter(|o| o.is_custom()) {
        order.apply(record.id, &mut toc.subtitles, |_, _| {});
    }
    let index = load_illustration_index(access, keys).await?;
    let mut section_keys: Vec<ObjectKey> = Vec::with_capacity(toc.subtitles.len());
    let mut raw_refs: Vec<String> = Vec::new();
    let mut seen_refs: HashSet<String> = HashSet::new();
    let mut offset = 0usize;
    while offset < toc.subtitles.len() {
        let end = (offset + SOURCE_SECTION_BATCH_KEYS).min(toc.subtitles.len());
        let batch = &toc.subtitles[offset..end];
        let canonical: Vec<ObjectKey> = batch
            .iter()
            .map(|subtitle| keys.section(&subtitle.index, &subtitle.file_subtitle))
            .collect();
        let mut loaded = {
            let lease = access.read()?;
            lease
                .read_small_many(&canonical, SOURCE_SECTION_BATCH_BYTES)
                .await?
        };
        if loaded.is_empty() || loaded.len() > canonical.len() {
            return Err(NarouError::Platform(
                "leased section batch returned an invalid result length".into(),
            ));
        }
        let consumed = loaded.len();
        for (position, canonical_bytes) in loaded.drain(..).enumerate() {
            let subtitle = &batch[position];
            let (bytes, actual_key) = match canonical_bytes {
                Some(bytes) => (bytes, canonical[position].clone()),
                None => {
                    let mut found = None;
                    for fallback in
                        keys.legacy_section_fallbacks(&subtitle.index, &subtitle.file_subtitle)
                    {
                        let lease = access.read()?;
                        if let Some(bytes) = lease.read_small(&fallback).await? {
                            found = Some((bytes, fallback));
                            break;
                        }
                    }
                    match found {
                        Some(found) => found,
                        None => {
                            return Ok(BrowserEpubPlanResponse::unsupported(
                                FALLBACK_SECTION_MISSING,
                            ));
                        }
                    }
                }
            };
            let section = match deserialize_section(&bytes) {
                Ok(section) => section,
                Err(_) => {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_SECTION_CHANGED,
                    ));
                }
            };
            if !section_matches_generation(&section, subtitle) {
                return Ok(BrowserEpubPlanResponse::unsupported(
                    FALLBACK_SECTION_CHANGED,
                ));
            }
            for text in [
                &section.element.introduction,
                &section.element.body,
                &section.element.postscript,
            ] {
                for reference in crate::illustration_refs::collect(text) {
                    if seen_refs.insert(reference.clone()) {
                        raw_refs.push(reference);
                    }
                }
            }
            section_keys.push(actual_key);
        }
        offset += consumed;
    }
    let mut inputs: Vec<BrowserEpubInput> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sections: Vec<BrowserEpubSectionInput> = Vec::with_capacity(section_keys.len());
    for key in &section_keys {
        sections.push(BrowserEpubSectionInput {
            input_key: key.as_ref().to_string(),
            override_headings: custom,
            virtual_transform: None,
        });
        if !seen_keys.insert(key.as_ref().to_string()) {
            continue;
        }
        let resolution = request
            .resolver
            .resolve(key, BROWSER_EPUB_URL_TTL_SECONDS)
            .await?;
        match section_input_from_resolved(key, resolution) {
            Ok(input) => inputs.push(stamped(input, expires_at)),
            Err(reason) => return Ok(BrowserEpubPlanResponse::unsupported(reason)),
        }
    }
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref()))?;
    let (names, cover) = match collect_stored_illustrations(
        request.objects,
        request.assets,
        keys,
        &illust_prefix,
        false,
        settings.enable_illust,
    )
    .await?
    {
        StoredIllustrations::OverBudget => {
            return Ok(BrowserEpubPlanResponse::unsupported(
                FALLBACK_ILLUSTRATION_LIMIT,
            ));
        }
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    // Candidate superset: the stored listing (+ cover), every illustration
    // index filename, and every raw section reference mapped through the
    // shared virtual-book `image_key`. Missing candidates are omitted;
    // existing-but-unpresignable candidates fail only when a raw section
    // actually references them.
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
        if let Some(key) = virtual_book::image_key(keys, index.as_ref(), reference) {
            add_candidate(&mut candidates, &mut positions, key, true);
        }
    }
    let candidate_keys: Vec<ObjectKey> = candidates.iter().map(|(key, _)| key.clone()).collect();
    let resolved = resolve_illustration_inputs(request, &candidate_keys).await?;
    let mut illustration_inputs = 0usize;
    for ((_, referenced), state) in candidates.into_iter().zip(resolved) {
        match state {
            IllustrationLookup::Missing | IllustrationLookup::Tombstone => continue,
            IllustrationLookup::Ready(input) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_ILLUSTRATION_LIMIT,
                    ));
                }
                inputs.push(stamped(input, expires_at));
                illustration_inputs += 1;
            }
            IllustrationLookup::Unavailable(_) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_ILLUSTRATION_LIMIT,
                    ));
                }
                if referenced {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_ILLUSTRATIONS_NOT_S3,
                    ));
                }
            }
        }
    }
    let illustration_index = index
        .as_ref()
        .and_then(|value| serde_json::to_value(value).ok());
    finish_source_plan(
        request,
        record,
        keys,
        settings,
        converter_yaml,
        SourceParts {
            inputs,
            sections,
            toc: serde_json::to_value(&toc)
                .map_err(|error| NarouError::Platform(error.to_string()))?,
            virtual_members: Vec::new(),
            illustration_sources: BTreeMap::new(),
            illustration_index,
            stored_illustrations: names,
            cover_image: cover.map(str::to_owned),
        },
        engine,
    )
}

fn add_candidate(
    candidates: &mut Vec<(ObjectKey, bool)>,
    positions: &mut HashMap<String, usize>,
    key: ObjectKey,
    referenced: bool,
) {
    let key_string = key.as_ref().to_string();
    if let Some(&index) = positions.get(&key_string) {
        if referenced {
            candidates[index].1 = true;
        }
        return;
    }
    positions.insert(key_string, candidates.len());
    candidates.push((key, referenced));
}

/// Map a virtual discovery failure to the structured plan fallback.
fn virtual_plan_fallback(error: &NarouError) -> &'static str {
    match error {
        NarouError::NotFound(_) | NarouError::InvalidTarget(_) => FALLBACK_SECTION_MISSING,
        _ => FALLBACK_SECTION_CHANGED,
    }
}

/// Virtual novel: schema-3 metadata-only plan first (member TOCs/indexes are
/// read, section bodies are not), falling back to the discovery pass for a
/// custom interleaving order or legacy/non-S3 section rows.
#[allow(clippy::too_many_arguments)]
async fn virtual_source_plan(
    request: &NativePlanRequest<'_>,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    order: Option<&SavedOrder>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<BrowserEpubPlanResponse> {
    let Some(member_ids) = request.virtual_members.get(record.id) else {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_VIRTUAL_NOT_SUPPORTED,
        ));
    };
    let member_ids: Vec<i64> = member_ids.to_vec();
    let persistence = PersistenceService::new(request.objects.clone());
    if let Some(response) = virtual_metadata_plan(
        request,
        scope,
        record,
        keys,
        settings,
        converter_yaml.clone(),
        &member_ids,
        order,
        engine,
        expires_at,
    )
    .await?
    {
        return Ok(response);
    }
    let plan = match virtual_book::load_plan(
        scope.clone(),
        record,
        &member_ids,
        request.repository,
        &persistence,
        order,
    )
    .await
    {
        Ok(plan) => plan,
        Err(error) => {
            return Ok(BrowserEpubPlanResponse::unsupported(virtual_plan_fallback(
                &error,
            )));
        }
    };
    if plan.sections.is_empty() {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_SECTION_MISSING,
        ));
    }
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
        if !seen_keys.insert(section.key.as_ref().to_string()) {
            continue;
        }
        let resolution = request
            .resolver
            .resolve(&section.key, BROWSER_EPUB_URL_TTL_SECONDS)
            .await?;
        match section_input_from_resolved(&section.key, resolution) {
            Ok(input) => inputs.push(stamped(input, expires_at)),
            Err(reason) => return Ok(BrowserEpubPlanResponse::unsupported(reason)),
        }
    }
    let illustration_sources: BTreeMap<String, String> = plan
        .illustrations
        .iter()
        .map(|(alias, key)| (alias.clone(), key.as_ref().to_string()))
        .collect();
    let mut images: Vec<ObjectKey> = Vec::new();
    let mut seen_images: HashSet<String> = HashSet::new();
    for key in plan.illustrations.values() {
        if seen_images.insert(key.as_ref().to_string()) {
            images.push(key.clone());
        }
    }
    let resolved = resolve_illustration_inputs(request, &images).await?;
    let mut illustration_inputs = 0usize;
    for state in resolved {
        match state {
            IllustrationLookup::Missing | IllustrationLookup::Tombstone => continue,
            IllustrationLookup::Ready(input) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_ILLUSTRATION_LIMIT,
                    ));
                }
                inputs.push(stamped(input, expires_at));
                illustration_inputs += 1;
            }
            IllustrationLookup::Unavailable(_) => {
                if illustration_inputs >= BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return Ok(BrowserEpubPlanResponse::unsupported(
                        FALLBACK_ILLUSTRATION_LIMIT,
                    ));
                }
                return Ok(BrowserEpubPlanResponse::unsupported(
                    FALLBACK_ILLUSTRATIONS_NOT_S3,
                ));
            }
        }
    }
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref()))?;
    let (names, cover) = match collect_stored_illustrations(
        request.objects,
        request.assets,
        keys,
        &illust_prefix,
        true,
        settings.enable_illust,
    )
    .await?
    {
        StoredIllustrations::OverBudget => {
            return Ok(BrowserEpubPlanResponse::unsupported(
                FALLBACK_ILLUSTRATION_LIMIT,
            ));
        }
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    let virtual_members = plan
        .members
        .iter()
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
    finish_source_plan(
        request,
        record,
        keys,
        settings,
        converter_yaml,
        SourceParts {
            inputs,
            sections,
            toc: serde_json::to_value(&plan.toc)
                .map_err(|error| NarouError::Platform(error.to_string()))?,
            virtual_members,
            illustration_sources,
            illustration_index: None,
            stored_illustrations: names,
            cover_image: cover.map(str::to_owned),
        },
        engine,
    )
}

/// Schema-3 metadata-only virtual plan. Returns `Ok(None)` when the caller
/// must use the discovery lane (custom order, legacy/non-S3 section rows,
/// missing metadata digest, or too many illustration candidates).
#[allow(clippy::too_many_arguments)]
async fn virtual_metadata_plan(
    request: &NativePlanRequest<'_>,
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    member_ids: &[i64],
    order: Option<&SavedOrder>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<Option<BrowserEpubPlanResponse>> {
    let persistence = PersistenceService::new(request.objects.clone());
    let metadata = match virtual_book::load_browser_plan_metadata(
        scope,
        record,
        member_ids,
        request.repository,
        &persistence,
        order,
    )
    .await
    {
        Ok(Some(metadata)) => metadata,
        _ => return Ok(None),
    };
    virtual_plan_response_from_metadata(
        request,
        &metadata,
        record,
        keys,
        settings,
        converter_yaml,
        engine,
        expires_at,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn virtual_plan_response_from_metadata(
    request: &NativePlanRequest<'_>,
    metadata: &virtual_book::BrowserVirtualPlan,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    settings: &NovelSettings,
    converter_yaml: Option<String>,
    engine: &BrowserEpubEngine,
    expires_at: &str,
) -> Result<Option<BrowserEpubPlanResponse>> {
    if metadata.sections.is_empty() {
        return Ok(Some(BrowserEpubPlanResponse::unsupported(
            FALLBACK_SECTION_MISSING,
        )));
    }
    let mut candidate_keys: Vec<ObjectKey> = Vec::new();
    let mut seen_candidates: HashSet<String> = HashSet::new();
    for member in &metadata.members {
        for key in &member.candidates {
            if seen_candidates.insert(key.as_ref().to_string()) {
                candidate_keys.push(key.clone());
            }
        }
    }
    if candidate_keys.len() > BROWSER_EPUB_MAX_ILLUSTRATIONS {
        return Ok(None);
    }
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
        if !seen_keys.insert(section.key.as_ref().to_string()) {
            continue;
        }
        let resolution = request
            .resolver
            .resolve(&section.key, BROWSER_EPUB_URL_TTL_SECONDS)
            .await?;
        match section_input_from_resolved(&section.key, resolution) {
            Ok(input) => {
                // Metadata-only planning is allowed only when every section
                // has a committed SHA-256 that wasm verifies after fetching.
                if input.sha256.is_none() {
                    return Ok(None);
                }
                inputs.push(stamped(input, expires_at));
            }
            Err(_) => return Ok(None),
        }
    }
    let resolved = resolve_illustration_inputs(request, &candidate_keys).await?;
    for state in resolved {
        if let IllustrationLookup::Ready(input) = state {
            inputs.push(stamped(input, expires_at));
        }
    }
    let mut virtual_members: Vec<BrowserEpubVirtualMember> =
        Vec::with_capacity(metadata.members.len());
    for member in &metadata.members {
        let illustration_index = member
            .illustration_index
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|error| NarouError::Platform(error.to_string()))?;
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
    let illust_prefix = ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref()))?;
    let (names, cover) = match collect_stored_illustrations(
        request.objects,
        request.assets,
        keys,
        &illust_prefix,
        true,
        settings.enable_illust,
    )
    .await?
    {
        StoredIllustrations::OverBudget => {
            return Ok(Some(BrowserEpubPlanResponse::unsupported(
                FALLBACK_ILLUSTRATION_LIMIT,
            )));
        }
        StoredIllustrations::Collected { names, cover } => (names, cover),
    };
    Ok(Some(finish_source_plan(
        request,
        record,
        keys,
        settings,
        converter_yaml,
        SourceParts {
            inputs,
            sections,
            toc: serde_json::to_value(&metadata.toc)
                .map_err(|error| NarouError::Platform(error.to_string()))?,
            virtual_members,
            illustration_sources: BTreeMap::new(),
            illustration_index: None,
            stored_illustrations: names,
            cover_image: cover.map(str::to_owned),
        },
        engine,
    )?))
}

// ---------------------------------------------------------------------------
// Shared planning helpers (mirroring the Worker adapters)
// ---------------------------------------------------------------------------

async fn load_novel_settings(
    access: &mut NovelAccess,
    record: &NovelRecord,
    keys: &NovelObjectKeys,
    local_map: &SettingMap,
) -> Result<NovelSettings> {
    let bytes = access.read()?.read_small(&keys.setting()).await?;
    let ini = match bytes {
        Some(bytes) => IniData::load(&String::from_utf8_lossy(&bytes)),
        None => IniData::new(),
    };
    Ok(NovelSettings::from_sources(
        Some(record.id),
        &record.title,
        &record.author,
        &ini,
        local_map,
        false,
        false,
    ))
}

/// `<prefix>/.illustration_cache.yaml` (source URL -> filename). Missing or
/// malformed indexes are treated as absent, matching the Worker helper.
async fn load_illustration_index(
    access: &mut NovelAccess,
    keys: &NovelObjectKeys,
) -> Result<Option<IllustrationIndex>> {
    let Some(bytes) = access
        .read()?
        .read_small(&keys.illustration_cache())
        .await?
    else {
        return Ok(None);
    };
    match serde_yaml::from_slice(&bytes) {
        Ok(index) => Ok(Some(index)),
        Err(_) => Ok(None),
    }
}

/// Saved illustration collection (cover and `挿絵/` names).
pub enum StoredIllustrations {
    Collected {
        names: Vec<String>,
        cover: Option<&'static str>,
    },
    OverBudget,
}

fn is_supported_image(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
        )
    })
}

async fn collect_stored_illustrations(
    objects: &std::sync::Arc<dyn ObjectStore>,
    assets: &std::sync::Arc<dyn AssetStore>,
    keys: &NovelObjectKeys,
    illust_prefix: &ObjectPrefix,
    is_virtual: bool,
    enable_illust: bool,
) -> Result<StoredIllustrations> {
    let mut names = Vec::new();
    let mut cover = None;
    if enable_illust {
        for filename in crate::converter::render::COVER_IMAGE_NAMES {
            let key = keys.prefix().join(filename)?;
            let exists = match assets.stat(&key).await? {
                Some(_) => true,
                None => objects.stat(&key).await?.is_some(),
            };
            if exists {
                cover = Some(filename);
                break;
            }
        }
        if let Some(filename) = cover {
            names.push(filename.to_owned());
        }
    }
    if !is_virtual {
        let mut request = ObjectListRequest::new(illust_prefix.clone(), 100.try_into().unwrap());
        loop {
            let page = objects.list_page(&request).await?;
            for meta in page.objects {
                let name = meta.key.as_ref().rsplit('/').next().unwrap_or_default();
                if !is_supported_image(name) {
                    continue;
                }
                if names.len() == BROWSER_EPUB_MAX_ILLUSTRATIONS {
                    return Ok(StoredIllustrations::OverBudget);
                }
                names.push(format!("挿絵/{name}"));
            }
            match page.next_cursor {
                Some(cursor) => request.cursor = Some(cursor),
                None => break,
            }
        }
    }
    Ok(StoredIllustrations::Collected { names, cover })
}

/// Result of resolving one planned illustration.
pub enum IllustrationLookup {
    Missing,
    Tombstone,
    Unavailable(&'static str),
    Ready(BrowserEpubInput),
}

/// Resolve illustration inputs in input order. A canonical missing result is
/// cross-checked against the asset store so an illustration that exists only
/// in local storage reports `illustrations_not_s3` instead of being dropped.
async fn resolve_illustration_inputs(
    request: &NativePlanRequest<'_>,
    keys: &[ObjectKey],
) -> Result<Vec<IllustrationLookup>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut resolved = Vec::with_capacity(keys.len());
    for key in keys {
        let resolution = request
            .resolver
            .resolve(key, BROWSER_EPUB_URL_TTL_SECONDS)
            .await?;
        let state = match resolution {
            InputResolution::Ready(object) => {
                match input_from_resolved(key, "illustration", object) {
                    Ok(input) => IllustrationLookup::Ready(input),
                    Err(reason) => IllustrationLookup::Unavailable(reason),
                }
            }
            InputResolution::NotS3 { backend } if backend == "deleted" => {
                IllustrationLookup::Tombstone
            }
            InputResolution::NotS3 { .. } => {
                IllustrationLookup::Unavailable(FALLBACK_ILLUSTRATIONS_NOT_S3)
            }
            InputResolution::S3NotConfigured => {
                IllustrationLookup::Unavailable(FALLBACK_S3_UNAVAILABLE)
            }
            InputResolution::Missing => {
                let exists = match request.assets.stat(key).await? {
                    Some(_) => true,
                    None => request.objects.stat(key).await?.is_some(),
                };
                if exists {
                    IllustrationLookup::Unavailable(FALLBACK_ILLUSTRATIONS_NOT_S3)
                } else {
                    IllustrationLookup::Missing
                }
            }
        };
        resolved.push(state);
    }
    Ok(resolved)
}

/// Map a logical illustration name (`挿絵/<file>` or a root file such as
/// `cover.jpg`) to its logical object key, applying virtual alias sources.
fn epub_image_key<'a>(
    keys: &NovelObjectKeys,
    sources: &'a BTreeMap<String, ObjectKey>,
    source: &str,
) -> Result<std::borrow::Cow<'a, ObjectKey>> {
    if let Some(key) = sources.get(source) {
        return Ok(std::borrow::Cow::Borrowed(key));
    }
    if let Some(filename) = source.strip_prefix("挿絵/") {
        keys.illustration(filename).map(std::borrow::Cow::Owned)
    } else {
        keys.prefix().join(source).map(std::borrow::Cow::Owned)
    }
}

/// Suggested EPUB filename, identical to the native conversion naming.
fn epub_download_filename(
    record: &NovelRecord,
    settings: &NovelSettings,
    local_map: &SettingMap,
) -> String {
    let toc = crate::downloader::TocObject {
        title: record.title.clone(),
        author: record.author.clone(),
        toc_url: record.toc_url.clone(),
        story: None,
        subtitles: Vec::new(),
        novel_type: Some(record.novel_type),
    };
    let naming_env = crate::converter::output::OutputNamingEnv::from_local_map(local_map);
    crate::converter::output::epub_output_filename(settings, &toc, Some(record), &naming_env)
}

fn setting_text(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Resolve wire conversion options from the same settings values the
/// server-side EPUB build uses.
pub fn browser_epub_options(
    record: &NovelRecord,
    settings: &NovelSettings,
    cover: Option<&str>,
    local_map: &SettingMap,
    global_map: &SettingMap,
) -> BrowserEpubOptions {
    let rotate_image = local_map
        .get("convert.rotate-image")
        .and_then(setting_text)
        .and_then(|value| ImageRotation::from_setting(&value))
        .map(|rotation| {
            match rotation {
                ImageRotation::Off => "off",
                ImageRotation::Cw90 => "cw90",
                ImageRotation::Ccw90 => "ccw90",
            }
            .to_string()
        });
    let image_compress = crate::converter::image_compress::image_compress_options_from(|name| {
        local_map.get(name).and_then(setting_text)
    })
    .map(|options| BrowserImageCompressOptions {
        compress: options.compress,
        jpeg_quality: options.jpeg_quality,
        max_width: options.max_width,
        max_height: options.max_height,
    });
    let font_always = global_map
        .get("convert.epub-font")
        .and_then(setting_text)
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("always"));
    BrowserEpubOptions {
        title: record.title.clone(),
        author: record.author.clone(),
        vertical: !settings.enable_yokogaki,
        cover_from_first_image: settings.enable_illust && cover.is_some(),
        font_always,
        line_height: crate::converter::settings::line_height_from_value(
            global_map.get("line-height"),
        ),
        rotate_image,
        image_compress,
    }
}

// ---------------------------------------------------------------------------
// Converted-text illustration scan
// ---------------------------------------------------------------------------

fn probe_should_stat(
    reference: &str,
    names: &[String],
    pending: &[String],
    probed: &HashSet<String>,
) -> bool {
    reference.starts_with("挿絵/")
        && !names.iter().any(|name| name == reference)
        && !pending.iter().any(|name| name == reference)
        && !probed.contains(reference)
}

fn normalize_image_path(path: &str) -> Option<String> {
    let path = path.trim().replace('\\', "/");
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn note_pattern() -> &'static Regex {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"［＃挿絵（([^、）]+)(?:、[^）]*)?）入る］").expect("image note pattern")
    });
    &PATTERN
}

fn image_pattern() -> &'static Regex {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<img[^>]+src=["']([^"']+)["']"#).expect("img source pattern")
    });
    &PATTERN
}

/// Collect image references from one converted-text line in occurrence order.
fn line_image_references(line: &str) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    for captures in note_pattern().captures_iter(line) {
        if let Some(path) = normalize_image_path(&captures[1])
            && path.starts_with("挿絵/")
        {
            found.push((captures.get(0).map_or(0, |m| m.start()), path));
        }
    }
    for captures in image_pattern().captures_iter(line) {
        if let Some(path) = normalize_image_path(&captures[1])
            && path.starts_with("挿絵/")
        {
            found.push((captures.get(0).map_or(0, |m| m.start()), path));
        }
    }
    found.sort_by_key(|(offset, _)| *offset);
    found.into_iter().map(|(_, path)| path).collect()
}

fn rewrite_line(line: String, index: Option<&IllustrationIndex>) -> String {
    let Some(index) = index else {
        return line;
    };
    crate::illustration_refs::rewrite(line, |reference| {
        if reference.starts_with("挿絵/") {
            return Some(reference.to_owned());
        }
        index
            .filename_for_source(reference)
            .or_else(|| {
                crate::illustration_store::mitemin_illustration_id(reference)
                    .and_then(|id| index.filename_for_mitemin_id(&id))
            })
            .map(|filename| format!("挿絵/{filename}"))
    })
    .0
}

/// Scan the cached converted text stream for illustration references using
/// the same line rewrite + image occurrence rules as the Worker cached lane.
async fn scan_converted_text_references(
    access: &mut NovelAccess,
    key: &ObjectKey,
    index: Option<&IllustrationIndex>,
) -> Result<Vec<String>> {
    let mut stream = access
        .read()?
        .open_all(key)
        .await?
        .ok_or_else(|| NarouError::NotFound(key.to_string()))?;
    let mut pending: Vec<u8> = Vec::new();
    let mut references: Vec<String> = Vec::new();
    let push_line = |line_bytes: &[u8], references: &mut Vec<String>| -> Result<()> {
        let line = String::from_utf8(line_bytes.to_vec()).map_err(|error| {
            NarouError::Conversion(format!("converted text is not UTF-8: {error}"))
        })?;
        let line = rewrite_line(line, index);
        references.extend(line_image_references(&line));
        Ok(())
    };
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        pending.extend_from_slice(&chunk);
        while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=position).collect();
            let mut line = line;
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            push_line(&line, &mut references)?;
        }
        if pending.len() > SCAN_CHUNK_BYTES {
            access.read()?.refresh().await?;
        }
    }
    if !pending.is_empty() {
        if pending.last() == Some(&b'\r') {
            pending.pop();
        }
        push_line(&pending, &mut references)?;
    }
    Ok(references)
}

// ---------------------------------------------------------------------------
// Native Web integration
// ---------------------------------------------------------------------------

/// Build the plan response for a Native Web request.
///
/// Fresh global settings decide `convert.browser-epub` before any storage or
/// engine lookup. Local (non-S3) storage keeps the `unsupported_platform`
/// fallback; a non-GPL build with S3 configured reports `engine_unavailable`.
pub async fn plan_response_for_web(
    state: &crate::web::AppState,
    id: i64,
    origin: &str,
) -> std::result::Result<BrowserEpubPlanResponse, crate::application::ApplicationError> {
    use crate::application::ApplicationError;
    use crate::setting_core::SettingScope;

    let mut reads = state.services.content.read_scope("browser-epub-plan");
    let record = match state
        .services
        .content
        .read_record(&mut reads, crate::platform::NovelId(id))
        .await
    {
        Ok(Some(record)) => record,
        Ok(None) => {
            let _ = reads.release_all().await;
            return Err(ApplicationError::NotFound(format!("novel {id}")));
        }
        Err(error) => {
            let _ = reads.release_all().await;
            return Err(error);
        }
    };
    let _ = reads.release_all().await;

    // Fresh global settings: a disabled feature never touches S3 or the engine.
    let toggle = state
        .services
        .settings
        .get_raw(
            SettingScope::Global,
            crate::setting_core::BROWSER_EPUB_SETTING,
        )
        .await
        .ok()
        .flatten();
    let mut global_map = crate::db::settings::load(SettingScope::Global).unwrap_or_default();
    if let Some(value) = toggle {
        global_map.insert(crate::setting_core::BROWSER_EPUB_SETTING.to_string(), value);
    }
    if !crate::setting_core::browser_epub_enabled(&global_map, true) {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_BROWSER_EPUB_DISABLED,
        ));
    }
    let local_map = crate::db::settings::load(SettingScope::Local).unwrap_or_default();

    let stores = match crate::native::object_store::NativeStores::for_current_root() {
        Ok(stores) => stores,
        Err(_) => {
            return Ok(BrowserEpubPlanResponse::unsupported(
                FALLBACK_UNSUPPORTED_PLATFORM,
            ));
        }
    };
    if stores.s3.is_none() {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_UNSUPPORTED_PLATFORM,
        ));
    }
    let Some(engine) = embedded_engine_for_origin(origin) else {
        return Ok(BrowserEpubPlanResponse::unsupported(
            FALLBACK_ENGINE_UNAVAILABLE,
        ));
    };
    let virtual_members = if crate::virtual_novel::is_virtual_record(&record) {
        crate::native::virtual_novel::load().map_err(ApplicationError::platform)?
    } else {
        VirtualNovelMembers::default()
    };
    let repository = crate::native::novel_repository::NativeNovelRepository::new();
    let request = NativePlanRequest {
        objects: &stores.objects,
        assets: &stores.assets,
        resolver: &stores,
        repository: &repository,
        virtual_members: &virtual_members,
        local_map: &local_map,
        global_map: &global_map,
    };
    build_plan_response(&request, &record, engine)
        .await
        .map_err(ApplicationError::platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use chrono::Utc;
    use sha2::{Digest, Sha256};

    use crate::downloader::persistence::serialize_section;
    use crate::downloader::{SectionElement, SectionFile, SubtitleInfo, TocFile};
    use crate::platform::mocks::{MemoryNovelRepository, MemoryObjectStore};

    fn record(id: i64, title: &str, file_title: &str) -> NovelRecord {
        NovelRecord {
            id,
            author: "作者".to_string(),
            title: title.to_string(),
            file_title: file_title.to_string(),
            toc_url: format!("https://example.com/{id}"),
            sitename: "site".to_string(),
            novel_type: 0,
            end: false,
            last_update: Utc::now(),
            new_arrivals_date: None,
            use_subdirectory: false,
            general_firstup: None,
            novelupdated_at: None,
            general_lastup: None,
            last_mail_date: None,
            tags: Vec::new(),
            ncode: Some(format!("n{id}aaaaa")),
            domain: Some("example.com".to_string()),
            general_all_no: Some(2),
            length: Some(100),
            suspend: false,
            is_narou: false,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: Default::default(),
        }
    }

    fn virtual_record(id: i64) -> NovelRecord {
        let mut record = record(id, "まとめ", "まとめ");
        record.ncode = Some(format!("vs_{id}"));
        record
    }

    fn subtitle(index: &str, title: &str) -> SubtitleInfo {
        SubtitleInfo {
            index: index.to_string(),
            href: format!("https://example.com/{index}"),
            chapter: String::new(),
            subchapter: String::new(),
            subtitle: title.to_string(),
            file_subtitle: title.to_string(),
            subdate: "2026-01-01".to_string(),
            subupdate: None,
            download_time: None,
            download_revision: 0,
        }
    }

    fn toc_file(record: &NovelRecord, subtitles: Vec<SubtitleInfo>) -> TocFile {
        TocFile {
            title: record.title.clone(),
            author: record.author.clone(),
            toc_url: record.toc_url.clone(),
            story: None,
            subtitles,
            novel_type: Some(record.novel_type),
        }
    }

    fn section_file(subtitle: &SubtitleInfo, body: &str) -> SectionFile {
        SectionFile {
            index: subtitle.index.clone(),
            href: subtitle.href.clone(),
            chapter: subtitle.chapter.clone(),
            subchapter: subtitle.subchapter.clone(),
            subtitle: subtitle.subtitle.clone(),
            file_subtitle: subtitle.file_subtitle.clone(),
            subdate: subtitle.subdate.clone(),
            subupdate: subtitle.subupdate.clone(),
            download_time: subtitle.download_time.clone(),
            element: SectionElement {
                data_type: "html".to_string(),
                introduction: String::new(),
                postscript: String::new(),
                body: body.to_string(),
            },
            download_revision: subtitle.download_revision,
        }
    }

    const MANIFEST: &str = r#"{
        "schema_version": 3,
        "abi_version": 2,
        "build_id": "abababababababababababababababababababababababababababababababab",
        "files": {
            "epub_wasm.js": {"sha256": "1111111111111111111111111111111111111111111111111111111111111111", "size": 10},
            "epub_wasm_bg.wasm": {"sha256": "2222222222222222222222222222222222222222222222222222222222222222", "size": 20}
        }
    }"#;

    fn test_engine() -> BrowserEpubEngine {
        engine_for_origin_from_manifest("https://narou.example", MANIFEST).unwrap()
    }

    #[derive(Clone)]
    struct FakeMeta {
        size: u64,
        stored_size: u64,
        encoding: String,
        crc32: Option<u32>,
        sha256: Option<String>,
    }

    struct FakeResolver {
        store: Arc<MemoryObjectStore>,
        presignable: Mutex<HashSet<String>>,
        overrides: Mutex<HashMap<String, FakeMeta>>,
        not_s3: Mutex<HashMap<String, String>>,
        unavailable: Mutex<HashSet<String>>,
    }

    impl FakeResolver {
        fn new(store: Arc<MemoryObjectStore>) -> Self {
            Self {
                store,
                presignable: Mutex::new(HashSet::new()),
                overrides: Mutex::new(HashMap::new()),
                not_s3: Mutex::new(HashMap::new()),
                unavailable: Mutex::new(HashSet::new()),
            }
        }

        fn allow(&self, key: &ObjectKey) {
            self.presignable
                .lock()
                .unwrap()
                .insert(key.as_ref().to_string());
            self.not_s3.lock().unwrap().remove(key.as_ref());
            self.unavailable.lock().unwrap().remove(key.as_ref());
        }

        fn allow_with(&self, key: &ObjectKey, meta: FakeMeta) {
            self.allow(key);
            self.overrides
                .lock()
                .unwrap()
                .insert(key.as_ref().to_string(), meta);
        }

        fn not_s3(&self, key: &ObjectKey, backend: &str) {
            self.not_s3
                .lock()
                .unwrap()
                .insert(key.as_ref().to_string(), backend.to_string());
        }

        fn s3_unavailable(&self, key: &ObjectKey) {
            self.unavailable
                .lock()
                .unwrap()
                .insert(key.as_ref().to_string());
        }
    }

    impl PlanInputResolver for FakeResolver {
        fn resolve<'a>(
            &'a self,
            key: &'a ObjectKey,
            ttl_secs: u64,
        ) -> Pin<Box<dyn Future<Output = Result<InputResolution>> + Send + 'a>> {
            Box::pin(async move {
                let name = key.as_ref();
                if self.unavailable.lock().unwrap().contains(name) {
                    return Ok(InputResolution::S3NotConfigured);
                }
                if let Some(backend) = self.not_s3.lock().unwrap().get(name).cloned() {
                    return Ok(InputResolution::NotS3 { backend });
                }
                if !self.presignable.lock().unwrap().contains(name) {
                    return Ok(InputResolution::Missing);
                }
                if let Some(meta) = self.overrides.lock().unwrap().get(name).cloned() {
                    return Ok(InputResolution::Ready(PresignedInputObject {
                        url: format!("https://s3.test/{name}?X-Amz-Expires={ttl_secs}"),
                        size: meta.size,
                        stored_size: meta.stored_size,
                        encoding: meta.encoding,
                        crc32: meta.crc32,
                        sha256: meta.sha256,
                    }));
                }
                let Some(bytes) = self.store.read_small(key).await? else {
                    return Ok(InputResolution::Missing);
                };
                let sha256 = hex::encode(Sha256::digest(&bytes));
                Ok(InputResolution::Ready(PresignedInputObject {
                    url: format!("https://s3.test/{name}?X-Amz-Expires={ttl_secs}"),
                    size: bytes.len() as u64,
                    stored_size: bytes.len() as u64,
                    encoding: "none".to_string(),
                    crc32: Some(crc32fast::hash(&bytes)),
                    sha256: Some(sha256),
                }))
            })
        }
    }

    struct World {
        store: Arc<MemoryObjectStore>,
        resolver: FakeResolver,
        objects: Arc<dyn ObjectStore>,
        assets: Arc<dyn AssetStore>,
        records: Vec<NovelRecord>,
        members: VirtualNovelMembers,
        local: SettingMap,
        global: SettingMap,
    }

    impl World {
        fn new() -> Self {
            let store = Arc::new(MemoryObjectStore::new());
            let objects: Arc<dyn ObjectStore> = store.clone();
            let assets: Arc<dyn AssetStore> = store.clone();
            let resolver = FakeResolver::new(store.clone());
            Self {
                store,
                resolver,
                objects,
                assets,
                records: Vec::new(),
                members: VirtualNovelMembers::default(),
                local: SettingMap::new(),
                global: SettingMap::new(),
            }
        }

        async fn run(&self, record: &NovelRecord) -> BrowserEpubPlanResponse {
            let repo = MemoryNovelRepository::from_records(self.records.clone());
            let request = NativePlanRequest {
                objects: &self.objects,
                assets: &self.assets,
                resolver: &self.resolver,
                repository: &repo,
                virtual_members: &self.members,
                local_map: &self.local,
                global_map: &self.global,
            };
            build_plan_response(&request, record, test_engine())
                .await
                .expect("plan response")
        }

        async fn seed_toc(&self, keys: &NovelObjectKeys, toc: &TocFile) {
            self.store
                .write_small(
                    &keys.toc(),
                    serde_yaml::to_string(toc).unwrap().into_bytes(),
                )
                .await
                .unwrap();
        }

        async fn seed_section(&self, keys: &NovelObjectKeys, subtitle: &SubtitleInfo, body: &str) {
            let section = section_file(subtitle, body);
            self.store
                .write_small(
                    &keys.section(&subtitle.index, &subtitle.file_subtitle),
                    serialize_section(&section).unwrap().into_bytes(),
                )
                .await
                .unwrap();
        }
    }

    fn keys_for(record: &NovelRecord) -> NovelObjectKeys {
        NovelObjectKeys::new(
            &record.sitename,
            &record.file_title,
            record.use_subdirectory,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn cached_lane_plan_carries_text_metadata_and_illustrations() {
        let record = record(1, "題名", "本題");
        let keys = keys_for(&record);
        let mut world = World::new();
        world.records.push(record.clone());
        let converted = "<html><body><p>本文</p><img src=\"挿絵/pool.png\"><img src=\"https://example.invalid/remote.png\"></body></html>"
            .as_bytes()
            .to_vec();
        world
            .store
            .write_small(&keys.converted_text(), converted.clone())
            .await
            .unwrap();
        world
            .store
            .write_small(&keys.illustration("pool.png").unwrap(), vec![1u8, 2, 3, 4])
            .await
            .unwrap();
        let cover_key = keys.prefix().join("cover.jpg").unwrap();
        world
            .store
            .write_small(&cover_key, vec![9u8, 8, 7])
            .await
            .unwrap();
        let text_sha = hex::encode(Sha256::digest(&converted));
        world.resolver.allow_with(
            &keys.converted_text(),
            FakeMeta {
                size: 123,
                stored_size: 80,
                encoding: "brotli".to_string(),
                crc32: Some(123456),
                sha256: Some(text_sha.clone()),
            },
        );
        world
            .resolver
            .allow(&keys.illustration("pool.png").unwrap());
        world.resolver.allow(&cover_key);

        let response = world.run(&record).await;
        assert!(response.supported, "{response:?}");
        let plan = response.plan.expect("plan");
        assert_eq!(plan.schema_version, 3);
        assert_eq!(plan.engine.build_id, "ab".repeat(32));
        assert_eq!(plan.engine.abi_version, 2);
        assert_eq!(plan.engine.schema_version, 3);
        assert_eq!(
            plan.engine.manifest_url,
            format!(
                "https://narou.example/assets/epub-wasm/manifest.json?v={}",
                "ab".repeat(32)
            )
        );
        assert_eq!(plan.novel.id, 1);
        assert_eq!(plan.novel.title, "題名");
        assert!(plan.novel.filename.ends_with(".epub"));
        assert_eq!(plan.max_images, 512);
        assert_eq!(plan.url_ttl_seconds, 300);
        assert!(plan.source.is_none());
        assert_eq!(plan.cover_image.as_deref(), Some("cover.jpg"));
        assert_eq!(
            plan.stored_illustrations,
            vec!["cover.jpg", "挿絵/pool.png"]
        );
        let text = &plan.inputs[0];
        assert_eq!(text.role, "text");
        assert_eq!(text.key, keys.converted_text().as_ref());
        assert_eq!(text.size, 123);
        assert_eq!(text.stored_size, 80);
        assert_eq!(text.encoding, "brotli");
        assert_eq!(text.crc32, 123456);
        assert_eq!(text.sha256.as_deref(), Some(text_sha.as_str()));
        assert!(text.url.starts_with("https://s3.test/"));
        assert!(text.url.contains("X-Amz-Expires=300"));
        assert!(chrono::DateTime::parse_from_rfc3339(&text.expires_at).is_ok());
        assert_eq!(plan.inputs.len(), 3);
        assert_eq!(plan.inputs[1].role, "illustration");
        assert_eq!(plan.inputs[1].key, cover_key.as_ref());
        assert_eq!(
            plan.inputs[2].key,
            keys.illustration("pool.png").unwrap().as_ref()
        );
        // Conversion options mirror the server-side settings.
        assert!(plan.options.vertical);
        assert!(plan.options.cover_from_first_image);
        assert!(!plan.options.font_always);
    }

    #[tokio::test]
    async fn source_lane_renders_sections_when_keep_txt_is_off_or_text_not_s3() {
        for keep_txt in [false, true] {
            let record = record(1, "題名", "本題");
            let keys = keys_for(&record);
            let mut world = World::new();
            world.records.push(record.clone());
            world.local.insert(
                "convert.keep-txt".to_string(),
                serde_yaml::Value::Bool(keep_txt),
            );
            if keep_txt {
                // A stored converted text that is not S3-presignable must use
                // the source lane instead of failing with text_not_s3.
                world
                    .store
                    .write_small(&keys.converted_text(), b"<p>cached</p>".to_vec())
                    .await
                    .unwrap();
                world.resolver.not_s3(&keys.converted_text(), "d1");
            }
            let first = subtitle("1", "第一話");
            let second = subtitle("2", "第二話");
            let toc = toc_file(&record, vec![first.clone(), second.clone()]);
            world.seed_toc(&keys, &toc).await;
            world.seed_section(&keys, &first, "<p>一</p>").await;
            world
                .seed_section(&keys, &second, "<p>二</p><img src=\"挿絵/in.png\">")
                .await;
            world
                .store
                .write_small(&keys.illustration("in.png").unwrap(), vec![5u8, 6, 7])
                .await
                .unwrap();
            world.resolver.allow(&keys.section("1", "第一話"));
            world.resolver.allow(&keys.section("2", "第二話"));
            world.resolver.allow(&keys.illustration("in.png").unwrap());

            let response = world.run(&record).await;
            assert!(response.supported, "keep_txt={keep_txt}: {response:?}");
            let plan = response.plan.expect("plan");
            let source = plan.source.as_ref().expect("source lane");
            assert_eq!(source.sections.len(), 2);
            assert_eq!(
                source.sections[0].input_key,
                keys.section("1", "第一話").as_ref()
            );
            assert!(!source.sections[0].override_headings);
            assert_eq!(source.toc["subtitles"].as_array().unwrap().len(), 2);
            let roles: Vec<&str> = plan
                .inputs
                .iter()
                .map(|input| input.role.as_str())
                .collect();
            assert_eq!(roles, vec!["section", "section", "illustration"]);
            assert_eq!(plan.inputs[0].key, keys.section("1", "第一話").as_ref());
            assert!(plan.inputs.iter().all(|input| !input.expires_at.is_empty()));
            assert_eq!(plan.stored_illustrations, vec!["挿絵/in.png"]);
            assert!(source.virtual_members.is_empty());
        }
    }

    #[tokio::test]
    async fn custom_epub_order_reorders_sections_and_overrides_headings() {
        let record = record(1, "題名", "本題");
        let keys = keys_for(&record);
        let mut world = World::new();
        world.records.push(record.clone());
        world.local.insert(
            "convert.keep-txt".to_string(),
            serde_yaml::Value::Bool(false),
        );
        let first = subtitle("1", "第一話");
        let second = subtitle("2", "第二話");
        let toc = toc_file(&record, vec![first.clone(), second.clone()]);
        world.seed_toc(&keys, &toc).await;
        world.seed_section(&keys, &first, "<p>一</p>").await;
        world.seed_section(&keys, &second, "<p>二</p>").await;
        world.resolver.allow(&keys.section("1", "第一話"));
        world.resolver.allow(&keys.section("2", "第二話"));
        let order = vec![
            format!("1:1:{}", second.href),
            format!("1:1:{}", first.href),
        ];
        world
            .store
            .write_small(
                &keys.prefix().join("epub-order.json").unwrap(),
                serde_json::to_vec(&order).unwrap(),
            )
            .await
            .unwrap();

        let response = world.run(&record).await;
        assert!(response.supported, "{response:?}");
        let plan = response.plan.expect("plan");
        let source = plan.source.as_ref().expect("source lane");
        assert_eq!(
            source.sections[0].input_key,
            keys.section("2", "第二話").as_ref()
        );
        assert_eq!(
            source.sections[1].input_key,
            keys.section("1", "第一話").as_ref()
        );
        assert!(
            source
                .sections
                .iter()
                .all(|section| section.override_headings)
        );
        assert_eq!(source.toc["subtitles"][0]["file_subtitle"], "第二話");
        assert_eq!(plan.inputs[0].key, keys.section("2", "第二話").as_ref());
    }

    #[tokio::test]
    async fn virtual_metadata_plan_is_schema_3_with_dynamic_aliases() {
        let parent = virtual_record(10);
        let member = record(1, "メンバー題", "メンバー");
        let member_keys = keys_for(&member);
        let mut world = World::new();
        world.records.push(parent.clone());
        world.records.push(member.clone());
        world.members.insert(10, vec![1]).unwrap();
        let first = subtitle("1", "第一話");
        let toc = toc_file(&member, vec![first.clone()]);
        world.seed_toc(&member_keys, &toc).await;
        world
            .seed_section(&member_keys, &first, "<p>本文</p>")
            .await;
        world.resolver.allow(&member_keys.section("1", "第一話"));

        let response = world.run(&parent).await;
        assert!(response.supported, "{response:?}");
        let plan = response.plan.expect("plan");
        let source = plan.source.as_ref().expect("source lane");
        assert_eq!(source.virtual_members.len(), 1);
        let virtual_member = &source.virtual_members[0];
        assert_eq!(virtual_member.id, 1);
        assert!(virtual_member.dynamic_aliases);
        assert!(virtual_member.aliases.is_empty());
        assert_eq!(virtual_member.sitename, "site");
        assert_eq!(virtual_member.file_title, "メンバー");
        assert_eq!(source.sections.len(), 1);
        let transform = source.sections[0]
            .virtual_transform
            .as_ref()
            .expect("transform");
        assert_eq!(transform.member_index, 0);
        assert_eq!(transform.index, "1");
        assert_eq!(transform.chapter, "メンバー題");
        assert!(plan.illustration_sources.is_empty());
        assert_eq!(source.toc["title"], "まとめ");
        assert_eq!(plan.inputs.len(), 1);
        assert_eq!(plan.inputs[0].role, "section");
    }

    #[tokio::test]
    async fn structured_fallbacks_cover_missing_changed_and_non_s3_inputs() {
        // toc_missing
        let record = record(1, "題名", "本題");
        let keys = keys_for(&record);
        let mut world = World::new();
        world.records.push(record.clone());
        let response = world.run(&record).await;
        assert_eq!(response.fallback_reason.as_deref(), Some("toc_missing"));

        // section_missing: TOC exists, section body does not.
        let first = subtitle("1", "第一話");
        world
            .seed_toc(&keys, &toc_file(&record, vec![first.clone()]))
            .await;
        let response = world.run(&record).await;
        assert_eq!(response.fallback_reason.as_deref(), Some("section_missing"));

        // section_changed: stored generation differs from the TOC entry.
        let mut changed = first.clone();
        changed.download_revision = 7;
        world
            .store
            .write_small(
                &keys.section(&changed.index, &changed.file_subtitle),
                serialize_section(&section_file(&changed, "<p>old</p>"))
                    .unwrap()
                    .into_bytes(),
            )
            .await
            .unwrap();
        let response = world.run(&record).await;
        assert_eq!(response.fallback_reason.as_deref(), Some("section_changed"));
        crate::platform::ObjectStore::delete(world.store.as_ref(), &keys.section("1", "第一話"))
            .await
            .unwrap();

        // sections_not_s3: section body exists but resolves to a d1 reference.
        world.seed_section(&keys, &first, "<p>本文</p>").await;
        world.resolver.not_s3(&keys.section("1", "第一話"), "d1");
        let response = world.run(&record).await;
        assert_eq!(response.fallback_reason.as_deref(), Some("sections_not_s3"));

        // illustrations_not_s3: a raw section reference exists only locally.
        world.resolver.allow(&keys.section("1", "第一話"));
        world
            .seed_section(&keys, &first, "<p>本文</p><img src=\"挿絵/legacy.png\">")
            .await;
        let legacy = keys.illustration("legacy.png").unwrap();
        world
            .store
            .write_small(&legacy, vec![1u8, 2, 3])
            .await
            .unwrap();
        world.resolver.not_s3(&legacy, "d1");
        let response = world.run(&record).await;
        assert_eq!(
            response.fallback_reason.as_deref(),
            Some("illustrations_not_s3")
        );

        // Unreferenced unpresignable illustration does not block the plan.
        world.seed_section(&keys, &first, "<p>本文</p>").await;
        let response = world.run(&record).await;
        assert!(response.supported, "{response:?}");

        // s3_unavailable: S3 content binding missing while presigning.
        world.local.insert(
            "convert.keep-txt".to_string(),
            serde_yaml::Value::Bool(true),
        );
        world
            .store
            .write_small(&keys.converted_text(), b"<p>cached</p>".to_vec())
            .await
            .unwrap();
        world.resolver.allow(&keys.converted_text());
        world.resolver.s3_unavailable(&legacy);
        let response = world.run(&record).await;
        // legacy.png is listed as a stored illustration, so resolving it reports
        // s3_unavailable from the cached lane.
        assert_eq!(response.fallback_reason.as_deref(), Some("s3_unavailable"));
        world.resolver.allow(&legacy);
        world.resolver.unavailable.lock().unwrap().clear();
        let response = world.run(&record).await;
        assert!(response.supported, "{response:?}");
        assert!(response.plan.unwrap().source.is_none());
    }

    #[tokio::test]
    async fn virtual_fallbacks_and_illustration_limit_are_structured() {
        let parent = virtual_record(10);
        let mut world = World::new();
        world.records.push(parent.clone());
        let response = world.run(&parent).await;
        assert_eq!(
            response.fallback_reason.as_deref(),
            Some("virtual_not_supported")
        );

        world.members.insert(10, vec![1]).unwrap();
        let member = record(1, "メンバー題", "メンバー");
        world.records.push(member.clone());
        let response = world.run(&parent).await;
        // Member record is absent from the repository? It is present; its TOC
        // is missing, so discovery fails into a structured fallback.
        assert!(!response.supported);
        assert_eq!(response.fallback_reason.as_deref(), Some("section_missing"));

        // illustration_limit: 513 stored illustrations exceed the 512 cap on
        // the cached lane (which scans the stored illustration listing).
        let record = record(2, "大量", "大量");
        let keys = keys_for(&record);
        let mut world = World::new();
        world.records.push(record.clone());
        world
            .store
            .write_small(&keys.converted_text(), b"<p>cached</p>".to_vec())
            .await
            .unwrap();
        world.resolver.allow(&keys.converted_text());
        for index in 0..=BROWSER_EPUB_MAX_ILLUSTRATIONS {
            let key = keys.illustration(&format!("{index:04}.png")).unwrap();
            world.store.write_small(&key, vec![0u8]).await.unwrap();
        }
        let response = world.run(&record).await;
        assert_eq!(
            response.fallback_reason.as_deref(),
            Some("illustration_limit")
        );
    }

    #[test]
    fn manifest_identity_requires_current_schema_abi_and_digests() {
        let identity = artifact_identity_from_manifest(MANIFEST).expect("valid manifest");
        assert_eq!(identity.build_id, "ab".repeat(32));
        assert_eq!(identity.abi_version, 2);
        assert_eq!(identity.schema_version, 3);
        assert_eq!(identity.loader_sha256, "11".repeat(32));
        assert_eq!(identity.wasm_sha256, "22".repeat(32));
        let engine = engine_for_origin_from_manifest("https://narou.example/", MANIFEST).unwrap();
        assert_eq!(
            engine.loader_url,
            format!(
                "https://narou.example/assets/epub-wasm/epub_wasm.js?v={}",
                "ab".repeat(32)
            )
        );
        assert_eq!(
            engine.wasm_url,
            format!(
                "https://narou.example/assets/epub-wasm/epub_wasm_bg.wasm?v={}",
                "ab".repeat(32)
            )
        );
        for broken in [
            MANIFEST.replace("\"abi_version\": 2", "\"abi_version\": 1"),
            MANIFEST.replace("\"schema_version\": 3", "\"schema_version\": 2"),
            MANIFEST.replace(&"11".repeat(32), "not-a-digest"),
            "{}".to_string(),
        ] {
            assert!(artifact_identity_from_manifest(&broken).is_none());
            assert!(engine_for_origin_from_manifest("https://narou.example", &broken).is_none());
        }
    }

    #[test]
    fn converted_text_reference_scan_matches_image_rules() {
        assert_eq!(
            line_image_references(r#"<p><img src="挿絵/a.png" alt="x"><img src='挿絵/b.jpg'></p>"#),
            vec!["挿絵/a.png".to_string(), "挿絵/b.jpg".to_string()]
        );
        assert_eq!(
            line_image_references(
                "［＃挿絵（挿絵/c.png）入る］と<img src=\"https://evil.invalid/x.png\">"
            ),
            vec!["挿絵/c.png".to_string()]
        );
        assert!(line_image_references(r#"<img src="cover.jpg">"#).is_empty());
        assert_eq!(normalize_image_path("a//b.png"), None);
        assert_eq!(normalize_image_path("挿絵/../a.png"), None);
        let names = vec!["挿絵/known.png".to_string()];
        let pending = vec!["挿絵/pending.png".to_string()];
        let probed = HashSet::from(["挿絵/probed.png".to_string()]);
        assert!(probe_should_stat("挿絵/new.png", &names, &pending, &probed));
        assert!(!probe_should_stat("cover.png", &names, &pending, &probed));
        assert!(!probe_should_stat(
            "挿絵/known.png",
            &names,
            &pending,
            &probed
        ));
        assert!(!probe_should_stat(
            "挿絵/pending.png",
            &names,
            &pending,
            &probed
        ));
        assert!(!probe_should_stat(
            "挿絵/probed.png",
            &names,
            &pending,
            &probed
        ));
    }
}
