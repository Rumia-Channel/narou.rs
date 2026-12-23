//! EPUB HTTP boundary: one heavy permit, immutable stages, bounded ZIP writes.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use chrono::{Duration, SecondsFormat, Utc};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use narou_rs::application::browser_epub::{
    BROWSER_EPUB_MAX_ILLUSTRATIONS, BROWSER_EPUB_SCHEMA_VERSION, BROWSER_EPUB_URL_TTL_SECONDS,
    BrowserEpubInput, BrowserEpubNovel, BrowserEpubOptions, BrowserEpubPlan,
    BrowserEpubPlanResponse, BrowserImageCompressOptions,
};
use narou_rs::application::convert::ConvertedText;
use narou_rs::application::novel_access::{NovelAccess, NovelReadLease, NovelReadScope};
use narou_rs::epub_lite::{self, ChunkSink, EpubStreamWriter, StreamingBuild, StreamingPreparation};
use narou_rs::platform::{AssetStore, AssetStream, ObjectKey, StagedAsset};
use worker::{Env, Method, Request, Response, Result};

use crate::{epub_download_filename, epub_image_key, load_global_settings_map, load_illustration_index,
    load_local_settings_map, load_novel_settings, report_missing_illustrations, sanitize_content_disposition, setting_text, stream_error};
use crate::disconnect::{DisconnectSignal, disconnect_signal};

const CHUNK: usize = 64 * 1024;
pub(crate) const MAX_IMAGES: usize = 512;

