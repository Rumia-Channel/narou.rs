//! EPUB-only reading order. Positions are for editing; the sidecar stores source
//! identities, never a replacement TOC or copies of chapter bodies.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::novel_access::{NovelReadLease, NovelReadScope, NovelWriteGuard};
use super::{AppServices, ApplicationError};
use crate::downloader::types::SubtitleInfo;
use crate::error::NarouError;
use crate::platform::{NovelId, NovelObjectKeys, ObjectUpdateResult};

pub const FILE_NAME: &str = "epub-order.json";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpubOrderRequest {
    pub revision: String,
    pub order: Option<Vec<usize>>,
    #[serde(default)]
    pub reset: bool,
}

#[derive(Serialize)]
pub struct EpubOrderView {
    pub id: i64,
    pub title: String,
    pub custom: bool,
    pub revision: String,
    pub episodes: Vec<Episode>,
}

#[derive(Serialize)]
pub struct Episode {
    pub position: usize,
    pub member_id: i64,
    pub member_title: String,
    pub index: String,
    pub subtitle: String,
    pub chapter: String,
}

/// `[]` is an explicit reset. An old native ebook on disk can still reflect the
/// previous selection, so it is distinct from an untouched book (no sidecar).
#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct SavedOrder(Vec<String>);

fn decode(bytes: &[u8]) -> crate::error::Result<SavedOrder> {
    serde_json::from_slice(bytes).map_err(|error| NarouError::Conversion(format!("EPUBの話順を読めません: {error}")))
}

