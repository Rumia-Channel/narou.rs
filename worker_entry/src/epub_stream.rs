//! EPUB HTTP boundary: one heavy permit, immutable stages, bounded ZIP writes.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use futures::StreamExt;
use sha2::{Digest, Sha256};
use narou_rs::application::convert::ConvertedText;
use narou_rs::application::novel_access::{NovelAccess, NovelReadLease, NovelReadScope};
use narou_rs::epub_lite::{self, ChunkSink, EpubStreamWriter, StreamingBuild, StreamingPreparation};
use narou_rs::platform::{AssetStore, AssetStream, ObjectKey, StagedAsset};
use worker::{Env, Method, Request, Response, Result};

use crate::{epub_download_filename, epub_image_key, load_global_settings_map, load_illustration_index,
    load_local_settings_map, load_novel_settings, report_missing_illustrations, sanitize_content_disposition, setting_text, stream_error};
use crate::disconnect::{DisconnectSignal, disconnect_signal};

const CHUNK: usize = 64 * 1024;
const MAX_IMAGES: usize = 512;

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
                illustration_sources = book.illustrations;
                services.conversion.convert_source(&mut access, &record, book.toc, book.sections, false).await
            } else if let Some(order) = order.filter(|o| o.is_custom()) {
                services.conversion.convert_ordered_epub(&mut access, &record, &order).await
            } else { services.conversion.convert_only(&mut access, &record).await }.map_err(stream_error)?;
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
        let (mut assets, mut cover) = plan.complete().map_err(stream_error)?;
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

/// 保存済みの挿絵 (cover と `挿絵/` の一覧) を集めた結果。
enum StoredIllustrations {
    /// 収集できた (cover は `None` のこともある)。
    Collected { names: Vec<String>, cover: Option<&'static str> },
    /// Worker の枚数上限を超えた (GET は 413 で返す)。
    OverBudget,
}

/// 保存済みの挿絵を集める (cover 判定と `挿絵/` の一覧)。
///
/// `GET` の本文生成と `HEAD` のメタデータ判定で同じ判定を使うので、
/// 枚数上限 (413) の判定はどちらの経路でも同じになる。
async fn collect_stored_illustrations(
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