/// One upstream chunk. A disconnected client ends the response instead of
/// waiting for a body nobody will read: dropping the pending read aborts the
/// upstream request, and the response never drains it to EOF.
async fn next_upstream(
    aborted: &mut DisconnectSignal,
    stream: &mut AssetStream,
) -> Result<Option<Result<Vec<u8>, narou_rs::error::NarouError>>> {
    let mut read = stream.next();
    let outcome = futures::future::poll_fn(|cx| {
        if std::pin::Pin::new(&mut aborted.future).poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        match std::pin::Pin::new(&mut read).poll(cx) {
            std::task::Poll::Ready(chunk) => std::task::Poll::Ready(Some(chunk)),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }).await;
    match outcome {
        Some(chunk) => Ok(chunk),
        None => Err(stream_error("EPUB client disconnected")),
    }
}

/// EPUB を生成して返す (認証は呼び出し側)。
pub(crate) async fn build_epub_response(
    req: &Request,
    env: &Env,
    id: i64,
    virtual_only: bool,
) -> Result<Response> {
    let services = match crate::composition::build_read_services(env).await {
        Ok(services) => services,
        Err(_) => return Response::error("Service unavailable", 503),
    };
    build_epub_with_services(req, env, &services, id, virtual_only).await
}

/// 組み立て済みの services で EPUB を返す。
///
/// 外部公開 API (`/api/v1/novels/{id}/epub`) は認証判定のために組み立てた
/// services をそのまま渡すので、同じ要求で組立を 2 回行わない。
pub(crate) async fn build_epub_with_services(
    req: &Request,
    env: &Env,
    services: &crate::composition::ReadServices,
    id: i64,
    virtual_only: bool,
) -> Result<Response> {
    let mut scope = NovelReadScope::new(&services.objects, "epub-response");
    let mut disconnect = if req.method() == Method::Head { None } else { Some(disconnect_signal(req)?) };
    let aborted = disconnect.as_ref().map(|signal| signal.future.clone());
    let result = {
    let preparation = async {
    let record = match services.app.content.read_record(&mut scope, narou_rs::platform::NovelId(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => return Response::error("Not Found", 404),
        Err(error) => return crate::webui::application_error_response(&error),
    };
    let is_virtual = record.ncode.as_deref().is_some_and(narou_rs::virtual_novel::is_virtual_ncode);
    if virtual_only && !is_virtual { return Response::error("Not Found", 404); }
    let keys = narou_rs::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory).map_err(stream_error)?;
    let prefix = narou_rs::platform::ObjectPrefix::from(keys.prefix().clone());
    let lease = scope.lease_for(&prefix).await.map_err(stream_error)?;
    let mut access = NovelAccess::read_only(lease);
    if req.method() == Method::Head {
        let local_map = load_local_settings_map(env).await;
        // メタデータだけ: 本文の変換も挿絵の stage もしない (GET と同じ
        // ヘッダだけを返すので本文の長さは載せない)。
        return epub_metadata_response(access.read().map_err(stream_error)?, services, &record, &keys, &local_map, is_virtual).await;
    }
    let Some(permit) = crate::memory_budget::try_heavy() else { return crate::memory_budget::busy_response(); };
    let (local_map, global_map, order) = futures::join!(
        load_local_settings_map(env),
        load_global_settings_map(env),
        narou_rs::application::epub_order::load(access.read().map_err(stream_error)?, &keys),
    );
    let order = order.map_err(stream_error)?;
    let push_sink = crate::push_hub::PushHubSink::shared(crate::push_hub::PushHubClient::new(env, crate::budget::SubrequestBudget::new()), None);
    let debug = narou_rs::application::debug::enabled_in_settings(&local_map);
    let context = narou_rs::application::messages::MessageContext::new(push_sink.clone(), debug);
    push_sink.run(context.scope(async {
        let mut cleanup = StageCleanup { store: services.assets.clone(), keys: Vec::new(), scratch: epub_lite::ImageScratch::default() };
        let cached = if !is_virtual && order.is_none() && crate::convert::keep_converted_text_with(&local_map) {
            ConvertedText::from_stored(services.assets.clone(), access.read().map_err(stream_error)?, keys.converted_text()).await.map_err(stream_error)?
        } else { None };
        let mut illustration_sources = BTreeMap::new();
        let (source, settings) = if let Some(source) = cached {
            cleanup.keys.push(source.key.clone());
            let settings = load_novel_settings(access.read().map_err(stream_error)?, &record, &keys, &local_map).await.map_err(stream_error)?;
            (source, settings)
        } else {
            let converted = if is_virtual {
                let persistence = narou_rs::downloader::persistence::PersistenceService::new(services.objects.clone());
                let book = crate::virtual_novels::load_book(scope.clone(), &services.db.primary_view(), &record, services.novels.as_ref(), &persistence, order.as_ref()).await.map_err(stream_error)?;
                let illustrations = book.illustrations;
                let converted = services.conversion.convert_source(&mut access, &record, book.toc, book.sections, false).await.map_err(stream_error)?;
                // Single-pass loading registers aliases as sections stream;
                // snapshot the completed map before staging illustrations.
                illustration_sources = illustrations.snapshot();
                converted
            } else if let Some(order) = order.filter(|o| o.is_custom()) {
                services.conversion.convert_ordered_epub(&mut access, &record, &order).await.map_err(stream_error)?
            } else { services.conversion.convert_only(&mut access, &record).await.map_err(stream_error)? };
            cleanup.keys.push(converted.source.key.clone());
            (converted.source, converted.settings)
        };
        let filename = epub_download_filename(&record, &settings, &local_map);
        let illust_prefix = narou_rs::platform::ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
        let (index, stored) = futures::join!(
            async {
                if is_virtual { return Ok::<_, worker::Error>(None); }
                let lease = access.read().map_err(stream_error)?;
                load_illustration_index(lease, &keys).await.map(|value| value.map(Arc::new)).map_err(stream_error)
            },
            collect_stored_illustrations(services, &keys, &illust_prefix, is_virtual, settings.enable_illust),
        );
        let index = index?;
        let (mut names, cover_image) = match stored? {
            StoredIllustrations::OverBudget => {
                return Response::error(format!("Illustrations exceed the Worker budget ({MAX_IMAGES} images)"), 413);
            }
            StoredIllustrations::Collected { names, cover } => (names, cover),
        };
        let mut options = epub_lite::EpubBuildOptions::from_settings(epub_lite::EpubSettingsInput {
            title: &record.title, author: &record.author, settings: &settings,
            has_cover_image: cover_image.is_some(), extra_assets: Vec::new(), assets_dir: None, kindle: false,
            rotate_image: local_map.get("convert.rotate-image").and_then(setting_text)
                .and_then(|value| narou_rs::converter::settings::ImageRotation::from_setting(&value)),
            image_compress: narou_rs::converter::image_compress::image_compress_options_from(|name| {
                local_map.get(name).and_then(setting_text)
            }),
        });
        let mut preparation = StreamingPreparation::scan(&source, &options, Vec::new(), index, cover_image).await.map_err(stream_error)?;
        let mut probed = std::collections::HashSet::new();
        // Probe only metadata in parallel. Body staging and image decoding
        // below still handle one image at a time, in book order.
        for group in preparation.references().chunks(4) {
            let mut pending = Vec::with_capacity(group.len());
            for reference in group {
                if !reference.starts_with("挿絵/") || names.contains(reference) || pending.contains(&reference) {
                    continue;
                }
                // Remember negative probes up to the original cache limit.
                if probed.contains(reference.as_str()) { continue; }
                if probed.len() < MAX_IMAGES { probed.insert(reference.as_str()); }
                pending.push(reference);
            }
            let keys = &keys;
            let sources = &illustration_sources;
            let probes = pending.iter().map(|reference| async move {
                let key = epub_image_key(keys, sources, reference).map_err(stream_error)?;
                services.assets.stat(&key).await.map_err(stream_error)
            });
            let results = futures::future::join_all(probes).await;
            for (reference, result) in pending.into_iter().zip(results) {
                if result?.is_none() { continue; }
                if names.len() == MAX_IMAGES { return Response::error(format!("Illustrations exceed the Worker budget ({MAX_IMAGES} images)"), 413); }
                names.push(reference.clone());
            }
        }
        if settings.enable_illust && !preparation.references().is_empty() && names.is_empty() {
            report_missing_illustrations(env, &services.objects, &keys, illust_prefix.as_ref(), is_virtual).await;
        }
        preparation.set_image_names(names).map_err(stream_error)?;
        options.extra_assets = epub_lite::narou_font_assets(preparation.uses_dakuten,
            epub_lite::epub_font_always(global_map.get("convert.epub-font").and_then(setting_text).as_deref()),
            narou_rs::converter::settings::line_height_from_value(global_map.get("line-height")));
        let mut plan = preparation.asset_plan().map_err(stream_error)?;
        let mut snapshots = BTreeMap::new();
        while let Some(request) = plan.next_request().map_err(stream_error)? {
            let source_name = request.source.to_owned();
            let snapshot = match snapshots.entry(source_name) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let key = epub_image_key(&keys, &illustration_sources, request.source).map_err(stream_error)?;
                    let stream = scope.open_key(&key, 0..u64::MAX).await.map_err(stream_error)?
                        .ok_or_else(|| stream_error(format!("missing illustration: {key}")))?;
                    let snapshot = services.assets.stage_stream(stream).await.map_err(stream_error)?;
                    cleanup.keys.push(snapshot.key.clone());
                    entry.insert(snapshot)
                }
            };
            let dimensions = epub_lite::image_metadata(services.assets.clone(), snapshot.key.clone(), snapshot.size, request.media_type).await.map_err(stream_error)?;
            plan.provide_dimensions(dimensions).map_err(stream_error)?;
        }
        let (mut assets, cover) = plan.complete().map_err(stream_error)?;
        let cover = preparation.mark_explicit_cover(&mut assets, cover);
        let (mut assets, mut cover) = epub_lite::deduplicate_assets_by_content(assets, cover, &snapshots);
        // 圧縮 (`ImageCompress`) が有効なとき、透過の無い静止画は出力が JPEG になる。
        // XHTML が参照する EPUB 内パスを `.jpg` に揃えるため、リネームは `finish` より
        // 前に行う (Lite `collect_assets` と同じ規則)。`prepare_image` のデコードは
        // 入力バイト列のマジックで決まるが、JPEG 再圧縮の判定だけは元の media type が
        // 要るので、リネーム前に控える。
        let mut original_media = BTreeMap::new();
        let mut jpeg_outputs = std::collections::HashMap::new();
        if preparation.compress_enabled() {
            for asset in &assets {
                original_media.insert(asset.source.clone(), asset.asset.media_type.clone());
                if asset.asset.media_type == "image/jpeg" { continue; }
                let Some(snapshot) = snapshots.get(&asset.source) else { continue };
                jpeg_outputs.insert(
                    asset.source.clone(),
                    epub_lite::compress_probe(services.assets.clone(), snapshot, &asset.asset.media_type).await.map_err(stream_error)?,
                );
            }
            epub_lite::apply_jpeg_renames(&mut assets, &mut cover, &jpeg_outputs);
        }
        let build = preparation.finish(&source, services.assets.clone(), assets, cover, &options).await.map_err(stream_error)?;
        cleanup.keys.push(build.fragments.key.clone());
        let StreamingBuild { book, images, config, fragments, ranges, body_start } = build;
        let mut image_assets = BTreeMap::new();
        for image in images {
            let mut snapshot = snapshots.get(&image.source).cloned().ok_or_else(|| stream_error(format!("image snapshot missing: {}", image.source)))?;
            let input_media = original_media.get(&image.source).map(String::as_str).unwrap_or(&image.media_type);
            let spec = epub_lite::PrepareImageSpec {
                ini: &config.ini, cover: image.is_cover, rotate: image.rotate,
                to_jpeg: jpeg_outputs.get(&image.source).copied().unwrap_or(false),
            };
            if let Some(transformed) = epub_lite::prepare_image(services.assets.clone(), &snapshot, input_media, spec, cleanup.scratch.clone()).await.map_err(stream_error)? {
                cleanup.keys.push(transformed.key.clone());
                snapshot = transformed;
            }
            image_assets.insert(image.epub_path, snapshot);
        }
        // No second pass can still need converted text after its XHTML snapshot.
        source.cleanup().await.map_err(stream_error)?;
        cleanup.keys.retain(|key| key != &source.key);
        drop(source); drop(options); drop(config); drop(snapshots);
        let sink = ChunkSink::new();
        let writer = book.stream_writer(sink.clone()).map_err(stream_error)?;
        let state = EpubStreamState {
            writer: Some(writer), sink, store: services.assets.clone(), fragments, ranges, body_start,
            fragment_hash: Sha256::new(), fragment_bytes: 0,
            fragment_stream: None, fragment_pending: Vec::new(), fragment_offset: 0, fragments_finished: false,
            images: image_assets, active: None, cleanup,
            permit: Some(permit), context: narou_rs::application::messages::MessageContext::new(push_sink.clone(), debug),
            messages: push_sink.clone(),
            // The client's disconnect ends the response and aborts the pending
            // upstream read; it never drains the remaining body to EOF.
            disconnect: disconnect.take().expect("GET builds an EPUB body"),
        };
        let stream = futures::stream::unfold(state, |mut state| async move {
            let context = state.context.clone();
            let messages = state.messages.clone();
            messages.run(context.scope(async move {
                let next = state.next_chunk().await;
                match next {
                    Ok(Some(chunk)) => Some((Ok(chunk), state)),
                    Ok(None) => None,
                    Err(error) => {
                        state.writer = None; state.active = None;
                        state.fragment_stream = None; state.fragment_pending = Vec::new();
                        let _ = state.cleanup.finish().await;
                        state.permit.take();
                        Some((Err(error), state))
                    }
                }
            })).await
        });
        worker::ResponseBuilder::new().with_header("Content-Type", "application/epub+zip")?
            .with_header("Cache-Control", "no-store")?
            .with_header("Content-Disposition", &sanitize_content_disposition(&filename))?
            .from_stream(stream)
    })).await
    };
    futures::pin_mut!(preparation);
    match aborted {
        Some(aborted) => match futures::future::select(preparation, aborted).await {
            futures::future::Either::Left((result, _)) => result,
            // Leaving this block drops the preparation future and every
            // pending fetch before the original reader scope is released.
            futures::future::Either::Right(_) => Err(stream_error("EPUB client disconnected")),
        },
        None => preparation.await,
    }
    };
    let result = match result {
        Err(worker::Error::RustError(message)) => {
            let app_error = narou_rs::application::ApplicationError::Platform(message);
            let (status, _) = narou_rs::application::external_api::http_error(&app_error);
            if status != 500 {
                crate::webui::application_error_response(&app_error)
            } else {
                Err(worker::Error::RustError(app_error.message().to_owned()))
            }
        }
        other => other,
    };
    crate::webui::leased_response(result, scope).await
}

