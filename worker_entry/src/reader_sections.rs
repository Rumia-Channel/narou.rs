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
            let transfers = self.refs.d1.transfer_references_many(keys).await?;
            let ordinary: Vec<_> = keys.iter()
                .filter(|key| is_content_key(key) && !transfers.contains_key(key.as_ref()))
                .cloned().collect();
            let rows = self.content.references_many(&ordinary).await?;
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
                    // Only open the raw GETs concurrently. Drain in input order,
                    // with one decoder and one integrity check active at a time.
                    // Dropping this stream also cancels pending opens.
                    let opens = pending[..count].iter().map(|key| {
                        let row = &rows[key.as_ref()];
                        async move { (key, row, self.content.open_content_blob(row).await) }
                    });
                    let mut streams = futures::stream::iter(opens).buffered(count);
                    while let Some((key, row, raw)) = streams.next().await {
                        let verified = ContentStore::verify_content_blob(row.clone(), raw?)?;
                        let bytes = collect_limited(Some(verified), key).await?;
                        total = total.saturating_add(row.size);
                        out.push(bytes);
                    }
                } else {
                    let stream = match transfers.get(key.as_ref()) {
                        Some(row) => self.refs.reference_stream(row.clone(), 0..u64::MAX).await?,
                        // Retain SplitStore routing and the D1 migration fallback
                        // for keys without an immutable content row.
                        None => self.refs.ordinary_assets.read_stream_range(key, 0..u64::MAX).await?,
                    };
                    let bytes = collect_limited(stream, key).await?;
                    total = total.saturating_add(bytes.as_ref().map_or(0, |v| v.len() as u64));
                    out.push(bytes);
                }
                if total >= max_bytes { break; }
            }
            Ok(out)
        })
    }
}
