//! Browser EPUB conversion engine: AozoraEpub3_Lite compiled to wasm.
//!
//! GPL-3.0-only. This crate links narou_rs with the worker-runtime feature
//! (which implies lite), so it must never be merged into the BSD
//! transfer_wasm artifact.
//!
//! JavaScript callback ABI (BROWSER_EPUB_ABI_VERSION = 1). All byte
//! callbacks return a Promise; ranges are JS numbers (f64) and every read
//! request made by this crate is at most 65536 bytes:
//!
//! - `read_input(key, offset, length) -> Promise<Uint8Array>`
//!   Raw stored bytes of a plan input at a byte range. The JS side maps key
//!   to the matching BrowserEpubInput, fetches its presigned url once into
//!   a Blob, and slices it. This crate applies the plan encoding
//!   (brotli/deflate) plus decoded size and CRC-32 verification itself.
//! - `staged_read(key, offset, length) -> Promise<Uint8Array>`
//!   Bytes from a JS-side staged slot (Blob parts) written by this crate.
//! - `staged_write(key, chunk) -> Promise<void>`
//!   Appends chunk (at most 65536 bytes) to the staged slot named key.
//! - `staged_delete(key) -> Promise<void>`
//!   Drops the staged slot. Missing slots are a no-op in JS.
//! - `write_output(chunk) -> Promise<void>`
//!   One EPUB byte chunk (at most 65536 bytes). Awaited for backpressure;
//!   the caller must not resolve early if it cannot keep up.
//! - `progress(phase, done, total) -> void`
//!   Synchronous notification. phase is scan, stage, writing or done;
//!   total is 0 when the total is not known yet.

// この crate は wasm32 専用 (JS コールバック/AssetStore の LocalBoxFuture)。
// workspace の native check では空 crate として通す。
#![cfg(target_arch = "wasm32")]
// wasm は単一スレッドで、AssetStore trait は Arc<dyn AssetStore> を要求する。
// JS コールバックを保持する LocalAssetStore は意図的に非 Send/Sync。
#![allow(clippy::arc_with_non_send_sync)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use futures::StreamExt;
use js_sys::{Function, Promise, Uint8Array};
use narou_rs::application::browser_epub::{
    BrowserEpubInput, BrowserEpubPlan, BrowserEpubRenderSource, BROWSER_EPUB_ABI_VERSION,
    BROWSER_EPUB_MAX_ILLUSTRATIONS,
    BROWSER_EPUB_SCHEMA_VERSION,
};
use narou_rs::application::convert::{ConvertedText, render_epub_source_stream};
use narou_rs::application::virtual_book::image_key;
use narou_rs::converter::settings::{ImageRotation, NovelSettings};
use narou_rs::db::NovelRecord;
use narou_rs::downloader::persistence::section_matches_generation;
use narou_rs::downloader::{SectionFile, TocFile};
use narou_rs::epub_lite::{
    self, ChunkSink, EpubBuildOptions, EpubStreamWriter, ImageCompressOptions, ImageScratch,
    StreamingBuild, StreamingPreparation,
};
use narou_rs::error::NarouError;
use narou_rs::illustration_store::IllustrationIndex;
use narou_rs::platform::asset_codec;
use narou_rs::platform::{
    AssetStore, AssetStream, ObjectEncoding, ObjectKey, ObjectMetadata, NovelObjectKeys, PlatformFuture,
    StagedAsset, illustration_key,
};
use sha2::{Digest, Sha256};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

const CHUNK: u64 = 64 * 1024;

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&error.to_string())
}

fn plat(error: impl Into<String>) -> NarouError {
    NarouError::Platform(error.into())
}

fn build_id() -> &'static str {
    option_env!("NAROU_EPUB_BUILD_ID").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Actual precompiled binding identity, independently compared with the
/// served manifest by the client and by scripts/build-epub-wasm.mjs.
#[wasm_bindgen]
pub fn codec_info() -> String {
    serde_json::json!({
        "build_id": build_id(),
        "abi_version": BROWSER_EPUB_ABI_VERSION,
        "schema_version": BROWSER_EPUB_SCHEMA_VERSION,
    })
    .to_string()
}