/// Browser EPUB conversion plan response.
///
/// The cached converted-text lane mirrors the cached branch of
/// [`build_epub_with_services`] exactly: a non-virtual novel, without a
/// saved EPUB order, whose converted text is kept (`convert.keep-txt`) and
/// presignable from S3. Every other case (virtual novels, custom/reset
/// EPUB order, `keep-txt` off, missing/non-S3 converted text) is planned
/// from the raw TOC/sections by the `browser_epub_source` module instead
/// of falling back. Anything unresolvable returns a structured
/// `supported:false` plan response (HTTP 200) so the client can fall back
/// to the server-side EPUB path; a missing novel keeps the existing
/// application 404. Like the cached lane, the converted text is scanned
/// and its `挿絵/` references probed, so illustrations that exist only in
/// the S3 dedup pool are included in the plan. Presigned URLs are never
/// logged.
pub(crate) async fn browser_epub_plan_response(
    req: &Request,
    env: &Env,
    services: &crate::composition::ReadServices,
    id: i64,
) -> Result<Response> {
    if !matches!(req.method(), Method::Get | Method::Head) {
        return Response::error("Method Not Allowed", 405);
    }
    let mut scope = NovelReadScope::new(&services.objects, "browser-epub-plan");
    let result = async {
        let record = match services.app.content.read_record(&mut scope, narou_rs::platform::NovelId(id)).await {
            Ok(Some(record)) => record,
            Ok(None) => return Response::error("Not Found", 404),
            Err(error) => return crate::webui::application_error_response(&error),
        };
        let is_virtual = record.ncode.as_deref().is_some_and(narou_rs::virtual_novel::is_virtual_ncode);
        let keys = narou_rs::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory).map_err(stream_error)?;
        let prefix = narou_rs::platform::ObjectPrefix::from(keys.prefix().clone());
        let lease = scope.lease_for(&prefix).await.map_err(stream_error)?;
        let mut access = NovelAccess::read_only(lease);
        let (local_map, global_map, order) = futures::join!(
            crate::load_local_settings_map_fresh(env),
            crate::load_global_settings_map_fresh(env),
            narou_rs::application::epub_order::load(access.read().map_err(stream_error)?, &keys),
        );
        let order = order.map_err(stream_error)?;
        // Web UI のグローバル設定 (既定 true)。OFF なら plan を発行せず、
        // クライアントは従来の Worker EPUB 生成へフォールバックする。
        if !narou_rs::setting_core::browser_epub_enabled(&global_map, true) {
            return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("browser_epub_disabled"));
        }
        let origin = req.url().ok().map(|url| url.origin().ascii_serialization()).unwrap_or_default();
        let Some(engine) = crate::epub_engine::engine_for_origin(&origin) else {
            return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("engine_unavailable"));
        };
        let expires_at = (Utc::now() + Duration::seconds(BROWSER_EPUB_URL_TTL_SECONDS as i64))
            .to_rfc3339_opts(SecondsFormat::AutoSi, true);
        let d1 = crate::d1_object_store::D1ObjectStore::new(services.db.clone());
        let text_key = keys.converted_text();
        // Cached lane only when it mirrors the server exactly AND the
        // converted text resolves to a presignable S3 input with a digest
        // to scan. Anything else renders from raw sources.
        let cached_text = if cached_lane_eligible(is_virtual, order.is_some(), crate::convert::keep_converted_text_with(&local_map)) {
            match resolve_text_input(services, &d1, &text_key, &expires_at).await? {
                Ok(input) if input.sha256.is_some() => Some(input),
                _ => None,
            }
        } else { None };
        match cached_text {
        Some(text_input) => {
        let settings = load_novel_settings(access.read().map_err(stream_error)?, &record, &keys, &local_map).await.map_err(stream_error)?;
        let filename = epub_download_filename(&record, &settings, &local_map);
        let illust_prefix = narou_rs::platform::ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
        let (index, stored) = futures::join!(
            async {
                let lease = access.read().map_err(stream_error)?;
                load_illustration_index(lease, &keys).await.map(|value| value.map(Arc::new)).map_err(stream_error)
            },
            collect_stored_illustrations(services, &keys, &illust_prefix, false, settings.enable_illust),
        );
        let index = index?;
        let (mut names, cover) = match stored? {
            StoredIllustrations::OverBudget => {
                return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("illustration_limit"));
            }
            StoredIllustrations::Collected { names, cover } => (names, cover),
        };
        // Replicate the cached lane's reference probe: illustrations that
        // exist only in the S3 dedup pool (or otherwise missed by the stored
        // listing) are discoverable only by scanning the converted text and
        // stat-ing its `挿絵/` references. This is a read-only scan of the
        // real converted-text key — no staging or writes — and the snapshot
        // handle is simply dropped afterwards (never `cleanup()`ed: it
        // names the actual input object, not a stage).
        let text_sha256 = match &text_input.sha256 {
            Some(sha256) => sha256.clone(),
            // The snapshot replay verifies size + SHA-256; a text reference
            // without a recorded digest cannot be scanned safely.
            None => return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("text_not_s3")),
        };
        let source = ConvertedText::from_snapshot(services.assets.clone(), text_key.clone(), text_input.size, text_sha256);
        let epub_options = epub_lite::EpubBuildOptions::from_settings(epub_lite::EpubSettingsInput {
            title: &record.title, author: &record.author, settings: &settings,
            has_cover_image: cover.is_some(), extra_assets: Vec::new(), assets_dir: None, kindle: false,
            rotate_image: local_map.get("convert.rotate-image").and_then(setting_text)
                .and_then(|value| narou_rs::converter::settings::ImageRotation::from_setting(&value)),
            image_compress: narou_rs::converter::image_compress::image_compress_options_from(|name| {
                local_map.get(name).and_then(setting_text)
            }),
        });
        let preparation = StreamingPreparation::scan(&source, &epub_options, Vec::new(), index.clone(), cover).await.map_err(stream_error)?;
        let sources = BTreeMap::new();
        let mut probed = HashSet::new();
        // Probe only metadata in parallel, exactly like the cached lane.
        for group in preparation.references().chunks(4) {
            let mut pending: Vec<String> = Vec::with_capacity(group.len());
            for reference in group {
                if !probe_should_stat(reference, &names, &pending, &probed) { continue; }
                // Remember negative probes up to the original cache limit.
                if probed.len() < MAX_IMAGES { probed.insert(reference.clone()); }
                pending.push(reference.clone());
            }
            let keys = &keys;
            let sources = &sources;
            let probes = pending.iter().map(|reference| async move {
                let key = epub_image_key(keys, sources, reference).map_err(stream_error)?;
                services.assets.stat(&key).await.map_err(stream_error)
            });
            let results = futures::future::join_all(probes).await;
            for (reference, result) in pending.into_iter().zip(results) {
                if result?.is_none() { continue; }
                if names.len() == MAX_IMAGES {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("illustration_limit"));
                }
                names.push(reference);
            }
        }
        drop(preparation); drop(epub_options); drop(source);
        let mut inputs = vec![text_input];
        let mut seen: HashSet<String> = HashSet::from([text_key.as_ref().to_string()]);
        let mut candidate_keys = Vec::new();
        let mut candidate_slots = Vec::with_capacity(names.len());
        for name in &names {
            let logical = epub_image_key(&keys, &sources, name).map_err(stream_error)?.into_owned();
            if seen.insert(logical.as_ref().to_string()) {
                candidate_keys.push(logical);
                candidate_slots.push(true);
            } else {
                candidate_slots.push(false);
            }
        }
        let mut resolved = resolve_illustration_inputs(services, &d1, &candidate_keys, &expires_at, false).await?.into_iter();
        for is_new in candidate_slots {
            if inputs.len() > BROWSER_EPUB_MAX_ILLUSTRATIONS {
                return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("illustration_limit"));
            }
            if !is_new { continue; }
            match resolved.next().expect("illustration candidate state") {
                IllustrationLookup::Ready(input) => inputs.push(input),
                IllustrationLookup::Missing | IllustrationLookup::Tombstone => {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported("illustrations_not_s3"));
                }
                IllustrationLookup::Unavailable(reason) => {
                    return browser_epub_plan_json(BrowserEpubPlanResponse::unsupported(reason));
                }
            }
        }
        let options = browser_epub_options(&record, &settings, cover, &local_map, &global_map);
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
            illustration_index: index.and_then(|value| serde_json::to_value(&*value).ok()),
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
        None => crate::browser_epub_source::browser_epub_source_plan(env, services, &mut access, &mut scope, &record, &keys, is_virtual, order.as_ref(), &local_map, &global_map, engine, &expires_at).await,
        }
    }.await;
    // All source inputs are resolved before the plan response is serialized
    // or streamed. Retire every retained member admission now so response
    // progress never depends on renewing idle leases.
    let _ = scope.release_leases().await;
    crate::webui::leased_response(result, scope).await
}

