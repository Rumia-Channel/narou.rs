//! Read-only section batches for the delivery Worker. The reader adapter owns
//! the lease checks. Calling the writer's leased batch here could mutate D1.

use super::{ContentStore, ObjectKey, PlatformFuture, Result, TransferReferenceStore, collect_limited, is_content_key};
use crate::composition::reader_storage::{ReaderBatch, section_window};
use futures::StreamExt;
use std::sync::Arc;

pub(crate) struct ReaderSections {
    pub(crate) refs: Arc<TransferReferenceStore>,
    pub(crate) content: Arc<ContentStore>,
}

impl ReaderBatch for ReaderSections {
    fn read_many<'a>(
        &'a self,
        keys: &'a [ObjectKey],
        max_bytes: u64,
    ) -> PlatformFuture<'a, Result<Vec<Option<Vec<u8>>>>> {
        Box::pin(async move {
            // A transfer reference (including a tombstone) always wins.
            // Resolve metadata only for the current bounded snapshot window.
            let started = js_sys::Date::now();
            let transfers = self.refs.d1.transfer_references_many(keys).await?;
            let ordinary: Vec<_> = keys.iter()
                .filter(|key| is_content_key(key) && !transfers.contains_key(key.as_ref()))
                .cloned().collect();
            let rows = self.content.references_many(&ordinary).await?;
            // A missing immutable row is readable from D1 only while that
            // fallback is enabled. Never cache the marker across batches.
            let legacy = ordinary.iter().any(|k| !rows.contains_key(k.as_ref()))
                && super::backend(&self.content.db).await? != super::ContentBackend::S3;
            let mut out = Vec::with_capacity(keys.len());
            let mut total = 0u64;
            while out.len() < keys.len() {
                let pending = &keys[out.len()..];
                let key = &pending[0];
                // Stop before a known body would push this batch over budget.
                // The next call can still read that body on its own.
                let size = rows.get(key.as_ref()).map(|row| row.size)
                    .or_else(|| transfers.get(key.as_ref()).map(|row| row.size));
                if !out.is_empty() && size.is_some_and(|n| n > max_bytes.saturating_sub(total)) { break; }
                if rows.contains_key(key.as_ref()) {
                    let count = section_window(pending.iter().map(|key| {
                        rows.get(key.as_ref()).map(|row| (row.stored_size, row.size))
                    }), max_bytes.saturating_sub(total));
                    // Read the raw GET bodies concurrently (at most four,
                    // each bounded by its declared stored size: 64 KiB for
                    // eligible small sections), then decode and verify one
                    // at a time in input order. Refill as each ordered body
                    // is consumed. On a slow link stop scheduling new reads
                    // after eight seconds. Drain outstanding GETs before
                    // the next lease check.
                    let opens = pending[..count].iter().map(|key| {
                        let row = &rows[key.as_ref()];
                        async move {
                            let read_raw = async {
                                let mut stream = self.content.open_content_blob(row).await?;
                                let mut bytes = Vec::new();
                                while let Some(chunk) = stream.next().await {
                                    let chunk = chunk?;
                                    if bytes.len() as u64 + chunk.len() as u64 > row.stored_size {
                                        return Err(narou_rs::error::NarouError::Platform(format!(
                                            "content storage: stored episode exceeds declared size: {key}"
                                        )));
                                    }
                                    bytes.extend_from_slice(&chunk);
                                }
                                Ok(bytes)
                            }.await;
                            (key, row, read_raw)
                        }
                    });
                    let opens = opens.enumerate().take_while(|(index, _)| {
                        *index == 0 || js_sys::Date::now() - started < 8_000.0
                    }).map(|(_, open)| open);
                    let mut streams = futures::stream::iter(opens).buffered(4);
                    while let Some((key, row, raw)) = streams.next().await {
                        let verified = ContentStore::verify_content_blob(
                            row.clone(),
                            narou_rs::platform::staging::owned_bytes_stream(raw?),
                        )?;
                        let bytes = collect_limited(Some(verified), key).await?;
                        total = total.saturating_add(row.size);
                        out.push(bytes);
                    }
                } else if transfers.get(key.as_ref()).is_some_and(|row| {
                    row.backend == "s3"
                        && row.size <= narou_rs::platform::staging::ASSET_CHUNK_BYTES as u64
                }) {
                    // Same four-wide window as content rows, but whole
                    // small bodies (open, drain and SHA-256 check) overlap
                    // inside the futures, with the same eight-second cutoff
                    // for scheduling new reads and results consumed in input
                    // order. The pre-stop budget check above still runs
                    // before every window, so a known body that no longer
                    // fits stops the batch instead of being prefetched.
                    let count = section_window(pending.iter().map(|key| {
                        transfers.get(key.as_ref())
                            .filter(|row| {
                                row.backend == "s3"
                                    && row.size <= narou_rs::platform::staging::ASSET_CHUNK_BYTES as u64
                            })
                            .map(|row| (row.size, row.size))
                    }), max_bytes.saturating_sub(total));
                    let opens = pending[..count].iter().map(|key| {
                        let row = &transfers[key.as_ref()];
                        async move {
                            match self.refs.reference_stream(row.clone(), 0..u64::MAX).await {
                                Ok(stream) => collect_limited(stream, key).await,
                                Err(error) => Err(error),
                            }
                        }
                    });
                    let opens = opens.enumerate().take_while(|(index, _)| {
                        *index == 0 || js_sys::Date::now() - started < 8_000.0
                    }).map(|(_, open)| open);
                    let mut streams = futures::stream::iter(opens).buffered(4);
                    while let Some(bytes) = streams.next().await {
                        let bytes = bytes?;
                        total = total.saturating_add(bytes.as_ref().map_or(0, |v| v.len() as u64));
                        out.push(bytes);
                    }
                } else {
                    let stream = match transfers.get(key.as_ref()) {
                        Some(row) => self.refs.reference_stream(row.clone(), 0..u64::MAX).await?,
                        // Both batched lookups above already ruled out a
                        // transfer and an immutable S3 publication.
                        None if legacy && is_content_key(key)
                            && !narou_rs::platform::split_store::is_large_asset_key(key) =>
                            self.refs.d1.read_whole_small(key).await?,
                        // Keep SplitStore routing, including novel.txt.
                        None => self.refs.unmapped_stream(key, 0..u64::MAX).await?,
                    };
                    let bytes = collect_limited(stream, key).await?;
                    total = total.saturating_add(bytes.as_ref().map_or(0, |v| v.len() as u64));
                    out.push(bytes);
                }
                if total >= max_bytes || js_sys::Date::now() - started >= 8_000.0 { break; }
            }
            Ok(out)
        })
    }
}