async fn call_range(
    callback: &Function,
    key: &str,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, NarouError> {
    let value = callback
        .call3(
            &JsValue::NULL,
            &JsValue::from_str(key),
            &JsValue::from_f64(offset as f64),
            &JsValue::from_f64(length as f64),
        )
        .map_err(|error| plat(format!("epub range callback failed: {error:?}")))?;
    let value = JsFuture::from(Promise::resolve(&value))
        .await
        .map_err(|error| plat(format!("epub range callback rejected: {error:?}")))?;
    let array: Uint8Array = value
        .dyn_into()
        .map_err(|_| plat("epub range callback must return a Uint8Array"))?;
    if u64::from(array.length()) != length {
        return Err(plat("epub range callback returned an incorrect length"));
    }
    let mut bytes = vec![0u8; length as usize];
    array.copy_to(&mut bytes);
    Ok(bytes)
}

async fn await_void(value: JsValue, what: &str) -> Result<(), NarouError> {
    JsFuture::from(Promise::resolve(&value))
        .await
        .map_err(|error| plat(format!("{what} callback rejected: {error:?}")))?;
    Ok(())
}

/// Sequential bounded chunks of one byte range, pulled through a JS
/// range callback (read_input or staged_read).
fn range_chunk_stream(callback: Function, key: String, start: u64, end: u64) -> AssetStream {
    Box::pin(futures::stream::try_unfold(
        (callback, key, start, end),
        |(callback, key, position, end)| async move {
            if position >= end {
                return Ok(None);
            }
            let length = (end - position).min(CHUNK);
            let bytes = call_range(&callback, &key, position, length).await?;
            Ok(Some((bytes, (callback, key, position + length, end))))
        },
    ))
}

/// AssetStore over the JS callbacks: plan inputs are read through
/// read_input (decoded + verified here), everything written during the
/// conversion lives only in JS staged slots.
struct JsAssetStore {
    read_input: Function,
    staged_read: Function,
    staged_write: Function,
    staged_delete: Function,
    inputs: HashMap<String, BrowserEpubInput>,
    staged: RefCell<HashMap<String, u64>>,
}

impl JsAssetStore {
    fn input(&self, key: &ObjectKey) -> Option<BrowserEpubInput> {
        self.inputs.get(key.as_ref()).cloned()
    }

    fn staged_size(&self, key: &ObjectKey) -> Option<u64> {
        self.staged.borrow().get(key.as_ref()).copied()
    }

    fn decoded_stream(&self, input: &BrowserEpubInput) -> Result<AssetStream, NarouError> {
        let raw = range_chunk_stream(
            self.read_input.clone(),
            input.key.clone(),
            0,
            input.stored_size,
        );
        if input.encoding == "none" {
            return Ok(raw);
        }
        let encoding = ObjectEncoding::parse(&input.encoding)?;
        Ok(asset_codec::decode_stream(
            raw,
            encoding,
            input.size,
            input.crc32,
        ))
    }

    async fn staged_delete(&self, key: &str) -> Result<(), NarouError> {
        self.staged.borrow_mut().remove(key);
        let value = self
            .staged_delete
            .call1(&JsValue::NULL, &JsValue::from_str(key))
            .map_err(|error| plat(format!("staged_delete callback failed: {error:?}")))?;
        await_void(value, "staged_delete").await
    }
}

impl AssetStore for JsAssetStore {
    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, narou_rs::error::Result<Option<ObjectMetadata>>> {
        Box::pin(async move {
            if let Some(size) = self.staged_size(key) {
                return Ok(Some(ObjectMetadata {
                    key: key.clone(),
                    size,
                    etag: None,
                    content_type: None,
                    last_modified: None,
                }));
            }
            Ok(self.input(key).map(|input| ObjectMetadata {
                key: key.clone(),
                size: input.size,
                etag: None,
                content_type: None,
                last_modified: None,
            }))
        })
    }

    fn read_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, narou_rs::error::Result<Option<AssetStream>>> {
        Box::pin(async move {
            if let Some(size) = self.staged_size(key) {
                return Ok(Some(range_chunk_stream(
                    self.staged_read.clone(),
                    key.as_ref().to_owned(),
                    0,
                    size,
                )));
            }
            match self.input(key) {
                Some(input) => Ok(Some(self.decoded_stream(&input)?)),
                None => Ok(None),
            }
        })
    }

    fn write_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        mut stream: AssetStream,
    ) -> PlatformFuture<'a, narou_rs::error::Result<()>> {
        Box::pin(async move {
            let key_text = key.as_ref().to_owned();
            self.staged_delete(&key_text).await?;
            self.staged.borrow_mut().insert(key_text.clone(), 0);
            let mut total = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                for part in chunk.chunks(CHUNK as usize) {
                    let array = Uint8Array::from(part);
                    let value = self
                        .staged_write
                        .call2(&JsValue::NULL, &JsValue::from_str(&key_text), &array)
                        .map_err(|error| {
                            plat(format!("staged_write callback failed: {error:?}"))
                        })?;
                    await_void(value, "staged_write").await?;
                    total += part.len() as u64;
                    self.staged.borrow_mut().insert(key_text.clone(), total);
                }
            }
            Ok(())
        })
    }

    fn read_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        range: Range<u64>,
    ) -> PlatformFuture<'a, narou_rs::error::Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let length = u64::try_from(
                narou_rs::platform::staging::validate_range(&range)?,
            )
            .map_err(|_| plat("asset range length overflow"))?;
            if let Some(size) = self.staged_size(key) {
                if range.end > size {
                    return Err(plat("asset range exceeds object"));
                }
                let bytes = call_range(
                    &self.staged_read.clone(),
                    key.as_ref(),
                    range.start,
                    length,
                )
                .await?;
                return Ok(Some(bytes));
            }
            let Some(input) = self.input(key) else {
                return Ok(None);
            };
            if input.encoding == "none" {
                if range.end > input.size {
                    return Err(plat("asset range exceeds object"));
                }
                let bytes = call_range(
                    &self.read_input.clone(),
                    key.as_ref(),
                    range.start,
                    length,
                )
                .await?;
                return Ok(Some(bytes));
            }
            let stream = self.decoded_stream(&input)?;
            Ok(Some(asset_codec::range_from_stream(stream, range).await?))
        })
    }

    fn read_stream_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        range: Range<u64>,
    ) -> PlatformFuture<'a, narou_rs::error::Result<Option<AssetStream>>> {
        Box::pin(async move {
            if let Some(size) = self.staged_size(key) {
                let end = range.end.min(size);
                if range.start > size || range.start > end {
                    return Err(plat("asset range exceeds object"));
                }
                return Ok(Some(range_chunk_stream(
                    self.staged_read.clone(),
                    key.as_ref().to_owned(),
                    range.start,
                    end,
                )));
            }
            let Some(input) = self.input(key) else {
                return Ok(None);
            };
            let stream = self.decoded_stream(&input)?;
            let end = if range.end == u64::MAX {
                input.size
            } else {
                range.end
            };
            Ok(Some(asset_codec::slice_stream(
                stream,
                range.start..end,
            )))
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, narou_rs::error::Result<()>> {
        Box::pin(async move {
            // Plan inputs are server objects; ConvertedText::cleanup on the
            // snapshot key must never drop them (or call staged_delete).
            if self.inputs.contains_key(key.as_ref()) {
                return Ok(());
            }
            self.staged_delete(key.as_ref()).await
        })
    }

    fn copy<'a>(
        &'a self,
        _source: &'a ObjectKey,
        _destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, narou_rs::error::Result<()>> {
        Box::pin(async { Err(plat("epub wasm store does not support copy")) })
    }

    fn move_or_copy<'a>(
        &'a self,
        _source: &'a ObjectKey,
        _destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, narou_rs::error::Result<()>> {
        Box::pin(async { Err(plat("epub wasm store does not support move")) })
    }
}

struct Progress(Function);

impl Progress {
    fn emit(&self, phase: &str, done: u64, total: u64) -> Result<(), JsValue> {
        self.0
            .call3(
                &JsValue::NULL,
                &JsValue::from_str(phase),
                &JsValue::from_f64(done as f64),
                &JsValue::from_f64(total as f64),
            )
            .map(|_| ())
            .map_err(|error| js_error(format!("progress callback failed: {error:?}")))
    }
}

/// Equivalent of the Worker epub_image_key helper: cover/root sources join
/// the object prefix, illustration sources go through illustration_key.
/// Virtual-book aliases in `illustration_sources` resolve first to the
/// member logical object key; otherwise cover/root sources join the object
/// prefix and illustration sources go through illustration_key.
fn epub_image_key(
    prefix: &ObjectKey,
    source: &str,
    illustration_sources: &BTreeMap<String, String>,
) -> narou_rs::error::Result<ObjectKey> {
    if let Some(logical) = illustration_sources.get(source) {
        return ObjectKey::try_new(logical.clone());
    }
    if let Some(filename) = source.strip_prefix("挿絵/") {
        illustration_key(prefix, filename)
    } else {
        prefix.join(source)
    }
}

/// Render converted text from the plan's raw TOC/sections (schema 2/3 source
/// mode: uncached text, custom EPUB order, virtual novels). Sections are
/// fully read (decoded size + optional SHA-256 verified against the plan
/// input descriptor), generation-checked against the final TOC subtitle,
/// localized for virtual books or heading-overridden for custom order,
/// then rendered through the shared core pipeline and staged into a JS
/// slot tracked in `cleanup.keys` (the snapshot cleanup also deletes it,
/// which is a no-op for an already-removed staged slot).
async fn render_source_text(
    store: &Arc<dyn AssetStore>,
    inputs: &[BrowserEpubInput],
    source: &BrowserEpubRenderSource,
    cleanup: &mut Cleanup,
    illustration_sources: &mut BTreeMap<String, String>,
) -> Result<ConvertedText, JsValue> {
    let record: NovelRecord = serde_json::from_value(source.record.clone())
        .map_err(|error| js_error(format!("invalid source record: {error}")))?;
    let settings: NovelSettings = serde_json::from_value(source.settings.clone())
        .map_err(|error| js_error(format!("invalid source settings: {error}")))?;
    let toc: TocFile = serde_json::from_value(source.toc.clone())
        .map_err(|error| js_error(format!("invalid source toc: {error}")))?;
    if source.sections.len() != toc.subtitles.len() {
        return Err(js_error(format!(
            "source sections ({}) do not match toc subtitles ({})",
            source.sections.len(),
            toc.subtitles.len()
        )));
    }
    // Schema-3 virtual plans carry member identity/index instead of precomputed
    // aliases. Resolve references in section order exactly like server-side
    // discovery and allocate `挿絵/v<id>-<ordinal>.<ext>` on first appearance.
    let mut dynamic_members: Vec<Option<(NovelObjectKeys, Option<IllustrationIndex>)>> =
        Vec::with_capacity(source.virtual_members.len());
    let mut member_aliases: Vec<BTreeMap<String, String>> = Vec::with_capacity(source.virtual_members.len());
    for member in &source.virtual_members {
        member_aliases.push(member.aliases.clone());
        if member.dynamic_aliases {
            let keys = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory)
                .map_err(js_error)?;
            let index = match &member.illustration_index {
                None => None,
                Some(value) => Some(serde_json::from_value::<IllustrationIndex>(value.clone())
                    .map_err(|error| js_error(format!("invalid member illustration_index: {error}")))?),
            };
            dynamic_members.push(Some((keys, index)));
        } else {
            dynamic_members.push(None);
        }
    }
    let mut sources: BTreeMap<String, String> = illustration_sources.iter()
        .map(|(alias, key)| (key.clone(), alias.clone()))
        .collect();
    let mut sections = Vec::with_capacity(source.sections.len());
    for (position, section_input) in source.sections.iter().enumerate() {
        let descriptor = inputs
            .iter()
            .find(|input| input.key == section_input.input_key)
            .ok_or_else(|| {
                js_error(format!(
                    "source section input missing from plan: {}",
                    section_input.input_key
                ))
            })?;
        let key = ObjectKey::try_new(section_input.input_key.clone()).map_err(js_error)?;
        let mut stream = store
            .read_stream(&key)
            .await
            .map_err(js_error)?
            .ok_or_else(|| js_error(format!("missing source section input: {key}")))?;
        let mut bytes = Vec::new();
        let mut hash = Sha256::new();
        let mut total = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(js_error)?;
            hash.update(&chunk);
            total += chunk.len() as u64;
            bytes.extend_from_slice(&chunk);
        }
        if total != descriptor.size {
            return Err(js_error(format!(
                "source section decoded size mismatch for {}: {total} != {}",
                section_input.input_key, descriptor.size
            )));
        }
        if let Some(expected) = descriptor.sha256.as_deref().filter(|sha| !sha.is_empty())
            && hex::encode(hash.clone().finalize()) != expected
        {
            return Err(js_error(format!(
                "source section sha256 mismatch for {}",
                section_input.input_key
            )));
        }
        let mut section: SectionFile = serde_yaml::from_slice(&bytes).map_err(|error| {
            js_error(format!(
                "invalid source section {}: {error}",
                section_input.input_key
            ))
        })?;
        let subtitle = &toc.subtitles[position];
        if !section_matches_generation(&section, subtitle) {
            return Err(js_error(format!(
                "source section generation mismatch: {}",
                section_input.input_key
            )));
        }
        if let Some(transform) = &section_input.virtual_transform {
            let member = source.virtual_members.get(transform.member_index).ok_or_else(|| {
                js_error(format!(
                    "virtual member_index out of range: {}",
                    transform.member_index
                ))
            })?;
            section.index.clone_from(&transform.index);
            section.href.clone_from(&transform.href);
            section.chapter.clone_from(&transform.chapter);
            section.subchapter.clear();
            if member.dynamic_aliases {
                let (keys, index) = dynamic_members
                    .get(transform.member_index)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| js_error(format!(
                        "dynamic virtual member missing: {}",
                        transform.member_index
                    )))?;
                for text in [
                    &section.element.introduction,
                    &section.element.body,
                    &section.element.postscript,
                ] {
                    for reference in narou_rs::illustration_refs::collect(text) {
                        let Some(key) = image_key(keys, index.as_ref(), &reference) else { continue };
                        let key_string = key.as_ref().to_string();
                        let alias = if let Some(existing) = sources.get(&key_string) {
                            existing.clone()
                        } else {
                            let Some((_, extension)) = key_string.rsplit_once('.') else { continue };
                            if !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) { continue; }
                            let ordinal = sources.len();
                            let alias = format!("挿絵/v{}-{}.{}", member.id, ordinal, extension);
                            sources.insert(key_string.clone(), alias.clone());
                            illustration_sources.insert(alias.clone(), key_string);
                            alias
                        };
                        member_aliases[transform.member_index].insert(reference, alias);
                    }
                }
                for text in [
                    &mut section.element.introduction,
                    &mut section.element.body,
                    &mut section.element.postscript,
                ] {
                    let aliases = &member_aliases[transform.member_index];
                    let (rewritten, _) = narou_rs::illustration_refs::rewrite(std::mem::take(text), |reference| {
                        aliases.get(reference).cloned()
                    });
                    *text = rewritten;
                }
            } else {
                for text in [
                    &mut section.element.introduction,
                    &mut section.element.body,
                    &mut section.element.postscript,
                ] {
                    let (rewritten, _) = narou_rs::illustration_refs::rewrite(std::mem::take(text), |reference| {
                        member.aliases.get(reference).cloned()
                    });
                    *text = rewritten;
                }
            }
        } else if section_input.override_headings {
            section.chapter.clone_from(&subtitle.chapter);
            section.subchapter.clone_from(&subtitle.subchapter);
        }
        sections.push(section);
    }
    let stream = render_epub_source_stream(
        toc,
        sections,
        record,
        settings,
        source.converter_yaml.clone(),
    )
    .await
    .map_err(js_error)?;
    let stage = store.stage_stream(stream).await.map_err(js_error)?;
    cleanup.keys.push(stage.key.clone());
    Ok(ConvertedText::from_snapshot(
        store.clone(),
        stage.key.clone(),
        stage.size,
        stage.sha256.clone(),
    ))
}
struct Cleanup {
    store: Arc<dyn AssetStore>,
    keys: Vec<ObjectKey>,
    scratch: ImageScratch,
}