pub(crate) fn browser_epub_plan_json(response: BrowserEpubPlanResponse) -> Result<Response> {
    let mut response = Response::from_json(&response)?;
    response.headers_mut().set("Cache-Control", "no-store")?;
    Ok(response)
}

/// Cached-lane eligibility, mirroring `build_epub_with_services` exactly:
/// non-virtual, no saved EPUB order (`load` is `None`), converted text kept.
/// Anything else (or a missing/non-S3 converted text) uses the source
/// render lane instead of a fallback.
fn cached_lane_eligible(is_virtual: bool, order_present: bool, keep_converted_text: bool) -> bool {
    !is_virtual && !order_present && keep_converted_text
}

/// Whether one scanned text reference still needs a metadata probe: only
/// `挿絵/` references not already collected, not already pending in this
/// group, and not remembered from an earlier negative probe. Mirrors the
/// cached lane's probe selection in `build_epub_with_services`.
fn probe_should_stat(reference: &str, names: &[String], pending: &[String], probed: &HashSet<String>) -> bool {
    reference.starts_with("挿絵/")
        && !names.iter().any(|name| name == reference)
        && !pending.iter().any(|name| name == reference)
        && !probed.contains(reference)
}

/// A transfer-reference row wins over every ordinary tier. Only an `s3`
/// backend can be presigned; `d1`/`deleted` (and anything else) cannot.
fn transfer_backend_fallback(is_text: bool, backend: &str) -> Option<&'static str> {
    if backend == "s3" { return None; }
    Some(if is_text { "text_not_s3" } else { "illustrations_not_s3" })
}