#[cfg(feature = "native-runtime")]
pub(crate) fn from_snapshot(directory: &std::path::Path) -> crate::error::Result<Option<SavedOrder>> {
    match std::fs::read(directory.join(FILE_NAME)) {
        Ok(bytes) => decode(&bytes).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub async fn load(lease: &mut NovelReadLease, keys: &NovelObjectKeys) -> crate::error::Result<Option<SavedOrder>> {
    lease.read_small(&keys.prefix().join(FILE_NAME)?).await?.as_deref().map(decode).transpose()
}

// Titles and numeric positions can change during an update. Distinguish
// identical relative links from different members, and repeated links within
// one TOC. Only use the stored index if the source has no episode link.
fn identities<'a>(episodes: impl Iterator<Item = (i64, &'a str, &'a str)>) -> Vec<String> {
    let mut occurrences = HashMap::new();
    episodes.map(|(owner, href, index)| {
        if href.is_empty() { return format!("{owner}:i:{index}"); }
        let occurrence = occurrences.entry((owner, href)).or_insert(0usize);
        *occurrence += 1;
        format!("{owner}:{occurrence}:{href}")
    }).collect()
}

pub(super) fn member_keys(owner: i64, subtitles: &[SubtitleInfo]) -> Vec<String> {
    identities(subtitles.iter().map(|s| (owner, s.href.as_str(), s.index.as_str())))
}

impl SavedOrder {
    pub fn is_custom(&self) -> bool { !self.0.is_empty() }

    fn differs_from(&self, previous: &Self, keys: &[String]) -> bool {
        if self.0 == previous.0 { return false; }
        // Compare the actual reading sequence, including appended episodes,
        // not the sidecar representation (explicit listing vs reset).
        let mut positions: Vec<_> = (0..keys.len()).collect();
        previous.reorder(keys, |a, b| positions.swap(a, b));
        if !self.is_custom() {
            return !positions.is_sorted();
        }
        self.0.iter().zip(positions).any(|(key, i)| key != &keys[i])
    }

    /// Apply one permutation to all aligned metadata. Unknown saved entries
    /// have disappeared; unseen live entries follow in their current TOC order.
    pub(super) fn reorder(&self, keys: &[String], mut swap: impl FnMut(usize, usize)) {
        if !self.is_custom() { return; }
        let mut sources: HashMap<_, _> = keys.iter().enumerate().map(|(i, key)| (key, i)).collect();
        let mut destinations = vec![usize::MAX; keys.len()];
        let mut next = 0;
        for key in &self.0 {
            if let Some(source) = sources.remove(key) {
                destinations[source] = next;
                next += 1;
            }
        }
        for destination in &mut destinations {
            if *destination == usize::MAX {
                *destination = next;
                next += 1;
            }
        }
        for i in 0..destinations.len() {
            while destinations[i] != i {
                let j = destinations[i];
                swap(i, j);
                destinations.swap(i, j);
            }
        }
    }

    pub(crate) fn apply(&self, member_id: i64, subtitles: &mut [SubtitleInfo], mut swap: impl FnMut(usize, usize)) {
        if !self.is_custom() { return; }
        let keys = member_keys(member_id, subtitles);
        // TOCs mark only the first episode of a chapter. Carry its heading to
        // each new run rather than leaving it on an episode moved to the end.
        let mut headings = vec![String::new()];
        let mut groups = Vec::with_capacity(subtitles.len());
        let mut current = (0, 0);
        for episode in subtitles.iter_mut() {
            if !episode.chapter.is_empty() {
                current = (headings.len(), 0);
                headings.push(std::mem::take(&mut episode.chapter));
            }
            if !episode.subchapter.is_empty() {
                current.1 = headings.len();
                headings.push(std::mem::take(&mut episode.subchapter));
            }
            groups.push(current);
        }
        self.reorder(&keys, |a, b| { subtitles.swap(a, b); groups.swap(a, b); swap(a, b); });
        let mut previous = (0, 0);
        for (episode, group) in subtitles.iter_mut().zip(groups) {
            if group.0 != previous.0 { episode.chapter.clone_from(&headings[group.0]); }
            if group.1 != previous.1 { episode.subchapter.clone_from(&headings[group.1]); }
            previous = group;
        }
    }
}

fn revision(id: i64, keys: &[String], raw: Option<&[u8]>) -> String {
    let mut hash = Sha256::new();
    hash.update(id.to_le_bytes());
    for key in keys {
        hash.update((key.len() as u64).to_le_bytes());
        hash.update(key.as_bytes());
    }
    if let Some(bytes) = raw { hash.update(bytes); }
    hex::encode(hash.finalize())
}

fn changed_order(change: EpubOrderRequest, keys: &[String]) -> Result<SavedOrder, ApplicationError> {
    if change.reset && change.order.is_none() { return Ok(SavedOrder::default()); }
    let invalid = || ApplicationError::InvalidRequest("元の目次の番号を1から全話分、重複なく指定してください。".into());
    let positions = change.order.filter(|p| !change.reset && !p.is_empty() && p.len() == keys.len()).ok_or_else(invalid)?;
    let mut seen = vec![false; keys.len()];
    let mut order = Vec::with_capacity(keys.len());
    for position in positions {
        let i = position.checked_sub(1).ok_or_else(invalid)?;
        if i >= keys.len() || seen[i] { return Err(invalid()); }
        seen[i] = true;
        order.push(keys[i].clone());
    }
    Ok(SavedOrder(order))
}

fn stale() -> ApplicationError {
    ApplicationError::Conflict("目次またはEPUBの話順が変更されました。読み込み直してください。".into())
}

impl AppServices {
    pub async fn epub_order(&self, id: i64, change: Option<EpubOrderRequest>) -> Result<EpubOrderView, ApplicationError> {
        let mut scope = self.content.read_scope("epub-order");
        let result = self.edit_epub_order(&mut scope, id, change).await;
        let released = scope.release_all().await;
        let view = result?;
        released.map_err(ApplicationError::platform)?;
        Ok(view)
    }

    async fn edit_epub_order(&self, scope: &mut NovelReadScope, id: i64, change: Option<EpubOrderRequest>) -> Result<EpubOrderView, ApplicationError> {
        let record = self.content.read_record(scope, NovelId(id)).await?
            .ok_or_else(|| ApplicationError::NotFound(format!("作品が見つかりません: {id}")))?;
        let book = NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory).map_err(ApplicationError::platform)?;
        let key = book.prefix().join(FILE_NAME).map_err(ApplicationError::platform)?;
        let mut lease = scope.lease_for(&book.prefix().clone().into()).await.map_err(ApplicationError::platform)?;
        let raw = lease.read_small(&key).await.map_err(ApplicationError::platform)?;
        // The read API already assembles the original, membership-checked TOC
        // for both kinds of book. It intentionally never uses EPUB order.
        let toc = self.external_api.toc(scope, id).await?;
        let keys = identities(toc.sections.iter().map(|s| (s.member_id, s.href.as_str(), s.index.as_str())));
        let mut version = revision(id, &keys, raw.as_deref());
        let previous = raw.as_deref().map(decode).transpose().map_err(ApplicationError::platform)?.unwrap_or_default();
        let saved = if let Some(change) = change {
            if change.revision != version { return Err(stale()); }
            let saved = changed_order(change, &keys)?;
            let bytes = serde_json::to_vec(&saved).map_err(ApplicationError::platform)?;
            let guard = NovelWriteGuard::capture_for(self.content.objects(), None, &book).await.map_err(ApplicationError::platform)?;
            if guard.epoch() != lease.epoch() { return Err(stale()); }
            scope.refresh_all().await.map_err(ApplicationError::platform)?;
            let mut conflict = false;
            let result = guard.update_small(&key, &mut |current| {
                conflict = current != raw.as_deref();
                Ok((!conflict && current != Some(bytes.as_slice())).then_some(Cow::Borrowed(bytes.as_slice())))
            }).await.map_err(ApplicationError::platform)?;
            match result {
                ObjectUpdateResult::ProjectionFailed(error) => return Err(ApplicationError::platform(error)),
                ObjectUpdateResult::Committed if !conflict => (),
                _ => return Err(stale()),
            }
            if saved.differs_from(&previous, &keys)
                && let Err(error) = self.library.touch_book(guard.fence(), &record).await
            {
                // A retry must still see the original order. Never undo a
                // concurrent editor's newer sidecar.
                let rollback = guard.update_small(&key, &mut |current| {
                    Ok((current == Some(bytes.as_slice())).then_some(Cow::Borrowed(raw.as_deref().unwrap_or(b"[]"))))
                }).await.map_err(ApplicationError::platform)?;
                if let ObjectUpdateResult::ProjectionFailed(cause) = rollback {
                    return Err(ApplicationError::platform(cause));
                }
                return Err(error);
            }
            version = revision(id, &keys, Some(&bytes));
            saved
        } else {
            previous
        };
        let titles: HashMap<_, _> = toc.virtual_novel.into_iter().flat_map(|v| v.members)
            .map(|m| (m.id, m.title)).collect();
        let mut episodes: Vec<_> = toc.sections.into_iter().enumerate().map(|(i, s)| Episode {
            position: i + 1, member_id: s.member_id,
            member_title: titles.get(&s.member_id).cloned().unwrap_or_default(),
            index: s.index, subtitle: s.subtitle, chapter: s.chapter,
        }).collect();
        saved.reorder(&keys, |a, b| episodes.swap(a, b));
        Ok(EpubOrderView { id, title: toc.title, custom: saved.is_custom(), revision: version, episodes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_entries_drop_and_insertions_follow_saved_episodes() {
        let saved = SavedOrder(identities([(1, "old", "1"), (2, "a", "1"), (1, "a", "2"), (1, "a", "3")].into_iter()));
        let keys = identities([(1, "new", "1"), (1, "a", "2"), (1, "a", "3"), (2, "a", "1"), (2, "new", "2")].into_iter());
        let mut source = ["new1", "A", "A again", "B", "new2"];
        saved.reorder(&keys, |a, b| source.swap(a, b));
        assert_eq!(source, ["B", "A", "A again", "new1", "new2"]);
    }
}