impl Cleanup {
    async fn finish(&mut self) -> Result<(), JsValue> {
        self.keys.extend(self.scratch.take_keys());
        let keys = std::mem::take(&mut self.keys);
        let mut first_error: Option<NarouError> = None;
        for key in &keys {
            if let Err(error) = self.store.delete(key).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            None => Ok(()),
            Some(error) => Err(js_error(error)),
        }
    }
}

enum EntryInput {
    Bytes { bytes: Vec<u8>, offset: usize },
    Stream {
        stream: AssetStream,
        remaining: u64,
        hash: Sha256,
        expected: String,
    },
}

#[allow(clippy::too_many_arguments)]
async fn read_fragment(
    store: &Arc<dyn AssetStore>,
    fragments: &StagedAsset,
    stream: &mut Option<AssetStream>,
    pending: &mut Vec<u8>,
    offset: &mut usize,
    hash: &mut Sha256,
    done: &mut u64,
    finished: &mut bool,
    range: Range<u64>,
) -> Result<String, JsValue> {
    let fail = |message: &str| js_error(message.to_owned());
    if range.start != *done {
        return Err(fail("EPUB fragment replay order mismatch"));
    }
    if stream.is_none() && !*finished {
        *stream = Some(
            store
                .read_stream(&fragments.key)
                .await
                .map_err(js_error)?
                .ok_or_else(|| fail("EPUB fragment stage missing"))?,
        );
    }
    let length = usize::try_from(range.end - range.start)
        .map_err(|_| fail("EPUB fragment range overflow"))?;
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        if *offset == pending.len() {
            let active = stream
                .as_mut()
                .ok_or_else(|| fail("EPUB fragments ended early"))?;
            let chunk = active
                .next()
                .await
                .ok_or_else(|| fail("truncated EPUB fragment"))?
                .map_err(js_error)?;
            if chunk.len() as u64 > CHUNK || *done + chunk.len() as u64 > fragments.size {
                return Err(fail("invalid EPUB fragment stream length"));
            }
            *pending = chunk;
            *offset = 0;
            if pending.is_empty() {
                continue;
            }
        }
        let count = (length - bytes.len()).min(pending.len() - *offset);
        let end = *offset + count;
        let part = &pending[*offset..end];
        bytes.extend_from_slice(part);
        hash.update(part);
        *done += count as u64;
        *offset = end;
    }
    if *done == fragments.size && !*finished {
        if *offset != pending.len() {
            return Err(fail("extra EPUB fragment bytes"));
        }
        let mut active = stream
            .take()
            .ok_or_else(|| fail("EPUB fragment stream missing"))?;
        while let Some(chunk) = active.next().await {
            if !chunk.map_err(js_error)?.is_empty() {
                return Err(fail("extra EPUB fragment bytes"));
            }
        }
        pending.clear();
        *offset = 0;
        *finished = true;
    }
    String::from_utf8(bytes).map_err(|error| js_error(error.to_string()))
}

