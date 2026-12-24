//! Virtual-book listings, ordered inputs and collision-free member assets.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::application::convert::SectionStream;
use crate::application::novel_access::NovelReadScope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::NovelRecord;
use crate::downloader::persistence::{PersistenceService, deserialize_section, deserialize_toc, section_matches_generation};
use crate::downloader::TocFile;
use crate::error::{NarouError, Result};
use crate::illustration_store::{IllustrationIndex, is_remote_illustration_source};
use crate::platform::{NovelFilter, NovelId, NovelObjectKeys, NovelQuery, NovelRepository, NovelSort, ObjectKey, ObjectPrefix};
use crate::virtual_novel::{AttributeComposition, VirtualNovelMembers};


const VIRTUAL_READ_BUFFER_BYTES: u64 = 16 * 1024 * 1024;

pub struct VirtualBook {
    pub toc: TocFile,
    /// Pull-driven member references; no member body is retained.
    pub sections: SectionStream,
    /// A book-local image name -> the original member's stored object. The map
    /// is shared with the section stream so single-pass loading can register
    /// aliases as sections are rendered.
    pub illustrations: VirtualIllustrations,
}

/// Shared alias -> member illustration object map. `snapshot` is taken after
/// the section stream has been consumed.
#[derive(Clone, Default)]
pub struct VirtualIllustrations(std::sync::Arc<std::sync::Mutex<BTreeMap<String, ObjectKey>>>);

impl VirtualIllustrations {
    fn from_map(map: BTreeMap<String, ObjectKey>) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(map)))
    }

    fn insert(&self, alias: String, key: ObjectKey) {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(alias, key);
    }

    pub fn snapshot(&self) -> BTreeMap<String, ObjectKey> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

#[derive(Clone)]
struct SectionReference {
    prefix: ObjectPrefix,
    key: ObjectKey,
    sha256: [u8; 32],
    index: String,
    href: String,
    chapter: String,
    member_index: usize,
    aliases: Arc<BTreeMap<String, String>>,
}

struct TocReference {
    prefix: ObjectPrefix,
    key: ObjectKey,
    sha256: [u8; 32],
}

/// Bound each result page instead of fetching each member separately.
async fn load_records(
    repository: &dyn NovelRepository,
    ids: &[i64],
) -> Result<BTreeMap<i64, NovelRecord>> {
    let mut records = BTreeMap::new();
    for chunk in ids.chunks(90) {
        let query = NovelQuery::page(
            NovelFilter {
                ids: Some(chunk.iter().copied().map(NovelId).collect()),
                ..Default::default()
            },
            NovelSort::default(),
            0,
            chunk.len(),
        );
        for record in repository.query_current(&query).await? {
            records.insert(record.id, record);
        }
    }
    Ok(records)
}

/// Load the requested real members independently of repository sort order.
/// This is namespace discovery; rendering re-reads current records under its
/// retained admissions before using their titles/attributes with body bytes.
pub async fn load_member_records(
    repository: &dyn NovelRepository,
    members: &[i64],
) -> Result<BTreeMap<i64, NovelRecord>> {
    let records = load_records(repository, members).await?;
    for id in members {
        let record = records.get(id).ok_or_else(|| NarouError::NotFound(format!(
            "バーチャル小説のメンバー ID {id} が見つかりません",
        )))?;
        if record.ncode.as_deref().is_some_and(crate::virtual_novel::is_virtual_ncode) {
            return Err(NarouError::InvalidTarget(format!("バーチャル小説をメンバーにはできません: {id}")));
        }
    }
    Ok(records)
}

async fn load_admitted_member_records(
    scope: &mut NovelReadScope,
    repository: &dyn NovelRepository,
    members: &[i64],
) -> Result<BTreeMap<i64, NovelRecord>> {
    let discovered: Vec<NovelRecord> = load_member_records(repository, members).await?.into_values().collect();
    let current = crate::application::novel_content::NovelContentService::read_discovered_records_from(
        repository, scope, &discovered,
    ).await.map_err(|error| NarouError::Platform(error.to_string()))?;
    if current.len() != discovered.len() {
        return Err(NarouError::Platform("current member records are not aligned with discovery".into()));
    }
    let mut records = BTreeMap::new();
    for (initial, record) in discovered.iter().zip(current) {
        let id = initial.id;
        let record = record.ok_or_else(|| NarouError::NotFound(format!("バーチャル小説のメンバー ID {id} が見つかりません")))?;
        let original = NovelObjectKeys::new(&initial.sitename, &initial.file_title, initial.use_subdirectory)?;
        let keys = NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory)?;
        let was_virtual = initial.ncode.as_deref().is_some_and(crate::virtual_novel::is_virtual_ncode);
        let is_virtual = record.ncode.as_deref().is_some_and(crate::virtual_novel::is_virtual_ncode);
        if record.id != id || original.prefix() != keys.prefix() || was_virtual != is_virtual {
            return Err(NarouError::Platform("novel namespace or kind changed during member reader admission".into()));
        }
        if is_virtual { return Err(NarouError::InvalidTarget(format!("バーチャル小説をメンバーにはできません: {id}"))); }
        records.insert(id, record);
    }
    Ok(records)
}

pub async fn load_listing(
    repository: &dyn NovelRepository,
    groups: &VirtualNovelMembers,
    sites: &[crate::downloader::site_setting::SiteSetting],
) -> Result<Vec<serde_json::Value>> {
    let mut ids = Vec::with_capacity(groups.groups.len() + groups.groups.values().map(Vec::len).sum::<usize>());
    for (id, members) in &groups.groups {
        ids.push(*id);
        ids.extend_from_slice(members);
    }
    ids.sort_unstable();
    ids.dedup();
    let records = load_records(repository, &ids).await?;
    Ok(list_entries(groups, sites, |id| records.get(&id)))
}

/// Render from already-loaded records; fetching separate pages is not a database
/// transaction. Missing members retain their position and stored classification.
pub fn list_entries<'a>(
    groups: &VirtualNovelMembers,
    sites: &[crate::downloader::site_setting::SiteSetting],
    lookup: impl Fn(i64) -> Option<&'a NovelRecord>,
) -> Vec<serde_json::Value> {
    let mut entries = Vec::with_capacity(groups.groups.len());
    for (id, members) in &groups.groups {
        let Some(record) = lookup(*id) else { continue };
        let mut composition = crate::virtual_novel::validate_members(members).ok()
            .map(|()| AttributeComposition::default());
        let mut titles = Vec::with_capacity(members.len());
        for member_id in members {
            let member = lookup(*member_id);
            titles.push(member.map(|member| member.title.as_str()).unwrap_or_default());
            match member {
                Some(member) if !member.ncode.as_deref().is_some_and(crate::virtual_novel::is_virtual_ncode) => {
                    if let Some(composition) = &mut composition {
                        composition.add(Some(crate::application::attribute_tags::initial_tag(member, sites)));
                    }
                }
                _ => composition = None,
            }
        }
        let classification = composition.and_then(|composition| {
            composition.resolve(None, record.attribute_tag()).ok()
                .map(|tag| (composition.is_mixed(), tag))
        });
        let (mixed, attribute_tag) = classification.unwrap_or((
            false, record.attribute_tag().unwrap_or(crate::application::attribute_tags::NOVEL_TAG),
        ));
        entries.push(serde_json::json!({
            "id": record.id,
            "ncode": crate::virtual_novel::ncode(*id),
            "title": record.title,
            "author": record.author,
            "sitename": record.sitename,
            "domain": record.domain,
            "tags": record.tags,
            "members": members,
            "member_titles": titles,
            "mixed": mixed,
            "attribute_tag": attribute_tag,
            "attribute_editable": classification.is_some(),
        }));
    }
    entries
}