pub(crate) fn browser_input(
    key: &ObjectKey, role: &str, url: String, size: u64, stored_size: u64,
    encoding: &str, crc32: u32, sha256: Option<String>, expires_at: &str,
) -> BrowserEpubInput {
    BrowserEpubInput {
        key: key.as_ref().to_string(), role: role.to_string(), url, size, stored_size,
        encoding: encoding.to_string(), crc32, sha256, expires_at: expires_at.to_string(),
    }
}

pub(crate) fn non_empty(value: String) -> Option<String> { (!value.is_empty()).then_some(value) }

/// Resolve the converted-text input: transfer reference first, then the
/// `content_objects` row. No legacy D1 fallback is presignable.
async fn resolve_text_input(
    services: &crate::composition::ReadServices,
    d1: &crate::d1_object_store::D1ObjectStore,
    key: &ObjectKey,
    expires_at: &str,
) -> Result<std::result::Result<BrowserEpubInput, &'static str>> {
    if let Some(row) = d1.transfer_reference(key).await.map_err(stream_error)? {
        if let Some(reason) = transfer_backend_fallback(true, &row.backend) { return Ok(Err(reason)); }
        let Some(s3) = &services.s3_presign else { return Ok(Err("s3_unavailable")); };
        let url = s3.presign_storage_key(&row.blob_key, BROWSER_EPUB_URL_TTL_SECONDS);
        return Ok(Ok(browser_input(key, "text", url, row.size, row.size, "none", 0, non_empty(row.sha256), expires_at)));
    }
    let Some(s3) = &services.s3_presign else { return Ok(Err("s3_unavailable")); };
    let content = crate::content_store::ContentStore::new(services.db.clone(), s3.clone(), s3.clone());
    let Some(reference) = content.content_object_reference(key).await.map_err(stream_error)? else {
        return Ok(Err("not_cached"));
    };
    let encoding = match narou_rs::platform::ObjectEncoding::parse(&reference.encoding) {
        Ok(encoding) => encoding.as_str().to_string(),
        Err(_) => return Ok(Err("text_not_s3")),
    };
    let url = s3.presign_storage_key(&reference.blob_key, BROWSER_EPUB_URL_TTL_SECONDS);
    Ok(Ok(browser_input(key, "text", url, reference.size, reference.stored_size, &encoding, reference.crc32, non_empty(reference.sha256), expires_at)))
}

/// Result of resolving one planned illustration. `Missing`/`Tombstone` exist
/// only for callers that also discovered candidates by existence probing;
/// the other lanes treat them like an unavailable illustration.
pub(crate) enum IllustrationLookup {
    Missing,
    Tombstone,
    Unavailable(&'static str),
    Ready(BrowserEpubInput),
}

type NativeIllustrationResult = Result<(usize, Option<(narou_rs::platform::ObjectMetadata, String)>)>;
type OrdinaryIllustrationResult = Result<(usize, narou_rs::platform::ObjectMetadata, String)>;

/// Resolve illustration inputs in input order: one batched transfer-reference
/// lookup, then bounded (four-wide) existence probes and legacy-layout presign
/// checks only for keys without a reference. `probe_unmapped_without_s3`
/// preserves normal/virtual source-lane discovery: they stat every candidate
/// before deciding whether a non-S3 illustration is a fallback or merely
/// unreferenced. Cached/metadata lanes keep the original early
/// `illustrations_not_s3` answer without touching ordinary storage when no S3
/// illustration store exists.
pub(crate) async fn resolve_illustration_inputs(
    services: &crate::composition::ReadServices,
    d1: &crate::d1_object_store::D1ObjectStore,
    keys: &[ObjectKey],
    expires_at: &str,
    probe_unmapped_without_s3: bool,
) -> Result<Vec<IllustrationLookup>> {
    if keys.is_empty() { return Ok(Vec::new()); }
    let transfers = d1.transfer_references_many(keys).await.map_err(stream_error)?;
    let mut resolved: Vec<Option<IllustrationLookup>> = Vec::with_capacity(keys.len());
    let mut ordinary = Vec::new();
    let mut native_illustrations = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        let Some(row) = transfers.get(key.as_ref()) else {
            if let Some(store) = services.s3_illustrations.as_ref()
                && narou_rs::platform::split_store::is_illustration_key(key)
            {
                // SplitStore routes illustration keys to this same S3 store.
                // Its combined probe returns the final layout's URL without
                // repeating the pool-existence GET before presigning.
                resolved.push(None);
                native_illustrations.push((index, store.clone()));
            } else if !probe_unmapped_without_s3 && services.s3_illustrations.is_none() {
                resolved.push(Some(IllustrationLookup::Unavailable("illustrations_not_s3")));
            } else {
                resolved.push(None);
                ordinary.push(index);
            }
            continue;
        };
        let state = if row.backend == "deleted" {
            IllustrationLookup::Tombstone
        } else if let Some(reason) = transfer_backend_fallback(false, &row.backend) {
            IllustrationLookup::Unavailable(reason)
        } else if let Some(s3) = &services.s3_presign {
            let url = s3.presign_storage_key(&row.blob_key, BROWSER_EPUB_URL_TTL_SECONDS);
            IllustrationLookup::Ready(browser_input(key, "illustration", url, row.size, row.size, "none", 0, non_empty(row.sha256.clone()), expires_at))
        } else {
            IllustrationLookup::Unavailable("s3_unavailable")
        };
        resolved.push(Some(state));
    }
    if !native_illustrations.is_empty() {
        let found: Vec<NativeIllustrationResult> = futures::stream::iter(native_illustrations.into_iter().map(|(index, store)| {
            let key = &keys[index];
            async move {
                let resolved = store.stat_with_presigned_get(key, BROWSER_EPUB_URL_TTL_SECONDS).await.map_err(stream_error)?;
                Ok((index, resolved))
            }
        })).buffered(4).collect().await;
        for item in found {
            let (index, resolved_object) = item?;
            let state = match resolved_object {
                None => IllustrationLookup::Missing,
                Some((metadata, url)) => IllustrationLookup::Ready(browser_input(
                    &keys[index], "illustration", url, metadata.size, metadata.size, "none", 0, None, expires_at,
                )),
            };
            resolved[index] = Some(state);
        }
    }
    if !ordinary.is_empty() {
        let stats: Vec<Result<Option<narou_rs::platform::ObjectMetadata>>> = futures::stream::iter(ordinary.iter().map(|&index| {
            let key = &keys[index];
            async move { services.ordinary_assets.stat(key).await.map_err(stream_error) }
        })).buffered(4).collect().await;
        let mut pending_presign = Vec::new();
        for (&index, stat) in ordinary.iter().zip(stats) {
            let metadata = stat?;
            let state = match metadata {
                None => IllustrationLookup::Missing,
                Some(metadata) => match &services.s3_illustrations {
                    None => IllustrationLookup::Unavailable("illustrations_not_s3"),
                    Some(_) => {
                        pending_presign.push((index, metadata));
                        continue;
                    }
                },
            };
            resolved[index] = Some(state);
        }
        if !pending_presign.is_empty() {
            let store = services.s3_illustrations.as_ref().expect("ordinary illustrations with an S3 store");
            let signed: Vec<OrdinaryIllustrationResult> = futures::stream::iter(pending_presign.into_iter().map(|(index, metadata)| {
                let key = &keys[index];
                let store = store.clone();
                async move {
                    let url = store.presign_get_url_prefer_existing(key, BROWSER_EPUB_URL_TTL_SECONDS).await.map_err(stream_error)?;
                    Ok((index, metadata, url))
                }
            })).buffered(4).collect().await;
            for item in signed {
                let (index, metadata, url) = item?;
                resolved[index] = Some(IllustrationLookup::Ready(browser_input(
                    &keys[index], "illustration", url, metadata.size, metadata.size, "none", 0, None, expires_at,
                )));
            }
        }
    }
    Ok(resolved.into_iter().map(|state| state.expect("every illustration key resolved")).collect())
}