#[allow(clippy::too_many_arguments)]
async fn run_writer(
    sink: ChunkSink,
    writer: EpubStreamWriter<ChunkSink>,
    store: Arc<dyn AssetStore>,
    fragments: StagedAsset,
    ranges: Vec<Range<u64>>,
    body_start: usize,
    images: BTreeMap<String, StagedAsset>,
    write_output: &Function,
    progress: &Progress,
) -> Result<u64, JsValue> {
    let mut writer: Option<EpubStreamWriter<ChunkSink>> = Some(writer);
    let mut fragment_hash = Sha256::new();
    let mut fragment_bytes = 0u64;
    let mut fragment_stream: Option<AssetStream> = None;
    let mut fragment_pending: Vec<u8> = Vec::new();
    let mut fragment_offset = 0usize;
    let mut fragments_finished = false;
    let mut active: Option<EntryInput> = None;
    let mut bytes_written = 0u64;
    loop {
        let buffered = sink.take();
        if !buffered.is_empty() {
            for part in buffered.chunks(CHUNK as usize) {
                let array = Uint8Array::from(part);
                let value = write_output
                    .call1(&JsValue::NULL, &array)
                    .map_err(|error| {
                        js_error(format!("write_output callback failed: {error:?}"))
                    })?;
                await_void(value, "write_output")
                    .await
                    .map_err(js_error)?;
                bytes_written += part.len() as u64;
            }
            progress.emit("writing", bytes_written, 0)?;
            continue;
        }
        if writer.is_none() {
            break;
        }
        if active.is_some() {
            let chunk = match active.as_mut().expect("active entry") {
                EntryInput::Bytes { bytes, offset } if *offset < bytes.len() => {
                    let end = (*offset + CHUNK as usize).min(bytes.len());
                    let part = bytes[*offset..end].to_vec();
                    writer
                        .as_mut()
                        .expect("writer")
                        .write_chunk(&part)
                        .map_err(js_error)?;
                    *offset = end;
                    continue;
                }
                EntryInput::Stream {
                    stream,
                    remaining,
                    hash,
                    expected,
                } => match stream.next().await {
                    Some(bytes) => {
                        let bytes = bytes.map_err(js_error)?;
                        if bytes.len() as u64 > CHUNK || bytes.len() as u64 > *remaining {
                            return Err(js_error("invalid EPUB image stream length"));
                        }
                        *remaining -= bytes.len() as u64;
                        hash.update(&bytes);
                        Some(bytes)
                    }
                    None => {
                        if *remaining != 0
                            || hex::encode(hash.clone().finalize()) != *expected
                        {
                            return Err(js_error("EPUB image stage integrity mismatch"));
                        }
                        None
                    }
                },
                EntryInput::Bytes { .. } => None,
            };
            if let Some(bytes) = chunk {
                writer
                    .as_mut()
                    .expect("writer")
                    .write_chunk(&bytes)
                    .map_err(js_error)?;
            } else {
                active = None;
                writer
                    .as_mut()
                    .expect("writer")
                    .end_current()
                    .map_err(js_error)?;
            }
            continue;
        }
        let info = writer.as_ref().expect("writer").next_entry();
        let Some(info) = info else {
            if !fragments_finished
                || fragment_bytes != fragments.size
                || hex::encode(fragment_hash.clone().finalize()) != fragments.sha256
            {
                return Err(js_error("EPUB fragment stage integrity mismatch"));
            }
            writer.take().expect("writer").finish().map_err(js_error)?;
            continue;
        };
        let input = if let Some(path) = &info.asset_path {
            let asset = images
                .get(path)
                .ok_or_else(|| js_error(format!("unexpected EPUB image: {path}")))?;
            let stream = store
                .read_stream(&asset.key)
                .await
                .map_err(js_error)?
                .ok_or_else(|| js_error(format!("missing EPUB image stage: {}", asset.key)))?;
            EntryInput::Stream {
                stream,
                remaining: asset.size,
                hash: Sha256::new(),
                expected: asset.sha256.clone(),
            }
        } else {
            let fragment = if let Some(index) = info.section_index {
                let range = index
                    .checked_sub(body_start)
                    .and_then(|index| ranges.get(index))
                    .ok_or_else(|| js_error("EPUB section index mismatch"))?
                    .clone();
                Some(
                    read_fragment(
                        &store,
                        &fragments,
                        &mut fragment_stream,
                        &mut fragment_pending,
                        &mut fragment_offset,
                        &mut fragment_hash,
                        &mut fragment_bytes,
                        &mut fragments_finished,
                        range,
                    )
                    .await?,
                )
            } else {
                None
            };
            let bytes = writer
                .as_mut()
                .expect("writer")
                .render_current(fragment.as_deref())
                .map_err(js_error)?;
            EntryInput::Bytes { bytes, offset: 0 }
        };
        active = Some(input);
        writer
            .as_mut()
            .expect("writer")
            .begin_current()
            .map_err(js_error)?;
    }
    Ok(bytes_written)
}