/// Materialized discovery result for a browser EPUB plan: the final TOC,
/// the ordered member section keys (with synthetic index/href/chapter),
/// the alias -> source illustration mapping and per-member reference
/// aliases, without re-reading the section stream.
pub struct VirtualPlan {
    pub toc: TocFile,
    pub sections: Vec<VirtualPlanSection>,
    /// Book-local alias (for example `挿絵/v12-0.png`) -> member logical key.
    pub illustrations: BTreeMap<String, ObjectKey>,
    pub members: Vec<VirtualPlanMember>,
}

pub struct VirtualPlanSection {
    pub key: ObjectKey,
    pub index: String,
    pub href: String,
    pub chapter: String,
    pub member_index: usize,
    /// Hex SHA-256 of the raw section bytes seen during discovery.
    pub sha256: String,
}

pub struct VirtualPlanMember {
    pub id: i64,
    /// Reference string in this member's sections -> book-local alias.
    pub aliases: BTreeMap<String, String>,
}

/// Metadata-only plan for the schema-3 browser EPUB source lane. No section
/// body is read on the server; the wasm engine fetches each body through the
/// presigned inputs and allocates first-appearance aliases itself.
pub struct BrowserVirtualPlan {
    pub toc: TocFile,
    pub sections: Vec<BrowserVirtualSection>,
    pub members: Vec<BrowserVirtualMember>,
}

pub struct BrowserVirtualSection {
    pub key: ObjectKey,
    pub index: String,
    pub href: String,
    pub chapter: String,
    pub member_index: usize,
}

pub struct BrowserVirtualMember {
    pub id: i64,
    pub sitename: String,
    pub file_title: String,
    pub use_subdirectory: bool,
    pub illustration_index: Option<IllustrationIndex>,
    /// Superset of member illustrations the wasm engine may reference. Only
    /// candidates that resolve to presignable S3 inputs are included in the
    /// plan; an unknown reference fails conversion and the client falls back
    /// to the server-side EPUB path.
    pub candidates: Vec<ObjectKey>,
}