/// Resolve the wire conversion options from the same settings values the
/// server-side EPUB build uses (see `build_epub_with_services`).
pub(crate) fn browser_epub_options(
    record: &narou_rs::db::NovelRecord,
    settings: &narou_rs::converter::settings::NovelSettings,
    cover: Option<&str>,
    local_map: &std::collections::HashMap<String, serde_yaml::Value>,
    global_map: &std::collections::HashMap<String, serde_yaml::Value>,
) -> BrowserEpubOptions {
    let rotate_image = local_map.get("convert.rotate-image").and_then(setting_text)
        .and_then(|value| narou_rs::converter::settings::ImageRotation::from_setting(&value))
        .map(|rotation| match rotation {
            narou_rs::converter::settings::ImageRotation::Off => "off",
            narou_rs::converter::settings::ImageRotation::Cw90 => "cw90",
            narou_rs::converter::settings::ImageRotation::Ccw90 => "ccw90",
        }.to_string());
    let image_compress = narou_rs::converter::image_compress::image_compress_options_from(|name| {
        local_map.get(name).and_then(setting_text)
    }).map(|options| BrowserImageCompressOptions {
        compress: options.compress, jpeg_quality: options.jpeg_quality,
        max_width: options.max_width, max_height: options.max_height,
    });
    BrowserEpubOptions {
        title: record.title.clone(),
        author: record.author.clone(),
        vertical: !settings.enable_yokogaki,
        cover_from_first_image: settings.enable_illust && cover.is_some(),
        font_always: narou_rs::epub_lite::epub_font_always(
            global_map.get("convert.epub-font").and_then(setting_text).as_deref()),
        line_height: narou_rs::converter::settings::line_height_from_value(global_map.get("line-height")),
        rotate_image,
        image_compress,
    }
}