fn rotate_image(plan_value: Option<&str>) -> Option<ImageRotation> {
    let value = plan_value?;
    match value.trim().to_ascii_lowercase().as_str() {
        "off" => Some(ImageRotation::Off),
        "cw90" => Some(ImageRotation::Cw90),
        "ccw90" => Some(ImageRotation::Ccw90),
        _ => Some(ImageRotation::from_setting(value).unwrap_or(ImageRotation::Off)),
    }
}

/// Mirror of the Worker cached converted-text EPUB orchestration, minus
/// HTTP, PushHub, memory permits and disconnect handling.
async fn convert_inner(
    plan: BrowserEpubPlan,
    store: Arc<dyn AssetStore>,
    write_output: &Function,
    progress: &Progress,
    cleanup: &mut Cleanup,
) -> Result<String, JsValue> {
    let prefix = ObjectKey::try_new(plan.object_prefix.clone()).map_err(js_error)?;
    let mut illustration_sources = plan.illustration_sources.clone();
    let source = match &plan.source {
        Some(render_source) => {
            render_source_text(&store, &plan.inputs, render_source, cleanup, &mut illustration_sources).await?
        }
        None => {
            let text_input = plan
                .inputs
                .iter()
                .find(|input| input.role == "text")
                .or_else(|| plan.inputs.iter().find(|input| input.role == "converted_text"))
                .cloned()
                .ok_or_else(|| js_error("plan has no text input (role text)"))?;
            let text_sha256 = text_input
                .sha256
                .clone()
                .filter(|sha| !sha.is_empty())
                .ok_or_else(|| js_error("converted_text input has no sha256"))?;
            ConvertedText::from_snapshot(
                store.clone(),
                ObjectKey::try_new(text_input.key.clone()).map_err(js_error)?,
                text_input.size,
                text_sha256,
            )
        }
    };
    let index: Option<Arc<IllustrationIndex>> = match &plan.illustration_index {
        None => None,
        Some(value) => Some(Arc::new(
            serde_json::from_value::<IllustrationIndex>(value.clone())
                .map_err(|error| js_error(format!("invalid illustration_index: {error}")))?,
        )),
    };
    let image_compress = plan.options.image_compress.as_ref().and_then(|options| {
        ImageCompressOptions::from_parts(
            options.compress,
            options.jpeg_quality.map(|quality| quality.clamp(1, 100)),
            options.max_width,
            options.max_height,
        )
    });
    let mut options = EpubBuildOptions {
        title: plan.options.title.clone(),
        author: plan.options.author.clone(),
        vertical: plan.options.vertical,
        cover_from_first_image: plan.options.cover_from_first_image,
        assets_dir: None,
        kindle: false,
        extra_assets: Vec::new(),
        rotate_image: rotate_image(plan.options.rotate_image.as_deref()),
        image_compress,
    };
    progress.emit("scan", 0, 1)?;
    let mut preparation = StreamingPreparation::scan(
        &source,
        &options,
        Vec::new(),
        index,
        plan.cover_image.as_deref(),
    )
    .await
    .map_err(js_error)?;
    progress.emit("scan", 1, 1)?;
    let max_images = if plan.max_images == 0 {
        BROWSER_EPUB_MAX_ILLUSTRATIONS
    } else {
        plan.max_images
    };
    let mut names = plan.stored_illustrations.clone();
    let mut probed: HashSet<String> = HashSet::new();
    for group in preparation.references().chunks(4) {
        let mut pending: Vec<String> = Vec::with_capacity(group.len());
        for reference in group {
            if !reference.starts_with("挿絵/") || names.contains(reference) || pending.contains(reference) {
                continue;
            }
            if probed.contains(reference.as_str()) {
                continue;
            }
            if probed.len() < max_images {
                probed.insert(reference.clone());
            }
            pending.push(reference.clone());
        }
        let probes = pending.iter().map(|reference| {
            let key = epub_image_key(&prefix, reference, &illustration_sources).map_err(js_error);
            let store = store.clone();
            async move {
                let key = key?;
                store.stat(&key).await.map_err(js_error)
            }
        });
        let results = futures::future::join_all(probes).await;
        for (reference, result) in pending.into_iter().zip(results) {
            if result?.is_none() {
                continue;
            }
            if names.len() >= max_images {
                return Err(js_error(format!(
                    "Illustrations exceed the browser budget ({max_images} images)"
                )));
            }
            names.push(reference);
        }
    }
    preparation.set_image_names(names).map_err(js_error)?;
    options.extra_assets = epub_lite::narou_font_assets(
        preparation.uses_dakuten,
        plan.options.font_always,
        plan.options.line_height,
    );
    let mut asset_plan = preparation.asset_plan().map_err(js_error)?;
    let mut snapshots: BTreeMap<String, StagedAsset> = BTreeMap::new();
    let mut staged_count = 0u64;
    while let Some(request) = asset_plan.next_request().map_err(js_error)? {
        let source_name = request.source.to_owned();
        let snapshot = match snapshots.entry(source_name.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut().clone(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let key = epub_image_key(&prefix, request.source, &illustration_sources)
                    .map_err(js_error)?;
                let stream = store
                    .read_stream(&key)
                    .await
                    .map_err(js_error)?
                    .ok_or_else(|| js_error(format!("missing illustration: {key}")))?;
                let staged = store.stage_stream(stream).await.map_err(js_error)?;
                cleanup.keys.push(staged.key.clone());
                staged_count += 1;
                progress.emit("stage", staged_count, 0)?;
                entry.insert(staged).clone()
            }
        };
        let dimensions = epub_lite::image_metadata(
            store.clone(),
            snapshot.key.clone(),
            snapshot.size,
            request.media_type,
        )
        .await
        .map_err(js_error)?;
        asset_plan.provide_dimensions(dimensions).map_err(js_error)?;
    }
    let (mut assets, cover) = asset_plan.complete().map_err(js_error)?;
    let cover = preparation.mark_explicit_cover(&mut assets, cover);
    let (mut assets, mut cover) = epub_lite::deduplicate_assets_by_content(assets, cover, &snapshots);
    let mut original_media: BTreeMap<String, String> = BTreeMap::new();
    let mut jpeg_outputs: HashMap<String, bool> = HashMap::new();
    if preparation.compress_enabled() {
        for asset in &assets {
            original_media.insert(asset.source.clone(), asset.asset.media_type.clone());
            if asset.asset.media_type == "image/jpeg" {
                continue;
            }
            let Some(snapshot) = snapshots.get(&asset.source) else {
                continue;
            };
            jpeg_outputs.insert(
                asset.source.clone(),
                epub_lite::compress_probe(
                    store.clone(),
                    snapshot,
                    asset.asset.media_type.as_str(),
                )
                .await
                .map_err(js_error)?,
            );
        }
        epub_lite::apply_jpeg_renames(&mut assets, &mut cover, &jpeg_outputs);
    }
    let build = preparation
        .finish(&source, store.clone(), assets, cover, &options)
        .await
        .map_err(js_error)?;
    cleanup.keys.push(build.fragments.key.clone());
    let StreamingBuild {
        book,
        images,
        config,
        fragments,
        ranges,
        body_start,
    } = build;
    let mut image_assets: BTreeMap<String, StagedAsset> = BTreeMap::new();
    for image in images {
        let mut snapshot = snapshots
            .get(&image.source)
            .cloned()
            .ok_or_else(|| js_error(format!("image snapshot missing: {}", image.source)))?;
        let input_media = original_media
            .get(&image.source)
            .map(String::as_str)
            .unwrap_or(&image.media_type);
        let spec = epub_lite::PrepareImageSpec {
            ini: &config.ini,
            cover: image.is_cover,
            rotate: image.rotate,
            to_jpeg: jpeg_outputs.get(&image.source).copied().unwrap_or(false),
        };
        if let Some(transformed) = epub_lite::prepare_image(
            store.clone(),
            &snapshot,
            input_media,
            spec,
            cleanup.scratch.clone(),
        )
        .await
        .map_err(js_error)?
        {
            cleanup.keys.push(transformed.key.clone());
            snapshot = transformed;
        }
        image_assets.insert(image.epub_path, snapshot);
    }
    // No second pass still needs the converted text after its snapshot;
    // cleanup() is a no-op for the plan input key in this store.
    source.cleanup().await.map_err(js_error)?;
    progress.emit("writing", 0, 0)?;
    let sink = ChunkSink::new();
    let writer = book.stream_writer(sink.clone()).map_err(js_error)?;
    let bytes_written = run_writer(
        sink,
        writer,
        store,
        fragments,
        ranges,
        body_start,
        image_assets.clone(),
        write_output,
        progress,
    )
    .await?;
    progress.emit("done", bytes_written, bytes_written)?;
    Ok(serde_json::json!({
        "bytes_written": bytes_written,
        "images": image_assets.len(),
    })
    .to_string())
}