/// Version of the immutable virtual manifest stored in S3. Bump whenever the
/// serialized manifest shape or its semantics change; old manifests then miss
/// the schema check and are replaced by a fresh build.
pub const VIRTUAL_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Serializable metadata-only manifest for a virtual browser EPUB plan.
/// It contains no section bodies; it only caches member TOCs, synthetic order,
/// per-member illustration indexes/candidate keys and creation time for GC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualManifest {
    pub schema_version: u32,
    pub fingerprint: String,
    pub virtual_id: i64,
    #[serde(default)]
    pub created_at_ms: u64,
    pub toc: TocFile,
    pub sections: Vec<VirtualManifestSection>,
    pub members: Vec<VirtualManifestMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualManifestSection {
    pub key: String,
    pub index: String,
    pub href: String,
    pub chapter: String,
    pub member_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualManifestMember {
    pub id: i64,
    pub sitename: String,
    pub file_title: String,
    pub use_subdirectory: bool,
    pub illustration_index: Option<IllustrationIndex>,
    pub candidates: Vec<String>,
}

impl VirtualManifest {
    pub fn from_plan(virtual_id: i64, fingerprint: String, plan: &BrowserVirtualPlan) -> Self {
        Self {
            schema_version: VIRTUAL_MANIFEST_SCHEMA_VERSION,
            fingerprint,
            virtual_id,
            created_at_ms: 0,
            toc: plan.toc.clone(),
            sections: plan.sections.iter().map(|section| VirtualManifestSection {
                key: section.key.as_ref().to_owned(),
                index: section.index.clone(),
                href: section.href.clone(),
                chapter: section.chapter.clone(),
                member_index: section.member_index,
            }).collect(),
            members: plan.members.iter().map(|member| VirtualManifestMember {
                id: member.id,
                sitename: member.sitename.clone(),
                file_title: member.file_title.clone(),
                use_subdirectory: member.use_subdirectory,
                illustration_index: member.illustration_index.clone(),
                candidates: member.candidates.iter().map(|key| key.as_ref().to_owned()).collect(),
            }).collect(),
        }
    }

    pub fn into_plan(self) -> Result<BrowserVirtualPlan> {
        let mut sections = Vec::with_capacity(self.sections.len());
        for section in self.sections {
            sections.push(BrowserVirtualSection {
                key: ObjectKey::try_new(section.key)?,
                index: section.index,
                href: section.href,
                chapter: section.chapter,
                member_index: section.member_index,
            });
        }
        let mut members = Vec::with_capacity(self.members.len());
        for member in self.members {
            let mut candidates = Vec::with_capacity(member.candidates.len());
            for candidate in member.candidates {
                candidates.push(ObjectKey::try_new(candidate)?);
            }
            members.push(BrowserVirtualMember {
                id: member.id,
                sitename: member.sitename,
                file_title: member.file_title,
                use_subdirectory: member.use_subdirectory,
                illustration_index: member.illustration_index,
                candidates,
            });
        }
        Ok(BrowserVirtualPlan { toc: self.toc, sections, members })
    }
}

struct Discovered {
    subtitles: Vec<crate::downloader::SubtitleInfo>,
    references: Vec<SectionReference>,
    tocs: Vec<TocReference>,
    sources: BTreeMap<ObjectKey, String>,
    members: Vec<VirtualPlanMember>,
}

fn plan_toc(record: &NovelRecord, subtitles: Vec<crate::downloader::SubtitleInfo>) -> TocFile {
    TocFile {
        title: record.title.clone(),
        author: record.author.clone(),
        toc_url: record.toc_url.clone(),
        story: None,
        subtitles,
        novel_type: Some(record.novel_type),
    }
}

pub async fn load(
    mut scope: NovelReadScope,
    record: &NovelRecord,
    members: &[i64],
    repository: &dyn NovelRepository,
    persistence: &PersistenceService,
    order: Option<&super::epub_order::SavedOrder>,
) -> Result<VirtualBook> {
    if members.is_empty() {
        return Err(NarouError::InvalidTarget("バーチャル小説にメンバーがありません".into()));
    }
    // Member-order output can be rendered in a single pass when every section
    // has an immutable digest in storage metadata: pin those digests, build
    // the synthetic TOC from member TOCs/indexes, and read each body once.
    // Stores without immutable digests (mutable legacy rows, native FS) keep
    // the discovery pass that hashes the actual bodies before load returns.
    if order.is_none_or(|saved| !saved.is_custom()) {
        match load_single_pass(&mut scope, record, members, repository, persistence).await {
            Ok(Some(book)) => return Ok(book),
            Ok(None) => {}
            Err(error) => { let _ = scope.release_all().await; return Err(error); }
        }
    }
    let discovered = match discover(&mut scope, record, members, repository, persistence, order).await {
        Ok(discovered) => discovered,
        Err(error) => { let _ = scope.release_all().await; return Err(error); }
    };
    let Discovered { subtitles, references, tocs, sources, .. } = discovered;
    let sections = Box::pin(futures::stream::try_unfold(
        (references, 0usize, std::collections::VecDeque::new(), tocs, scope),
        |(references, mut position, mut pending, tocs, mut scope)| async move {
            let read: Result<_> = async {
                if pending.is_empty() && position < references.len() {
                    let prefix = references[position].prefix.clone();
                    let batch = scope.read_batch_hint(&prefix).await?.max(1);
                    let mut end = position + 1;
                    while end < references.len() && end - position < batch && references[end].prefix == prefix {
                        end += 1;
                    }
                    let keys: Vec<ObjectKey> = references[position..end].iter().map(|reference| reference.key.clone()).collect();
                    let read = scope.read_small_many(&prefix, &keys, VIRTUAL_READ_BUFFER_BYTES).await?;
                    let fetched = read.len();
                    if fetched == 0 || fetched > end - position {
                        return Err(NarouError::Platform("virtual output batch read returned an invalid prefix".into()));
                    }
                    for (offset, bytes) in read.into_iter().enumerate() {
                        pending.push_back((references[position + offset].clone(), bytes));
                    }
                    position += fetched;
                }
                let Some((reference, bytes)) = pending.pop_front() else {
                    for toc in &tocs {
                        let bytes = scope.read_small(&toc.prefix, &toc.key).await?
                            .ok_or_else(|| NarouError::NotFound(toc.key.to_string()))?;
                        verify_revision(&toc.key, &bytes, &toc.sha256)?;
                    }
                    return Ok(None);
                };
                let bytes = bytes.ok_or_else(|| NarouError::NotFound(reference.key.to_string()))?;
                verify_revision(&reference.key, &bytes, &reference.sha256)?;
                let mut section = deserialize_section(&bytes)?;
                section.index = reference.index;
                section.href = reference.href;
                section.chapter = reference.chapter;
                section.subchapter.clear();
                for text in [&mut section.element.introduction, &mut section.element.body, &mut section.element.postscript] {
                    let (rewritten, _) = crate::illustration_refs::rewrite(std::mem::take(text), |value| {
                        reference.aliases.get(value).cloned()
                    });
                    *text = rewritten;
                }
                Ok(Some(section))
            }.await;
            match read {
                Ok(Some(section)) => Ok(Some((section, (references, position, pending, tocs, scope)))),
                Ok(None) => { let _ = scope.release_all().await; Ok(None) }
                Err(error) => { let _ = scope.release_all().await; Err(error) }
            }
        },
    ));
    Ok(VirtualBook {
        toc: plan_toc(record, subtitles),
        sections,
        illustrations: VirtualIllustrations::from_map(sources.into_iter().map(|(key, name)| (name, key)).collect()),
    })
}

struct SinglePassSection {
    key: ObjectKey,
    subtitle: crate::downloader::SubtitleInfo,
    sha256: [u8; 32],
}

struct SinglePassMember {
    id: i64,
    prefix: ObjectPrefix,
    keys: NovelObjectKeys,
    image_index: Option<IllustrationIndex>,
    sections: std::collections::VecDeque<SinglePassSection>,
}

struct SinglePassCurrent {
    member: SinglePassMember,
    pending: std::collections::VecDeque<(SinglePassSection, Option<Vec<u8>>)>,
    aliases: BTreeMap<String, String>,
}

struct SinglePassState {
    members: std::vec::IntoIter<SinglePassMember>,
    current: Option<SinglePassCurrent>,
    sources: BTreeMap<ObjectKey, String>,
    illustrations: VirtualIllustrations,
    scope: NovelReadScope,
    tocs: Vec<TocReference>,
}

/// Try the metadata-pinned single-pass loader. Returns `Ok(None)` when any
/// section lacks an immutable digest (legacy mutable rows or a store that
/// cannot provide metadata digests), so the caller runs the discovery pass.
/// Pinned digests are verified against the bytes read in the output pass; a
/// non-cooperative replacement after load therefore fails closed instead of
/// producing mixed content.
async fn load_single_pass(
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    members: &[i64],
    repository: &dyn NovelRepository,
    persistence: &PersistenceService,
) -> Result<Option<VirtualBook>> {
    let records = load_admitted_member_records(scope, repository, members).await?;
    let mut toc = plan_toc(record, Vec::new());
    let mut tocs = Vec::with_capacity(members.len());
    let mut member_states = Vec::with_capacity(members.len());
    for id in members {
        let member = &records[id];
        let keys = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory)?;
        let prefix = ObjectPrefix::from(keys.prefix().clone());
        let toc_key = keys.toc();
        let toc_bytes = scope.read_small(&prefix, &toc_key).await?
            .ok_or_else(|| NarouError::NotFound(toc_key.to_string()))?;
        let member_toc = deserialize_toc(&toc_bytes)?;
        let toc_sha256: [u8; 32] = Sha256::digest(&toc_bytes).into();
        tocs.push(TocReference { prefix: prefix.clone(), key: toc_key, sha256: toc_sha256 });
        let image_index = persistence.load_cache(&mut scope.lease_for(&prefix).await?, &keys).await?;
        let mut sections = std::collections::VecDeque::with_capacity(member_toc.subtitles.len());
        for (position, mut subtitle) in member_toc.subtitles.into_iter().enumerate() {
            let key = keys.section(&subtitle.index, &subtitle.file_subtitle);
            let sequence = (toc.subtitles.len() + 1).to_string();
            subtitle.index.clone_from(&sequence);
            subtitle.chapter = if position == 0 { member.title.clone() } else { String::new() };
            subtitle.subchapter.clear();
            toc.subtitles.push(subtitle.clone());
            sections.push_back(SinglePassSection { key, subtitle, sha256: [0u8; 32] });
        }
        member_states.push(SinglePassMember { id: *id, prefix, keys, image_index, sections });
    }
    let all_keys: Vec<ObjectKey> = member_states.iter()
        .flat_map(|member| member.sections.iter().map(|section| section.key.clone()))
        .collect();
    let digests = persistence.objects().pinned_digests(&all_keys).await?;
    if digests.len() != all_keys.len() || digests.iter().any(Option::is_none) {
        return Ok(None);
    }
    let mut digests = digests.into_iter();
    for member in &mut member_states {
        for section in &mut member.sections {
            section.sha256 = digests.next().expect("aligned digest").expect("present digest");
        }
    }
    let illustrations = VirtualIllustrations::default();
    let stream_illustrations = illustrations.clone();
    let stream_scope = scope.clone();
    let sections = Box::pin(futures::stream::try_unfold(
        SinglePassState {
            members: member_states.into_iter(),
            current: None,
            sources: BTreeMap::new(),
            illustrations: stream_illustrations,
            scope: stream_scope,
            tocs,
        },
        |mut state| async move {
            let read: Result<_> = async {
                loop {
                    if state.current.is_none() {
                        match state.members.next() {
                            Some(member) => {
                                state.current = Some(SinglePassCurrent {
                                    member,
                                    pending: std::collections::VecDeque::new(),
                                    aliases: BTreeMap::new(),
                                });
                            }
                            None => {
                                for toc in &state.tocs {
                                    let bytes = state.scope.read_small(&toc.prefix, &toc.key).await?
                                        .ok_or_else(|| NarouError::NotFound(toc.key.to_string()))?;
                                    verify_revision(&toc.key, &bytes, &toc.sha256)?;
                                }
                                return Ok(None);
                            }
                        }
                    }
                    let current = state.current.as_mut().expect("single-pass member");
                    if current.pending.is_empty() && !current.member.sections.is_empty() {
                        let prefix = current.member.prefix.clone();
                        let batch = state.scope.read_batch_hint(&prefix).await?.max(1);
                        let count = current.member.sections.len().min(batch);
                        let window: Vec<ObjectKey> = current.member.sections.iter().take(count).map(|section| section.key.clone()).collect();
                        let read = state.scope.read_small_many(&prefix, &window, VIRTUAL_READ_BUFFER_BYTES).await?;
                        let fetched = read.len();
                        if fetched == 0 || fetched > count {
                            return Err(NarouError::Platform("virtual single-pass batch read returned an invalid prefix".into()));
                        }
                        for bytes in read {
                            let section = current.member.sections.pop_front().expect("batched section");
                            current.pending.push_back((section, bytes));
                        }
                    }
                    let Some((section_meta, bytes)) = current.pending.pop_front() else {
                        state.current = None;
                        continue;
                    };
                    let bytes = bytes.ok_or_else(|| NarouError::NotFound(section_meta.key.to_string()))?;
                    let actual: [u8; 32] = Sha256::digest(&bytes).into();
                    if actual != section_meta.sha256 {
                        return Err(NarouError::Conversion(format!("変換中に入力が更新されました: {}", section_meta.key)));
                    }
                    let mut section = deserialize_section(&bytes)?;
                    if !section_matches_generation(&section, &section_meta.subtitle) {
                        return Err(NarouError::Conversion(format!("変換中に入力が更新されました: {}", section_meta.key)));
                    }
                    for text in [&section.element.introduction, &section.element.body, &section.element.postscript] {
                        for reference in crate::illustration_refs::collect(text) {
                            let Some(key) = image_key(&current.member.keys, current.member.image_index.as_ref(), &reference) else { continue };
                            let next_ordinal = state.sources.len();
                            let alias = match state.sources.entry(key) {
                                std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                                std::collections::btree_map::Entry::Vacant(entry) => {
                                    let Some((_, extension)) = entry.key().as_ref().rsplit_once('.') else { continue };
                                    if !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) { continue; }
                                    let source_key = entry.key().clone();
                                    let alias = format!("挿絵/v{}-{}.{}", current.member.id, next_ordinal, extension);
                                    entry.insert(alias.clone());
                                    state.illustrations.insert(alias.clone(), source_key);
                                    alias
                                }
                            };
                            current.aliases.insert(reference, alias);
                        }
                    }
                    section.index.clone_from(&section_meta.subtitle.index);
                    section.href.clone_from(&section_meta.subtitle.href);
                    section.chapter.clone_from(&section_meta.subtitle.chapter);
                    section.subchapter.clear();
                    for text in [&mut section.element.introduction, &mut section.element.body, &mut section.element.postscript] {
                        let (rewritten, _) = crate::illustration_refs::rewrite(std::mem::take(text), |value| {
                            current.aliases.get(value).cloned()
                        });
                        *text = rewritten;
                    }
                    return Ok(Some(section));
                }
            }.await;
            match read {
                Ok(Some(section)) => Ok(Some((section, state))),
                Ok(None) => { let _ = state.scope.release_all().await; Ok(None) }
                Err(error) => { let _ = state.scope.release_all().await; Err(error) }
            }
        },
    ));
    Ok(Some(VirtualBook { toc, sections, illustrations }))
}