/// 保存済みの挿絵 (cover と `挿絵/` の一覧) を集めた結果。
pub(crate) enum StoredIllustrations {
    /// 収集できた (cover は `None` のこともある)。
    Collected { names: Vec<String>, cover: Option<&'static str> },
    /// Worker の枚数上限を超えた (GET は 413 で返す)。
    OverBudget,
}

/// 保存済みの挿絵を集める (cover 判定と `挿絵/` の一覧)。
///
/// `GET` の本文生成と `HEAD` のメタデータ判定で同じ判定を使うので、
/// 枚数上限 (413) の判定はどちらの経路でも同じになる。
pub(crate) async fn collect_stored_illustrations(
    services: &crate::composition::ReadServices,
    keys: &narou_rs::platform::NovelObjectKeys,
    illust_prefix: &narou_rs::platform::ObjectPrefix,
    is_virtual: bool,
    enable_illust: bool,
) -> Result<StoredIllustrations> {
    let mut names = Vec::new();
    let mut cover = None;
    if enable_illust {
        let filenames = narou_rs::converter::render::COVER_IMAGE_NAMES;
        let [first, second, third] = filenames.map(|name| keys.prefix().join(name));
        let candidates = [first.map_err(stream_error)?, second.map_err(stream_error)?, third.map_err(stream_error)?];
        // A novel directory named 挿絵 can route its images to the large tier.
        // Preserve the regular store dispatch in that case.
        if candidates.iter().any(narou_rs::platform::split_store::is_large_asset_key) {
            for (filename, key) in filenames.into_iter().zip(&candidates) {
                if services.assets.stat(key).await.map_err(stream_error)?.is_some() {
                    cover = Some(filename);
                    break;
                }
            }
        } else if let Some(key) = crate::d1_object_store::D1ObjectStore::first_cover_key(&services.db, &candidates)
            .await.map_err(stream_error)?
        {
            cover = filenames.into_iter().zip(&candidates)
                .find_map(|(name, candidate)| (candidate.as_ref() == key.as_str()).then_some(name));
        }
        if let Some(filename) = cover { names.push(filename.to_owned()); }
    }
    if !is_virtual {
        let mut request = narou_rs::platform::ObjectListRequest::new(illust_prefix.clone(), 100.try_into().unwrap());
        loop {
            let page = services.objects.list_page(&request).await.map_err(stream_error)?;
            for meta in page.objects {
                let name = meta.key.as_ref().rsplit('/').next().unwrap_or_default();
                if !epub_lite::is_supported_image(name) { continue; }
                if names.len() == MAX_IMAGES { return Ok(StoredIllustrations::OverBudget); }
                names.push(format!("挿絵/{name}"));
            }
            match page.next_cursor { Some(cursor) => request.cursor = Some(cursor), None => break }
        }
    }
    Ok(StoredIllustrations::Collected { names, cover })
}

/// `HEAD` の応答 (本文なし)。
///
/// 本文を準備しないので長さは分からない: `Content-Length` も
/// `Accept-Ranges` も載せない (`GET` の応答も同じヘッダだけだから)。
async fn epub_metadata_response(
    lease: &mut NovelReadLease,
    services: &crate::composition::ReadServices,
    record: &narou_rs::db::NovelRecord,
    keys: &narou_rs::platform::NovelObjectKeys,
    local_map: &std::collections::HashMap<String, serde_yaml::Value>,
    is_virtual: bool,
) -> Result<Response> {
    let settings = load_novel_settings(lease, record, keys, local_map).await.map_err(stream_error)?;
    let filename = epub_download_filename(record, &settings, local_map);
    let illust_prefix = narou_rs::platform::ObjectPrefix::new(format!("{}/挿絵", keys.prefix().as_ref())).map_err(stream_error)?;
    if matches!(collect_stored_illustrations(services, keys, &illust_prefix, is_virtual, settings.enable_illust).await?, StoredIllustrations::OverBudget) {
        return Response::error(format!("Illustrations exceed the Worker budget ({MAX_IMAGES} images)"), 413);
    }
    Ok(worker::ResponseBuilder::new().with_header("Content-Type", "application/epub+zip")?
        .with_header("Cache-Control", "no-store")?
        .with_header("Content-Disposition", &sanitize_content_disposition(&filename))?.empty())
}

struct StageCleanup { store: Arc<dyn AssetStore>, keys: Vec<ObjectKey>, scratch: epub_lite::ImageScratch }
impl StageCleanup {
    async fn finish(&mut self) -> Result<()> {
        self.keys.extend(self.scratch.take_keys());
        let mut failed = Vec::new();
        let mut error = None;
        // Cleanup remains part of the download deadline. Retain failed keys
        // and report errors in input order, without detached background work.
        let store = &self.store;
        let deletes = std::mem::take(&mut self.keys).into_iter().map(|key| async move {
            let result = store.delete(&key).await;
            (key, result)
        });
        let mut pending = futures::stream::iter(deletes).buffered(4);
        while let Some((key, result)) = pending.next().await {
            if let Err(value) = result { error = Some(stream_error(value)); failed.push(key); }
        }
        self.keys = failed;
        error.map_or(Ok(()), Err)
    }
}
// Cancellation performs no detached work: each private stage already has a
// durable reservation/expiry journal. EOF and errors call finish() inline;
// dropped responses rely on the scheduled staging collector.

enum EntryInput {
    Bytes { bytes: Vec<u8>, offset: usize },
    Stream { stream: AssetStream, remaining: u64, hash: Sha256, expected: String },
}
struct EpubStreamState {
    writer: Option<EpubStreamWriter<ChunkSink>>,
    sink: ChunkSink,
    store: Arc<dyn AssetStore>,
    fragments: StagedAsset,
    fragment_hash: Sha256,
    fragment_bytes: u64,
    fragment_stream: Option<AssetStream>,
    fragment_pending: Vec<u8>,
    fragment_offset: usize,
    fragments_finished: bool,
    ranges: Vec<Range<u64>>,
    body_start: usize,
    images: BTreeMap<String, StagedAsset>,
    active: Option<EntryInput>,
    cleanup: StageCleanup,
    permit: Option<crate::memory_budget::MemoryPermit>,
    context: narou_rs::application::messages::MessageContext,
    messages: Arc<crate::push_hub::PushHubSink>,
    /// The client's disconnect, awaited by every pending upstream read.
    disconnect: DisconnectSignal,
}
impl EpubStreamState {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let buffered = self.sink.take();
            if !buffered.is_empty() { return Ok(Some(buffered)); }
            if self.writer.is_none() {
                self.cleanup.finish().await?;
                self.permit.take();
                return Ok(None);
            }
            if let Some(active) = &mut self.active {
                let chunk = match active {
                    EntryInput::Bytes { bytes, offset } if *offset < bytes.len() => {
                        let end = (*offset + CHUNK).min(bytes.len());
                        self.writer.as_mut().unwrap().write_chunk(&bytes[*offset..end]).map_err(stream_error)?;
                        *offset = end;
                        continue;
                    }
                    EntryInput::Stream { stream, remaining, hash, expected } => {
                        // A pending upstream read never outlives the client:
                        // the disconnect drops the read, which aborts the
                        // upstream request instead of draining it to EOF.
                        match next_upstream(&mut self.disconnect, stream).await? {
                            Some(bytes) => {
                                let bytes = bytes.map_err(stream_error)?;
                                if bytes.len() > CHUNK || bytes.len() as u64 > *remaining {
                                    return Err(stream_error("invalid EPUB image stream length"));
                                }
                                *remaining -= bytes.len() as u64;
                                hash.update(&bytes);
                                Some(bytes)
                            }
                            None => {
                                if *remaining != 0 || hex::encode(hash.clone().finalize()) != *expected {
                                    return Err(stream_error("EPUB image stage integrity mismatch"));
                                }
                                None
                            }
                        }
                    }
                    _ => None,
                };
                if let Some(bytes) = chunk { self.writer.as_mut().unwrap().write_chunk(&bytes).map_err(stream_error)?; }
                else { self.active = None; self.writer.as_mut().unwrap().end_current().map_err(stream_error)?; }
                continue;
            }
            let info = self.writer.as_ref().unwrap().next_entry();
            let Some(info) = info else {
                if !self.fragments_finished || self.fragment_bytes != self.fragments.size || hex::encode(self.fragment_hash.clone().finalize()) != self.fragments.sha256 {
                    return Err(stream_error("EPUB fragment stage integrity mismatch"));
                }
                self.writer.take().unwrap().finish().map_err(stream_error)?;
                continue;
            };
            let input = if let Some(path) = &info.asset_path {
                let asset = self.images.get(path).ok_or_else(|| stream_error(format!("unexpected EPUB image: {path}")))?;
                let stream = self.store.read_stream(&asset.key).await.map_err(stream_error)?
                    .ok_or_else(|| stream_error(format!("missing EPUB image stage: {}", asset.key)))?;
                EntryInput::Stream { stream, remaining: asset.size, hash: Sha256::new(), expected: asset.sha256.clone() }
            } else {
                let fragment = if let Some(index) = info.section_index {
                    let range = index.checked_sub(self.body_start).and_then(|index| self.ranges.get(index))
                        .ok_or_else(|| stream_error("EPUB section index mismatch"))?.clone();
                    Some(self.read_fragment(range).await?)
                } else { None };
                let bytes = self.writer.as_mut().unwrap().render_current(fragment.as_deref()).map_err(stream_error)?;
                EntryInput::Bytes { bytes, offset: 0 }
            };
            self.active = Some(input);
            self.writer.as_mut().unwrap().begin_current().map_err(stream_error)?;
        }
    }
    async fn read_fragment(&mut self, range: Range<u64>) -> Result<String> {
        if range.start != self.fragment_bytes { return Err(stream_error("EPUB fragment replay order mismatch")); }
        if self.fragment_stream.is_none() && !self.fragments_finished {
            self.fragment_stream = Some(self.store.read_stream(&self.fragments.key).await.map_err(stream_error)?
                .ok_or_else(|| stream_error("EPUB fragment stage missing"))?);
        }
        let length = usize::try_from(range.end - range.start).map_err(stream_error)?;
        let mut bytes = Vec::with_capacity(length);
        while bytes.len() < length {
            if self.fragment_offset == self.fragment_pending.len() {
                let stream = self.fragment_stream.as_mut().ok_or_else(|| stream_error("EPUB fragments ended early"))?;
                let chunk = next_upstream(&mut self.disconnect, stream).await?
                    .ok_or_else(|| stream_error("truncated EPUB fragment"))?.map_err(stream_error)?;
                if chunk.len() > CHUNK || self.fragment_bytes + chunk.len() as u64 > self.fragments.size {
                    return Err(stream_error("invalid EPUB fragment stream length"));
                }
                self.fragment_pending = chunk;
                self.fragment_offset = 0;
                if self.fragment_pending.is_empty() { continue; }
            }
            let count = (length - bytes.len()).min(self.fragment_pending.len() - self.fragment_offset);
            let end = self.fragment_offset + count;
            let chunk = &self.fragment_pending[self.fragment_offset..end];
            bytes.extend_from_slice(chunk);
            self.fragment_hash.update(chunk);
            self.fragment_bytes += count as u64;
            self.fragment_offset = end;
        }
        if self.fragment_bytes == self.fragments.size && !self.fragments_finished {
            if self.fragment_offset != self.fragment_pending.len() { return Err(stream_error("extra EPUB fragment bytes")); }
            let mut stream = self.fragment_stream.take().ok_or_else(|| stream_error("EPUB fragment stream missing"))?;
            while let Some(chunk) = next_upstream(&mut self.disconnect, &mut stream).await? {
                if !chunk.map_err(stream_error)?.is_empty() { return Err(stream_error("extra EPUB fragment bytes")); }
            }
            self.fragment_pending.clear();
            self.fragment_offset = 0;
            self.fragments_finished = true;
        }
        String::from_utf8(bytes).map_err(stream_error)
    }
}