/// Convert one BrowserEpubPlan JSON document to EPUB bytes delivered
/// through write_output. See the module docs for the callback ABI.
#[wasm_bindgen]
pub async fn convert_epub(
    plan_json: String,
    read_input: Function,
    staged_read: Function,
    staged_write: Function,
    staged_delete: Function,
    write_output: Function,
    progress: Function,
) -> Result<String, JsValue> {
    let plan: BrowserEpubPlan =
        serde_json::from_str(&plan_json).map_err(|error| js_error(error.to_string()))?;
    if plan.schema_version != BROWSER_EPUB_SCHEMA_VERSION {
        return Err(js_error(format!(
            "unsupported browser EPUB plan schema_version {}",
            plan.schema_version
        )));
    }
    let store = Arc::new(JsAssetStore {
        read_input,
        staged_read,
        staged_write,
        staged_delete,
        inputs: plan
            .inputs
            .iter()
            .map(|input| (input.key.clone(), input.clone()))
            .collect(),
        staged: RefCell::new(HashMap::new()),
    });
    let asset_store: Arc<dyn AssetStore> = store;
    let progress = Progress(progress);
    let mut cleanup = Cleanup {
        store: asset_store.clone(),
        keys: Vec::new(),
        scratch: ImageScratch::default(),
    };
    let outcome = convert_inner(plan, asset_store, &write_output, &progress, &mut cleanup).await;
    let cleanup_result = cleanup.finish().await;
    match outcome {
        Ok(summary) => {
            cleanup_result?;
            Ok(summary)
        }
        Err(error) => {
            let _ = cleanup_result;
            Err(error)
        }
    }
}