/// Shared discovery pass behind [`load`] and [`load_plan`]: admits member
/// readers, reads member TOCs, illustration indexes and raw sections,
/// assigns synthetic indices/chapters/hrefs and image aliases, and applies
/// the EPUB order when it is custom. The caller keeps `scope` handling
/// (release on error / stream ownership) identical to `load`.
async fn discover(
    scope: &mut NovelReadScope,
    _record: &NovelRecord,
    members: &[i64],
    repository: &dyn NovelRepository,
    persistence: &PersistenceService,
    order: Option<&super::epub_order::SavedOrder>,
) -> Result<Discovered> {
    let records = load_admitted_member_records(scope, repository, members).await?;
    let mut subtitles = Vec::new();
    let mut references = Vec::new();
    let mut tocs = Vec::new();
    let order = order.filter(|o| o.is_custom());
    let mut episode_keys = Vec::new();
    let mut owners = Vec::new();
    let mut sources: BTreeMap<ObjectKey, String> = BTreeMap::new();
    let mut member_aliases: Vec<VirtualPlanMember> = Vec::with_capacity(members.len());
    for (member_index, id) in members.iter().enumerate() {
        let member = &records[id];
        let keys = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory)?;
        let prefix = ObjectPrefix::from(keys.prefix().clone());
        let toc_key = keys.toc();
        let toc_bytes = scope.read_small(&prefix, &toc_key).await?
            .ok_or_else(|| NarouError::NotFound(toc_key.to_string()))?;
        let toc = deserialize_toc(&toc_bytes)?;
        tocs.push(TocReference { prefix: prefix.clone(), key: toc_key, sha256: Sha256::digest(&toc_bytes).into() });
        drop(toc_bytes);
        let image_index = persistence.load_cache(&mut scope.lease_for(&prefix).await?, &keys).await?;
        let mut aliases = BTreeMap::new();
        let member_start = references.len();
        if order.is_some() {
            episode_keys.extend(super::epub_order::member_keys(*id, &toc.subtitles));
            owners.resize(owners.len() + toc.subtitles.len(), *id);
        }
        let mut pending_subtitles: std::collections::VecDeque<_> = toc.subtitles.into_iter().collect();
        let batch_limit = scope.read_batch_hint(&prefix).await?;
        let mut position = 0usize;
        while !pending_subtitles.is_empty() {
            let count = pending_subtitles.len().min(batch_limit);
            let window: Vec<ObjectKey> = pending_subtitles.iter().take(count)
                .map(|subtitle| keys.section(&subtitle.index, &subtitle.file_subtitle)).collect();
            let read = scope.read_small_many(&prefix, &window, VIRTUAL_READ_BUFFER_BYTES).await?;
            let fetched = read.len();
            if fetched == 0 || fetched > count {
                return Err(NarouError::Platform("virtual section batch read returned an invalid prefix".into()));
            }
            for bytes in read {
                let mut subtitle = pending_subtitles.pop_front().expect("batched subtitle");
                let key = keys.section(&subtitle.index, &subtitle.file_subtitle);
                let bytes = bytes.ok_or_else(|| NarouError::NotFound(key.to_string()))?;
                let sha256 = Sha256::digest(&bytes).into();
                let section = deserialize_section(&bytes)?;
                if !section_matches_generation(&section, &subtitle) {
                    return Err(NarouError::Conversion(format!("変換中に入力が更新されました: {key}")));
                }
                drop(bytes);
                // This discovery pass retains only references. The output pass must
                // read exactly these revisions, not whatever is current by then.
                for text in [&section.element.introduction, &section.element.body, &section.element.postscript] {
                    for reference in crate::illustration_refs::collect(text) {
                        let Some(key) = image_key(&keys, image_index.as_ref(), &reference) else { continue };
                        let ordinal = sources.len();
                        let alias = match sources.entry(key) {
                            std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                            std::collections::btree_map::Entry::Vacant(entry) => {
                                let Some((_, extension)) = entry.key().as_ref().rsplit_once('.') else { continue };
                                if !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) { continue; }
                                let alias = format!("挿絵/v{id}-{ordinal}.{extension}");
                                entry.insert(alias.clone());
                                alias
                            }
                        };
                        aliases.insert(reference, alias);
                    }
                }
                let sequence = (references.len() + 1).to_string();
                subtitle.index.clone_from(&sequence);
                subtitle.chapter = if position == 0 { member.title.clone() } else { String::new() };
                subtitle.subchapter.clear();
                references.push(SectionReference {
                    prefix: prefix.clone(),
                    key,
                    sha256,
                    index: sequence,
                    href: subtitle.href.clone(),
                    chapter: subtitle.chapter.clone(),
                    member_index,
                    aliases: Arc::default(),
                });
                subtitles.push(subtitle);
                position += 1;
            }
        }
        member_aliases.push(VirtualPlanMember { id: *id, aliases: aliases.clone() });
        let aliases = Arc::new(aliases);
        for reference in &mut references[member_start..] {
            reference.aliases = aliases.clone();
        }
    }
    if let Some(order) = order {
        // Move the immutable body reference and its image aliases with each
        // episode. Only the synthetic book index and chapter breaks change.
        order.reorder(&episode_keys, |a, b| {
            subtitles.swap(a, b);
            references.swap(a, b);
            owners.swap(a, b);
        });
        let mut previous = None;
        for (i, ((subtitle, reference), owner)) in subtitles.iter_mut().zip(&mut references).zip(owners).enumerate() {
            subtitle.index = (i + 1).to_string();
            subtitle.chapter.clear();
            if previous != Some(owner) { subtitle.chapter.clone_from(&records[&owner].title); }
            reference.index.clone_from(&subtitle.index);
            reference.chapter.clone_from(&subtitle.chapter);
            previous = Some(owner);
        }
    }
    Ok(Discovered { subtitles, references, tocs, sources, members: member_aliases })
}