#[cfg(test)]
mod browser_epub_plan_tests {
    use super::*;

    #[test]
    fn cached_lane_eligible_mirrors_server_cached_branch() {
        assert!(cached_lane_eligible(false, false, true));
        assert!(!cached_lane_eligible(true, false, true));
        assert!(!cached_lane_eligible(false, true, true));
        assert!(!cached_lane_eligible(false, false, false));
        assert!(!cached_lane_eligible(true, true, false));
    }

    #[test]
    fn transfer_backend_fallback_only_signs_s3() {
        assert_eq!(transfer_backend_fallback(true, "s3"), None);
        assert_eq!(transfer_backend_fallback(false, "s3"), None);
        assert_eq!(transfer_backend_fallback(true, "d1"), Some("text_not_s3"));
        assert_eq!(transfer_backend_fallback(true, "deleted"), Some("text_not_s3"));
        assert_eq!(transfer_backend_fallback(false, "d1"), Some("illustrations_not_s3"));
        assert_eq!(transfer_backend_fallback(false, "deleted"), Some("illustrations_not_s3"));
    }

    #[test]
    fn probe_should_stat_matches_the_cached_lane_selection() {
        let names = vec!["挿絵/既存.jpg".to_string()];
        let pending = vec!["挿絵/保留.jpg".to_string()];
        let probed: HashSet<String> = HashSet::from(["挿絵/不在.jpg".to_string()]);
        // A fresh pool-only reference is probed (the bug this fixes).
        assert!(probe_should_stat("挿絵/プールだけ.jpg", &names, &pending, &probed));
        assert!(!probe_should_stat("cover.jpg", &names, &pending, &probed));
        assert!(!probe_should_stat("挿絵/既存.jpg", &names, &pending, &probed));
        assert!(!probe_should_stat("挿絵/保留.jpg", &names, &pending, &probed));
        assert!(!probe_should_stat("挿絵/不在.jpg", &names, &pending, &probed));
    }

    #[test]
    fn browser_epub_options_resolve_like_the_server_build() {
        let record = narou_rs::db::NovelRecord {
            id: 1, author: "作者".into(), title: "題".into(), file_title: "題".into(),
            toc_url: "https://example.com/1".into(), sitename: "site".into(), novel_type: 0,
            end: false, last_update: chrono::Utc::now(), new_arrivals_date: None,
            use_subdirectory: false, general_firstup: None, novelupdated_at: None,
            general_lastup: None, last_mail_date: None, tags: Vec::new(), ncode: None,
            domain: None, general_all_no: None, length: None, suspend: false, is_narou: false,
            last_check_date: None, convert_failure: false, requires_login: false,
            login_session: None, extra_fields: Default::default(),
        };
        let mut settings = narou_rs::converter::settings::NovelSettings::default();
        settings.enable_illust = true;
        let local_map = std::collections::HashMap::from([
            ("convert.rotate-image".to_string(), serde_yaml::Value::String("2".into())),
            ("convert.image-compress".to_string(), serde_yaml::Value::String("yes".into())),
            ("convert.image-jpeg-quality".to_string(), serde_yaml::Value::String("80".into())),
        ]);
        let global_map = std::collections::HashMap::from([
            ("convert.epub-font".to_string(), serde_yaml::Value::String("always".into())),
            ("line-height".to_string(), serde_yaml::Value::String("2.0".into())),
        ]);
        let options = browser_epub_options(&record, &settings, Some("cover.jpg"), &local_map, &global_map);
        assert_eq!(options.title, "題");
        assert_eq!(options.author, "作者");
        assert!(options.vertical);
        assert!(options.cover_from_first_image);
        assert!(options.font_always);
        assert_eq!(options.line_height, 2.0);
        assert_eq!(options.rotate_image.as_deref(), Some("ccw90"));
        let compress = options.image_compress.expect("image compress options");
        assert_eq!(compress.compress, Some(true));
        assert_eq!(compress.jpeg_quality, Some(80));
    }
}