/// Discovery-only counterpart of [`load`] for browser EPUB plans: same
/// member admission, TOC/section reads, alias assignment and EPUB order,
/// but the result is materialized keys instead of a section stream, so the
/// caller can resolve S3 inputs without re-reading bodies. Scope leases are
/// released before returning (a clone sharing the caller's map releases
/// nothing until the parent scope is dropped, exactly like `load`).
pub async fn load_plan(
    mut scope: NovelReadScope,
    record: &NovelRecord,
    members: &[i64],
    repository: &dyn NovelRepository,
    persistence: &PersistenceService,
    order: Option<&super::epub_order::SavedOrder>,
) -> Result<VirtualPlan> {
    if members.is_empty() {
        return Err(NarouError::InvalidTarget("バーチャル小説にメンバーがありません".into()));
    }
    let discovered = match discover(&mut scope, record, members, repository, persistence, order).await {
        Ok(discovered) => discovered,
        Err(error) => { let _ = scope.release_all().await; return Err(error); }
    };
    let _ = scope.release_all().await;
    Ok(VirtualPlan {
        toc: plan_toc(record, discovered.subtitles),
        sections: discovered.references.iter().map(|reference| VirtualPlanSection {
            key: reference.key.clone(),
            index: reference.index.clone(),
            href: reference.href.clone(),
            chapter: reference.chapter.clone(),
            member_index: reference.member_index,
            sha256: hex::encode(reference.sha256),
        }).collect(),
        illustrations: discovered.sources.into_iter().map(|(key, name)| (name, key)).collect(),
        members: discovered.members,
    })
}

/// Metadata-only counterpart of [`load_plan`] for the browser EPUB source
/// lane. Reads member records, TOCs and illustration indexes only; section
/// bodies are never opened. Returns `Ok(None)` when a custom interleaving
/// order needs the existing discovery pass to preserve alias ordering.
pub async fn load_browser_plan_metadata(
    scope: &mut NovelReadScope,
    record: &NovelRecord,
    members: &[i64],
    repository: &dyn NovelRepository,
    persistence: &PersistenceService,
    order: Option<&super::epub_order::SavedOrder>,
) -> Result<Option<BrowserVirtualPlan>> {
    if members.is_empty() {
        return Err(NarouError::InvalidTarget("バーチャル小説にメンバーがありません".into()));
    }
    if order.is_some_and(|saved| saved.is_custom()) {
        return Ok(None);
    }
    let records = load_admitted_member_records(scope, repository, members).await?;
    let mut toc = plan_toc(record, Vec::new());
    let mut sections = Vec::new();
    let mut browser_members = Vec::with_capacity(members.len());
    for (member_index, id) in members.iter().enumerate() {
        let member = &records[id];
        let keys = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory)?;
        let prefix = ObjectPrefix::from(keys.prefix().clone());
        let toc_key = keys.toc();
        let toc_bytes = scope.read_small(&prefix, &toc_key).await?
            .ok_or_else(|| NarouError::NotFound(toc_key.to_string()))?;
        let member_toc = deserialize_toc(&toc_bytes)?;
        let illustration_index = persistence.load_cache(&mut scope.lease_for(&prefix).await?, &keys).await?;
        let mut candidates = std::collections::BTreeSet::new();
        if let Some(index) = &illustration_index {
            for filename in index.filenames() {
                if let Ok(key) = keys.illustration(&filename) { candidates.insert(key); }
            }
        }
        if let Some(names) = persistence.list_illustration_names(&keys, 16).await {
            for name in names {
                if let Ok(key) = keys.illustration(&name) { candidates.insert(key); }
            }
        }
        for (position, mut subtitle) in member_toc.subtitles.into_iter().enumerate() {
            let key = keys.section(&subtitle.index, &subtitle.file_subtitle);
            let sequence = (toc.subtitles.len() + 1).to_string();
            let chapter = if position == 0 { member.title.clone() } else { String::new() };
            let href = subtitle.href.clone();
            subtitle.index.clone_from(&sequence);
            subtitle.chapter = chapter.clone();
            subtitle.subchapter.clear();
            toc.subtitles.push(subtitle);
            sections.push(BrowserVirtualSection { key, index: sequence, href, chapter, member_index });
        }
        browser_members.push(BrowserVirtualMember {
            id: *id,
            sitename: member.sitename.clone(),
            file_title: member.file_title.clone(),
            use_subdirectory: member.use_subdirectory,
            illustration_index,
            candidates: candidates.into_iter().collect(),
        });
    }
    Ok(Some(BrowserVirtualPlan { toc, sections, members: browser_members }))
}

fn verify_revision(key: &ObjectKey, bytes: &[u8], expected: &[u8; 32]) -> Result<()> {
    let actual: [u8; 32] = Sha256::digest(bytes).into();
    if actual != *expected {
        return Err(NarouError::Conversion(format!("変換中に入力が更新されました: {key}")));
    }
    Ok(())
}

/// Map one raw section image reference to the member's logical illustration
/// key: illustration index source/mitemin lookup first, remote sources
/// rejected, then `挿絵/` names and plain relative paths under the novel
/// prefix. Shared with the Worker browser EPUB source-plan builder so both
/// lanes discover exactly the same candidate images.
pub fn image_key(keys: &NovelObjectKeys, index: Option<&IllustrationIndex>, reference: &str) -> Option<ObjectKey> {
    let decoded = reference.contains('&').then(|| crate::downloader::util::decode_html_text(reference));
    let reference = decoded.as_deref().unwrap_or(reference);
    if let Some(filename) = index.and_then(|index| {
        index.filename_for_source(reference).or_else(|| {
            crate::illustration_store::mitemin_illustration_id(reference)
                .and_then(|id| index.filename_for_mitemin_id(&id))
        })
    }) {
        return keys.illustration(filename).ok();
    }
    if is_remote_illustration_source(reference) {
        return None;
    }
    let normalized;
    let reference = if reference.contains('\\') {
        normalized = reference.replace('\\', "/");
        normalized.as_str()
    } else {
        reference
    };
    let relative = reference.trim_start_matches("./");
    if relative.starts_with('/') || relative.contains(':') {
        return None;
    }
    if let Some(filename) = relative.strip_prefix("挿絵/")
        && !filename.contains('/')
    {
        keys.illustration(filename).ok()
    } else {
        keys.prefix().join(relative).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::mocks::MemoryNovelRepository;

    fn record(id: i64, attribute: &str) -> NovelRecord {
        serde_yaml::from_str(&format!(
            "id: {id}\nauthor: author\ntitle: Book {id}\nfile_title: book-{id}\ntoc_url: https://fixture.test/{id}/\nsitename: fixture\nlast_update: 2026-01-01T00:00:00Z\nattribute_tag: {attribute}\n"
        )).unwrap()
    }

    #[test]
    fn bulk_listing_keeps_member_order_across_pages_and_missing_members() {
        let mut records: Vec<_> = (1..=100).map(|id| record(id, "小説")).collect();
        let mut parent = record(101, "漫画");
        parent.ncode = Some("vs_101".into());
        records.push(parent);
        let repository = MemoryNovelRepository::from_records(records);
        let mut groups = VirtualNovelMembers::default();
        let ids: Vec<_> = (1..=100).rev().collect();
        groups.insert(101, ids.clone()).unwrap();
        let list = futures::executor::block_on(load_listing(&repository, &groups, &[])).unwrap();
        assert_eq!(list[0]["members"], serde_json::json!(ids));
        assert_eq!(list[0]["member_titles"], serde_json::json!((1..=100).rev().map(|id| format!("Book {id}")).collect::<Vec<_>>()));
        assert_eq!(list[0]["attribute_tag"], "小説");
        assert_eq!(list[0]["attribute_editable"], true);

        groups.groups.insert(101, vec![100, 999, 1]);
        let list = futures::executor::block_on(load_listing(&repository, &groups, &[])).unwrap();
        assert_eq!(list[0]["member_titles"], serde_json::json!(["Book 100", "", "Book 1"]));
        assert_eq!(list[0]["attribute_tag"], "漫画");
        assert_eq!(list[0]["attribute_editable"], false);
    }

    async fn save_member(store: &Arc<crate::platform::mocks::MemoryObjectStore>, member: &NovelRecord, text: &str) -> (NovelObjectKeys, TocFile) {
        let keys = NovelObjectKeys::new(&member.sitename, &member.file_title, member.use_subdirectory).unwrap();
        let subtitle = crate::downloader::SubtitleInfo {
            index: "1".into(), href: format!("https://fixture.test/{}/1", member.id),
            chapter: "old chapter".into(), subchapter: "old subchapter".into(),
            subtitle: "episode".into(), file_subtitle: "episode".into(),
            subdate: "2026-01-01".into(), subupdate: None, download_time: None, download_revision: 1,
        };
        let mut toc = TocFile {
            title: member.title.clone(), author: member.author.clone(), toc_url: member.toc_url.clone(),
            story: None, subtitles: vec![subtitle], novel_type: Some(1),
        };
        let persistence = PersistenceService::new(store.clone());
        let element = crate::downloader::SectionElement {
            data_type: "text".into(),
            introduction: "member introduction".into(), body: text.into(), postscript: "member postscript".into(),
        };
        let write = crate::application::novel_access::NovelWriteGuard::capture_for(persistence.objects(), Some(&(store.clone() as Arc<dyn crate::platform::AssetStore>)), &keys).await.unwrap();
        let time = persistence.save_section(&write, &keys, &toc.subtitles[0], &element, 1).await.unwrap();
        toc.subtitles[0].download_time = Some(time);
        persistence.save_toc(&write, &keys, &toc).await.unwrap();
        (keys, toc)
    }

    #[test]
    fn virtual_sections_replay_in_member_order_without_copying_member_bodies() {
        use futures::StreamExt;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let one = record(1, "小説");
            let two = record(2, "小説");
            save_member(&store, &one, "first body").await;
            save_member(&store, &two, "second body").await;
            let repository = MemoryNovelRepository::from_records(vec![one, two]);
            let persistence = PersistenceService::new(store);
            let mut book = load(NovelReadScope::new(persistence.objects(), "virtual-test"), &record(9, "小説"), &[2, 1], &repository, &persistence, None).await.unwrap();
            let first = book.sections.next().await.unwrap().unwrap();
            assert_eq!((first.index.as_str(), first.chapter.as_str(), first.element.body.as_str()), ("1", "Book 2", "second body"));
            assert_eq!(first.element.introduction, "member introduction");
            assert_eq!(first.element.postscript, "member postscript");
            assert!(first.subchapter.is_empty());
            let second = book.sections.next().await.unwrap().unwrap();
            assert_eq!((second.index.as_str(), second.chapter.as_str(), second.element.body.as_str()), ("2", "Book 1", "first body"));
            assert!(book.sections.next().await.is_none());
        });
    }

    #[test]
    fn virtual_plan_mirrors_load_discovery_without_a_stream() {
        use crate::platform::ObjectStore;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let one = record(1, "小説");
            let two = record(2, "小説");
            let (keys_one, _) = save_member(&store, &one, "first ［＃挿絵（挿絵/a.png）入る］").await;
            let (keys_two, _) = save_member(&store, &two, "second body").await;
            let image = keys_one.illustration("a.png").unwrap();
            store.write_small(&image, b"image".to_vec()).await.unwrap();
            let repository = MemoryNovelRepository::from_records(vec![one, two]);
            let persistence = PersistenceService::new(store);
            let plan = load_plan(NovelReadScope::new(persistence.objects(), "virtual-plan-test"), &record(9, "小説"), &[2, 1], &repository, &persistence, None).await.unwrap();
            assert_eq!(plan.toc.subtitles.len(), 2);
            assert_eq!((plan.toc.subtitles[0].index.as_str(), plan.toc.subtitles[0].chapter.as_str()), ("1", "Book 2"));
            assert_eq!(plan.sections[0].key, keys_two.section("1", "episode"));
            assert_eq!((plan.sections[0].member_index, plan.sections[0].index.as_str(), plan.sections[0].chapter.as_str()), (0, "1", "Book 2"));
            assert_eq!(plan.sections[1].key, keys_one.section("1", "episode"));
            assert_eq!(plan.sections[1].member_index, 1);
            assert_eq!(plan.sections[1].sha256.len(), 64);
            assert_eq!(plan.members.len(), 2);
            assert_eq!(plan.members[0].id, 2);
            assert!(plan.members[0].aliases.is_empty());
            assert_eq!(plan.members[1].id, 1);
            assert_eq!(plan.members[1].aliases.get("挿絵/a.png").map(String::as_str), Some("挿絵/v1-0.png"));
            assert_eq!(plan.illustrations.get("挿絵/v1-0.png"), Some(&image));
        });
    }

    #[test]
    fn virtual_legacy_member_revision_change_is_an_error_not_mixed_content() {
        use futures::StreamExt;
        use crate::platform::ObjectStore;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let member = record(1, "小説");
            let (keys, toc) = save_member(&store, &member, "original").await;
            let key = keys.section("1", "episode");
            let bytes = store.read_small(&key).await.unwrap().unwrap();
            let mut section = deserialize_section(&bytes).unwrap();
            section.download_revision = 0;
            section.download_time = None;
            store.write_small(&key, crate::downloader::persistence::serialize_section(&section).unwrap().into_bytes()).await.unwrap();
            let repository = MemoryNovelRepository::from_records(vec![member]);
            let persistence = PersistenceService::new(store.clone());
            let mut book = load(NovelReadScope::new(persistence.objects(), "virtual-test"), &record(9, "小説"), &[1], &repository, &persistence, None).await.unwrap();
            // Even a writer that forgot to bump download_revision cannot cause
            // a mixed response: the prepared reference pins actual content.
            section.element.body = "replacement".into();
            store.write_small(&key, crate::downloader::persistence::serialize_section(&section).unwrap().into_bytes()).await.unwrap();
            assert!(book.sections.next().await.unwrap().is_err());

            let mut book = load(NovelReadScope::new(persistence.objects(), "virtual-test"), &record(9, "小説"), &[1], &repository, &persistence, None).await.unwrap();
            assert!(book.sections.next().await.unwrap().is_ok());
            let mut changed_toc = toc;
            changed_toc.title = "new generation".into();
            persistence.save_toc(&crate::application::novel_access::NovelWriteGuard::capture_for(persistence.objects(), Some(&(store.clone() as Arc<dyn crate::platform::AssetStore>)), &keys).await.unwrap(), &keys, &changed_toc).await.unwrap();
            assert!(book.sections.next().await.unwrap().is_err());
        });
    }
    #[test]
    fn virtual_section_eof_retains_member_admission_for_image_phase() {
        use crate::platform::{NovelAccessFence, ObjectStore, ObjectPrefix};
        use futures::StreamExt;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let member = record(1, "小説");
            let (keys, _) = save_member(&store, &member, "old body ［＃挿絵（挿絵/a.png）入る］").await;
            let prefix = ObjectPrefix::from(keys.prefix().clone());
            let image = keys.illustration("a.png").unwrap();
            store.write_small(&image, b"old image".to_vec()).await.unwrap();
            let repository = MemoryNovelRepository::from_records(vec![member]);
            let persistence = PersistenceService::new(store.clone());
            let mut scope = NovelReadScope::new(persistence.objects(), "virtual-epub");
            let mut book = load(scope.clone(), &record(9, "小説"), &[1], &repository, &persistence, None).await.unwrap();
            assert!(book.sections.next().await.unwrap().unwrap().element.body.contains("old body"));
            assert!(book.sections.next().await.is_none());
            assert_eq!(store.gate_info(&prefix).await.unwrap().pending_readers, 1);
            let epoch = store.close_gate(&prefix, "replacement").await.unwrap();
            store.open_gate(&prefix, "replacement", epoch).await.unwrap();
            let write = store.capture_writer(&prefix).await.unwrap();
            store.write_small_guarded(&write, &image, b"new image".to_vec()).await.unwrap();
            assert!(scope.read_small(&prefix, &image).await.is_err());
            scope.release_all().await.unwrap();
            assert_eq!(store.read_small(&image).await.unwrap().unwrap(), b"new image");
        });
    }

    #[test]
    fn virtual_members_reread_current_metadata_after_reader_admission() {
        use crate::platform::{NovelIdReservation, NovelMutation, PlatformFuture, mocks::{MemoryNovelRepository, MemoryObjectStore}};
        use futures::StreamExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        struct ReplacingRecords {
            inner: MemoryNovelRepository,
            objects: Arc<MemoryObjectStore>,
            replaced: AtomicBool,
        }
        impl NovelRepository for ReplacingRecords {
            fn get<'a>(&'a self, id: NovelId) -> PlatformFuture<'a, Result<Option<NovelRecord>>> { self.inner.get(id) }
            fn get_current<'a>(&'a self, id: NovelId) -> PlatformFuture<'a, Result<Option<NovelRecord>>> { self.inner.get(id) }
            fn get_many_current<'a>(&'a self, ids: &'a [NovelId]) -> PlatformFuture<'a, Result<Vec<Option<NovelRecord>>>> {
                Box::pin(async move {
                    let mut records = Vec::with_capacity(ids.len());
                    for id in ids { records.push(self.inner.get(*id).await?); }
                    Ok(records)
                })
            }
            fn query_current<'a>(&'a self, query: &'a NovelQuery) -> PlatformFuture<'a, Result<Vec<NovelRecord>>> {
                Box::pin(async move {
                    use crate::platform::NovelAccessFence;
                    let records = self.inner.query(query).await?;
                    if !self.replaced.swap(true, Ordering::SeqCst) {
                        let mut replacement = records[0].clone();
                        let keys = NovelObjectKeys::new(&replacement.sitename, &replacement.file_title, replacement.use_subdirectory)?;
                        let prefix = ObjectPrefix::from(keys.prefix().clone());
                        let epoch = self.objects.close_gate(&prefix, "replacement").await?;
                        self.objects.open_gate(&prefix, "replacement", epoch).await?;
                        let write = self.objects.capture_writer(&prefix).await?;
                        replacement.title = "Current member title".into();
                        self.inner.apply_batch_guarded(&write, vec![NovelMutation::Upsert(replacement)]).await?;
                    }
                    Ok(records)
                })
            }
            fn find_by_toc_url<'a>(&'a self, value: &'a str) -> PlatformFuture<'a, Result<Option<NovelRecord>>> { self.inner.find_by_toc_url(value) }
            fn find_by_title<'a>(&'a self, value: &'a str) -> PlatformFuture<'a, Result<Option<NovelRecord>>> { self.inner.find_by_title(value) }
            fn find_by_ncode<'a>(&'a self, value: &'a str) -> PlatformFuture<'a, Result<Option<NovelRecord>>> { self.inner.find_by_ncode(value) }
            fn count<'a>(&'a self, filter: &'a NovelFilter) -> PlatformFuture<'a, Result<u64>> { self.inner.count(filter) }
            fn query<'a>(&'a self, query: &'a NovelQuery) -> PlatformFuture<'a, Result<Vec<NovelRecord>>> { self.inner.query(query) }
            fn scan_ids<'a>(&'a self, filter: &'a NovelFilter, after: Option<NovelId>, limit: usize) -> PlatformFuture<'a, Result<Vec<NovelId>>> { self.inner.scan_ids(filter, after, limit) }
            fn allocate_id(&self) -> PlatformFuture<'_, Result<NovelIdReservation>> { self.inner.allocate_id() }
            fn resume_id(&self, id: NovelId, generation: i64) -> PlatformFuture<'_, Result<NovelIdReservation>> { self.inner.resume_id(id, generation) }
            fn allocate_id_for_job<'a>(&'a self, owner: &'a Arc<crate::platform::JobExecutionOwner>) -> PlatformFuture<'a, Result<NovelIdReservation>> { self.inner.allocate_id_for_job(owner) }
            fn resume_id_for_job<'a>(&'a self, owner: &'a Arc<crate::platform::JobExecutionOwner>, id: NovelId, generation: i64) -> PlatformFuture<'a, Result<NovelIdReservation>> { self.inner.resume_id_for_job(owner, id, generation) }
            fn release_id(&self, reservation: NovelIdReservation) -> PlatformFuture<'_, Result<()>> { self.inner.release_id(reservation) }
            fn reserve_create<'a>(&'a self, fence: &'a crate::platform::WriteFence, reservation: &'a NovelIdReservation, toc_url: &'a str) -> PlatformFuture<'a, Result<()>> { self.inner.reserve_create(fence, reservation, toc_url) }
            fn apply_create_guarded<'a>(&'a self, fence: &'a crate::platform::WriteFence, reservation: &'a NovelIdReservation, record: NovelRecord) -> PlatformFuture<'a, Result<()>> { self.inner.apply_create_guarded(fence, reservation, record) }
            fn apply_batch<'a>(&'a self, mutations: Vec<NovelMutation>) -> PlatformFuture<'a, Result<()>> { self.inner.apply_batch(mutations) }
        }
        futures::executor::block_on(async {
            let objects = Arc::new(MemoryObjectStore::new());
            let member = record(1, "小説");
            save_member(&objects, &member, "member body").await;
            let repository = ReplacingRecords {
                inner: MemoryNovelRepository::from_records(vec![member]), objects: objects.clone(), replaced: AtomicBool::new(false),
            };
            let persistence = PersistenceService::new(objects);
            let mut book = load(NovelReadScope::new(persistence.objects(), "current-member-test"), &record(9, "小説"), &[1], &repository, &persistence, None).await.unwrap();
            assert_eq!(book.toc.subtitles[0].chapter, "Current member title");
            let section = book.sections.next().await.unwrap().unwrap();
            assert_eq!(section.chapter, "Current member title");
            assert_eq!(section.element.body, "member body");
            assert!(book.sections.next().await.is_none());
        });
    }

    #[test]
    fn single_pass_load_assigns_aliases_and_shared_map_in_member_order() {
        use crate::platform::ObjectStore;
        use futures::StreamExt;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let one = record(1, "小説");
            let two = record(2, "小説");
            let (keys_one, _) = save_member(&store, &one, "first ［＃挿絵（挿絵/a.png）入る］").await;
            let (keys_two, _) = save_member(&store, &two, "second ［＃挿絵（挿絵/a.png）入る］").await;
            let image_one = keys_one.illustration("a.png").unwrap();
            let image_two = keys_two.illustration("a.png").unwrap();
            store.write_small(&image_one, b"one".to_vec()).await.unwrap();
            store.write_small(&image_two, b"two".to_vec()).await.unwrap();
            let repository = MemoryNovelRepository::from_records(vec![one, two]);
            let persistence = PersistenceService::new(store);
            let mut book = load(NovelReadScope::new(persistence.objects(), "single-pass"), &record(9, "小説"), &[1, 2], &repository, &persistence, None).await.unwrap();
            let first = book.sections.next().await.unwrap().unwrap();
            let second = book.sections.next().await.unwrap().unwrap();
            assert!(book.sections.next().await.is_none());
            assert!(first.element.body.contains("挿絵/v1-0.png"), "{}", first.element.body);
            assert!(second.element.body.contains("挿絵/v2-1.png"), "{}", second.element.body);
            let illustrations = book.illustrations.snapshot();
            assert_eq!(illustrations.get("挿絵/v1-0.png"), Some(&image_one));
            assert_eq!(illustrations.get("挿絵/v2-1.png"), Some(&image_two));
        });
    }

    #[test]
    fn browser_metadata_plan_builds_synthetic_toc_without_section_reads() {
        use crate::platform::ObjectStore;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let one = record(1, "小説");
            let two = record(2, "小説");
            let (keys_one, _) = save_member(&store, &one, "first body").await;
            save_member(&store, &two, "second body").await;
            let image = keys_one.illustration("a.png").unwrap();
            store.write_small(&image, b"image".to_vec()).await.unwrap();
            let repository = MemoryNovelRepository::from_records(vec![one, two]);
            let persistence = PersistenceService::new(store);
            let mut scope = NovelReadScope::new(persistence.objects(), "metadata-plan");
            let plan = load_browser_plan_metadata(&mut scope, &record(9, "小説"), &[1, 2], &repository, &persistence, None).await.unwrap().unwrap();
            assert_eq!(plan.sections.len(), 2);
            assert_eq!(plan.sections.iter().map(|section| section.member_index).collect::<Vec<_>>(), vec![0, 1]);
            assert_eq!(plan.toc.subtitles[0].index, "1");
            assert_eq!(plan.toc.subtitles[0].chapter, "Book 1");
            assert_eq!(plan.toc.subtitles[1].chapter, "Book 2");
            assert_eq!(plan.members[0].id, 1);
            assert!(plan.members[0].candidates.contains(&image), "stored illustration candidate missing");
            assert_eq!(plan.sections[0].key, keys_one.section("1", "episode"));
            let manifest = VirtualManifest::from_plan(9, "a".repeat(64), &plan);
            let encoded = serde_json::to_vec(&manifest).unwrap();
            let decoded: VirtualManifest = serde_json::from_slice(&encoded).unwrap();
            let restored = decoded.into_plan().unwrap();
            assert_eq!(restored.sections.len(), plan.sections.len());
            assert_eq!(restored.sections[0].key, plan.sections[0].key);
            assert_eq!(restored.members[0].candidates, plan.members[0].candidates);
            scope.release_all().await.unwrap();
        });
    }

    struct LeaseClock(std::sync::atomic::AtomicI64);

    impl crate::platform::Clock for LeaseClock {
        fn now_utc(&self) -> chrono::DateTime<chrono::Utc> {
            chrono::DateTime::from_timestamp(self.0.load(std::sync::atomic::Ordering::SeqCst), 0).unwrap()
        }
        fn advance(&self, duration: std::time::Duration) {
            self.0.fetch_add(duration.as_secs() as i64, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn virtual_output_readmits_a_lapsed_member_lease_after_batched_discovery() {
        use crate::platform::{Clock, NovelAccessFence, ObjectStore, ObjectPrefix};
        use futures::StreamExt;
        futures::executor::block_on(async {
            let store = Arc::new(crate::platform::mocks::MemoryObjectStore::new());
            let one = record(1, "小説");
            let two = record(2, "小説");
            let (keys_one, _) = save_member(&store, &one, "first body").await;
            save_member(&store, &two, "second body").await;
            let repository = MemoryNovelRepository::from_records(vec![one, two]);
            let persistence = PersistenceService::new(store.clone());
            let clock = Arc::new(LeaseClock(std::sync::atomic::AtomicI64::new(chrono::Utc::now().timestamp())));
            let mut scope = NovelReadScope::with_clock(&(store.clone() as Arc<dyn ObjectStore>), clock.clone(), "virtual-expiry");
            let prefix_one = ObjectPrefix::from(keys_one.prefix().clone());
            let member_one_lease = scope.lease_for(&prefix_one).await.unwrap().lease().clone();
            let mut book = load(scope.clone(), &record(9, "小説"), &[1, 2], &repository, &persistence, None).await.unwrap();
            // Discovery has admitted both members. Simulate the first member's
            // durable row lapsing while the second member was processed, then
            // cross the renewal cadence before the output pass re-reads it.
            store.release_reader(&prefix_one, &member_one_lease).await.unwrap();
            clock.advance(std::time::Duration::from_secs(crate::platform::READER_LEASE_SECS as u64 + 1));
            let first = book.sections.next().await.unwrap().unwrap();
            assert_eq!(first.element.body, "first body");
            let second = book.sections.next().await.unwrap().unwrap();
            assert_eq!(second.element.body, "second body");
            assert!(book.sections.next().await.is_none());
            scope.release_all().await.unwrap();
        });
    }
}
