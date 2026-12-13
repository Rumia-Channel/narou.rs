//! 本文セクションの世代不整合を、保存済みの候補から安全に修復する。
//!
//! 変換時の `section generation changed during conversion` は、TOC が指す
//! 世代と本文ファイルに記録された世代がずれた状態を意味する。ダウンロード
//! 処理は原則として同じ世代情報を本文と TOC へ書くが、話題名の変更を挟んだ
//! 中断・外部ツールによる復元・手動編集・転送途中の失敗で、正しい本文だけが
//! 別名ファイルや `本文/cache/` に残ることがある。
//!
//! このモジュールは native CLI から使う修復エンジンで、YAML / SQLite の
//! どちらの保存方式でも同じ ObjectStore 経路を通る。本文を新しく捏造せず、
//! 既存ファイルのうち一番安全な候補を canonical キーへそろえ、TOC の世代
//! 情報をその候補へ戻す。外した重複ファイルは削除せず `本文/cache/` へ
//! 退避する。

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::application::novel_access::{NovelReadLease, NovelWriteGuard};
use crate::db::NovelRecord;
use crate::downloader::persistence::{
    PersistenceService, deserialize_section, deserialize_toc, section_filename,
    section_matches_generation, serialize_section, serialize_toc,
};
use crate::downloader::types::{SectionFile, SubtitleInfo, TocFile};
use crate::error::{NarouError, Result};
use crate::platform::{NovelObjectKeys, ObjectKey, ObjectPrefix, ObjectStore};

/// Ruby/Rust が同じ論理取得の本文と TOC を別々に採番したときに残り得る、
/// ミリ秒単位の時刻差だけを同一世代として扱う許容幅。連続した別更新を
/// 混同しないよう、必要最小限の 2 秒に限定する。
const GENERATION_CLOSE_TOLERANCE_SECS: i64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairProblem {
    Missing,
    GenerationMismatch,
    ParseFailure,
}

impl RepairProblem {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "本文ファイルなし",
            Self::GenerationMismatch => "世代不一致",
            Self::ParseFailure => "YAML 読み取り失敗",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairReason {
    /// TOC の世代と一致する候補を使う。
    ExactGeneration,
    /// TOC の世代時刻とごく近い候補を使い、TOC をその正確な時刻へそろえる。
    CloseGeneration,
    /// 可視テキストが同じで、挿絵参照をより多く保持する候補を残す。
    ResourcePreserved,
    /// 内容が同じなら、cache の無時刻コピーより現行の canonical を残す。
    CanonicalPreserved,
    /// 世代一致候補はないが、内容が同一系統の候補だけだった。
    SingleContentLineage,
}

impl RepairReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExactGeneration => "世代が一致する本文",
            Self::CloseGeneration => "世代時刻が近い本文",
            Self::ResourcePreserved => "挿絵参照を保持する本文",
            Self::CanonicalPreserved => "現行の canonical 本文",
            Self::SingleContentLineage => "内容が一致する本文",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SectionRepairReport {
    pub index: String,
    pub subtitle: String,
    pub problem: RepairProblem,
    pub selected: String,
    pub reason: RepairReason,
    pub write_body: bool,
    pub toc_changed: bool,
    pub parked: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UnresolvedSectionReport {
    pub index: String,
    pub subtitle: String,
    pub problem: RepairProblem,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct NovelRepairReport {
    pub valid_sections: usize,
    pub planned: Vec<SectionRepairReport>,
    pub unresolved: Vec<UnresolvedSectionReport>,
    pub toc_missing: bool,
    pub applied: bool,
}

impl NovelRepairReport {
    pub fn is_clean(&self) -> bool {
        !self.toc_missing && self.planned.is_empty() && self.unresolved.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationMatch {
    None,
    /// Ruby-era unstamped bodies are readable as legacy, but they carry no
    /// precise generation timestamp and are weaker repair evidence.
    Legacy,
    Close,
    Exact,
}

impl GenerationMatch {
    fn rank(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Legacy => 1,
            Self::Close => 2,
            Self::Exact => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateLocation {
    Cache,
    Root,
    Canonical,
}

impl CandidateLocation {
    fn rank(self) -> u8 {
        match self {
            Self::Cache => 1,
            Self::Root => 2,
            Self::Canonical => 3,
        }
    }
}

#[derive(Debug, Clone)]
struct SectionCandidate {
    key: ObjectKey,
    relative: String,
    section: SectionFile,
    location: CandidateLocation,
    generation: GenerationMatch,
    file_subtitle_match: bool,
    subtitle_match: bool,
    href_match: bool,
    resource_refs: usize,
    retrievable_resource_refs: usize,
    localized_resource_refs: usize,
    content_markup_len: usize,
    visible_len: usize,
    visible_signature: [u8; 32],
    timestamp: Option<i64>,
}

#[derive(Debug, Clone)]
struct ParkPlan {
    source_key: ObjectKey,
    source_name: String,
    destination_key: ObjectKey,
    destination_name: String,
}

#[derive(Debug, Clone)]
struct InternalSectionPlan {
    position: usize,
    subtitle: SubtitleInfo,
    problem: RepairProblem,
    selected: SectionCandidate,
    reason: RepairReason,
    canonical_key: ObjectKey,
    corrected: SectionFile,
    write_body: bool,
    toc_changed: bool,
    parks: Vec<ParkPlan>,
}

/// 1 作品を検査し、`dry_run` でなければ修復を確定する。
///
/// writer fence はネットワークや長い処理の前ではなく、この検査の開始時点に
/// capture 済みのものを使う。修復中に別 writer が同じ canonical データを
/// 書き換えることはできず、読み取りは同じ epoch の reader lease を通る。
pub fn repair_record(record: &NovelRecord) -> Result<NovelRepairReport> {
    let write = crate::native::materialization::capture_write_for_record(record)?;
    let keys = crate::platform::NovelObjectKeys::new(
        &record.sitename,
        &record.file_title,
        record.use_subdirectory,
    )?;
    crate::native::materialization::block_on(async move {
        let inventory = crate::db::inventory::Inventory::with_default_root()?;
        let objects = crate::native::materialization::read_store(inventory.root_dir())?;
        let mut lease = NovelReadLease::admit(&objects, write.prefix(), "section-repair").await?;
        let result = repair_with_access(&objects, &write, &mut lease, &keys, false).await;
        let released = lease.release().await;
        match result {
            Ok(report) => {
                released?;
                Ok(report)
            }
            Err(error) => Err(error),
        }
    })
}

/// Read-only inspection used by dry-run scans and export warnings. Unlike
/// [`repair_record`], this never captures the novel write fence, so an
/// advisory scan cannot block or exclude a download/conversion already using
/// the novel.
pub fn inspect_record(record: &NovelRecord) -> Result<NovelRepairReport> {
    let keys = crate::platform::NovelObjectKeys::new(
        &record.sitename,
        &record.file_title,
        record.use_subdirectory,
    )?;
    crate::native::materialization::block_on(async move {
        let inventory = crate::db::inventory::Inventory::with_default_root()?;
        let objects = crate::native::materialization::read_store(inventory.root_dir())?;
        let prefix = ObjectPrefix::from(keys.prefix().clone());
        let mut lease = NovelReadLease::admit(&objects, &prefix, "section-repair-scan").await?;
        let result = scan_with_access(&objects, &mut lease, &keys).await;
        let released = lease.release().await;
        match result {
            Ok(outcome) => {
                released?;
                Ok(outcome.report)
            }
            Err(error) => Err(error),
        }
    })
}

struct ScanOutcome {
    toc: TocFile,
    plans: Vec<InternalSectionPlan>,
    report: NovelRepairReport,
}

struct PlanContext<'a> {
    keys: &'a NovelObjectKeys,
    names: &'a HashSet<String>,
    repair_timestamp: &'a str,
}

async fn repair_with_access(
    objects: &Arc<dyn ObjectStore>,
    write: &NovelWriteGuard,
    lease: &mut NovelReadLease,
    keys: &NovelObjectKeys,
    dry_run: bool,
) -> Result<NovelRepairReport> {
    let mut outcome = scan_with_access(objects, lease, keys).await?;
    if !dry_run && !outcome.plans.is_empty() {
        apply_plans(write, lease, keys, &mut outcome.toc, &outcome.plans).await?;
        outcome.report.applied = true;
    }
    Ok(outcome.report)
}

async fn scan_with_access(
    objects: &Arc<dyn ObjectStore>,
    lease: &mut NovelReadLease,
    keys: &NovelObjectKeys,
) -> Result<ScanOutcome> {
    let persistence = PersistenceService::new(objects.clone());
    let Some(toc_bytes) = lease.read_small(&keys.toc()).await? else {
        return Ok(ScanOutcome {
            toc: TocFile {
                title: String::new(),
                author: String::new(),
                toc_url: String::new(),
                story: None,
                subtitles: Vec::new(),
                novel_type: None,
            },
            plans: Vec::new(),
            report: NovelRepairReport {
                valid_sections: 0,
                planned: Vec::new(),
                unresolved: Vec::new(),
                toc_missing: true,
                applied: false,
            },
        });
    };
    let toc = deserialize_toc(&toc_bytes)?;
    let names = persistence.list_novel_object_names(keys).await?;
    let repair_timestamp = Utc::now()
        .format("%Y.%m.%d@%H.%M.%S%.3f.repair")
        .to_string();

    let context = PlanContext {
        keys,
        names: &names,
        repair_timestamp: &repair_timestamp,
    };
    let mut valid_sections = 0usize;
    let mut plans = Vec::new();
    let mut unresolved = Vec::new();

    for (position, subtitle) in toc.subtitles.iter().enumerate() {
        let stored = read_stored_section(lease, keys, subtitle).await?;
        let problem = match stored {
            Some((_key, bytes)) => match deserialize_section(&bytes) {
                Ok(section) if section_matches_generation(&section, subtitle) => {
                    valid_sections += 1;
                    continue;
                }
                Ok(_) => Some(RepairProblem::GenerationMismatch),
                Err(_) => Some(RepairProblem::ParseFailure),
            },
            None => Some(RepairProblem::Missing),
        };
        let Some(problem) = problem else {
            continue;
        };

        let (candidates, unreadable) = collect_candidates(lease, keys, &names, subtitle).await?;
        match choose_candidate(&candidates) {
            Some((selected, reason)) => {
                plans.push(build_plan(
                    position, subtitle, problem, selected, reason, &context,
                )?);
            }
            None => {
                let reason = if candidates.is_empty() {
                    if unreadable > 0 {
                        format!("読み取れる本文候補がありません (壊れた YAML: {unreadable} 件)")
                    } else {
                        "本文候補がありません".to_string()
                    }
                } else {
                    "本文内容の異なる候補が複数あり、自動判定できません".to_string()
                };
                unresolved.push(UnresolvedSectionReport {
                    index: subtitle.index.clone(),
                    subtitle: subtitle.subtitle.clone(),
                    problem,
                    reason,
                });
            }
        }
    }

    let report = NovelRepairReport {
        valid_sections,
        planned: plans.iter().map(public_plan).collect(),
        unresolved,
        toc_missing: false,
        applied: false,
    };
    Ok(ScanOutcome { toc, plans, report })
}

fn public_plan(plan: &InternalSectionPlan) -> SectionRepairReport {
    SectionRepairReport {
        index: plan.subtitle.index.clone(),
        subtitle: plan.subtitle.subtitle.clone(),
        problem: plan.problem,
        selected: plan.selected.relative.clone(),
        reason: plan.reason,
        write_body: plan.write_body,
        toc_changed: plan.toc_changed,
        parked: plan
            .parks
            .iter()
            .map(|park| format!("{} -> {}", park.source_name, park.destination_name))
            .collect(),
    }
}

async fn read_stored_section(
    lease: &mut NovelReadLease,
    keys: &NovelObjectKeys,
    subtitle: &SubtitleInfo,
) -> Result<Option<(ObjectKey, Vec<u8>)>> {
    let key = keys.section(&subtitle.index, &subtitle.file_subtitle);
    if let Some(bytes) = lease.read_small(&key).await? {
        return Ok(Some((key, bytes)));
    }
    for fallback in keys.legacy_section_fallbacks(&subtitle.index, &subtitle.file_subtitle) {
        if let Some(bytes) = lease.read_small(&fallback).await? {
            return Ok(Some((fallback, bytes)));
        }
    }
    Ok(None)
}

fn object_key_for_name(keys: &NovelObjectKeys, name: &str) -> Result<ObjectKey> {
    ObjectKey::try_new(format!(
        "{}/{}",
        keys.prefix().as_ref().trim_end_matches('/'),
        name
    ))
}

fn stem_matches_index(file: &str, index: &str) -> bool {
    let Some(stem) = file.strip_suffix(".yaml") else {
        return false;
    };
    let stem_index = stem.split_once(' ').map(|(index, _)| index).unwrap_or(stem);
    !stem_index.is_empty() && stem_index == index
}

fn section_name_location(name: &str, index: &str) -> Option<CandidateLocation> {
    let rest = name.strip_prefix("本文/")?;
    if !rest.contains('/') {
        return stem_matches_index(rest, index).then_some(CandidateLocation::Root);
    }
    let cache = rest.strip_prefix("cache/")?;
    let mut parts = cache.split('/');
    let timestamp = parts.next()?;
    let file = parts.next()?;
    if timestamp.is_empty() || parts.next().is_some() || !stem_matches_index(file, index) {
        return None;
    }
    Some(CandidateLocation::Cache)
}

async fn collect_candidates(
    lease: &mut NovelReadLease,
    keys: &NovelObjectKeys,
    names: &HashSet<String>,
    subtitle: &SubtitleInfo,
) -> Result<(Vec<SectionCandidate>, usize)> {
    let canonical_key = keys.section(&subtitle.index, &subtitle.file_subtitle);
    let canonical_relative = format!("本文/{}", section_filename(subtitle));
    let mut candidates = Vec::new();
    let mut unreadable = 0usize;
    for name in names {
        let Some(mut location) = section_name_location(name, &subtitle.index) else {
            continue;
        };
        if name == &canonical_relative {
            location = CandidateLocation::Canonical;
        }
        let key = object_key_for_name(keys, name)?;
        let Some(bytes) = lease.read_small(&key).await? else {
            continue;
        };
        let Ok(section) = deserialize_section(&bytes) else {
            unreadable += 1;
            continue;
        };
        candidates.push(make_candidate(
            key,
            name.clone(),
            section,
            location,
            subtitle,
            &canonical_key,
        ));
    }
    candidates.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok((candidates, unreadable))
}

fn make_candidate(
    key: ObjectKey,
    relative: String,
    section: SectionFile,
    location: CandidateLocation,
    subtitle: &SubtitleInfo,
    canonical_key: &ObjectKey,
) -> SectionCandidate {
    let location = if key == *canonical_key {
        CandidateLocation::Canonical
    } else {
        location
    };
    let (visible_signature, visible_len) = visible_signature(&section);
    let introduction_resources = resource_reference_counts(&section.element.introduction);
    let body_resources = resource_reference_counts(&section.element.body);
    let postscript_resources = resource_reference_counts(&section.element.postscript);
    SectionCandidate {
        generation: generation_match(&section, subtitle),
        file_subtitle_match: section.file_subtitle == subtitle.file_subtitle,
        subtitle_match: section.subtitle == subtitle.subtitle,
        href_match: section.href == subtitle.href,
        resource_refs: introduction_resources.0 + body_resources.0 + postscript_resources.0,
        retrievable_resource_refs: introduction_resources.1
            + body_resources.1
            + postscript_resources.1,
        localized_resource_refs: introduction_resources.2
            + body_resources.2
            + postscript_resources.2,
        content_markup_len: section.element.introduction.len()
            + section.element.body.len()
            + section.element.postscript.len(),
        visible_len,
        visible_signature,
        timestamp: section
            .download_time
            .as_deref()
            .and_then(crate::db::ruby_time::parse_ruby_time)
            .map(|time| time.timestamp()),
        key,
        relative,
        section,
        location,
    }
}

fn generation_match(section: &SectionFile, subtitle: &SubtitleInfo) -> GenerationMatch {
    if section.download_revision.max(1) != subtitle.download_revision.max(1) {
        return GenerationMatch::None;
    }
    if subtitle
        .download_time
        .as_ref()
        .is_none_or(|time| section.download_time.as_ref() == Some(time))
    {
        return GenerationMatch::Exact;
    }
    if section.download_revision == 0 && section.download_time.is_none() {
        return GenerationMatch::Legacy;
    }
    let (Some(section_time), Some(subtitle_time)) = (
        section
            .download_time
            .as_deref()
            .and_then(crate::db::ruby_time::parse_ruby_time),
        subtitle
            .download_time
            .as_deref()
            .and_then(crate::db::ruby_time::parse_ruby_time),
    ) else {
        return GenerationMatch::None;
    };
    if (section_time - subtitle_time).num_seconds().abs() <= GENERATION_CLOSE_TOLERANCE_SECS {
        GenerationMatch::Close
    } else {
        GenerationMatch::None
    }
}

fn tag_pattern() -> &'static regex::Regex {
    static PATTERN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)<[^>]*>").expect("valid tag pattern"));
    &PATTERN
}

fn image_tag_pattern() -> &'static regex::Regex {
    static PATTERN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)<img\b[^>]*>").expect("valid image tag pattern"));
    &PATTERN
}

fn image_source_pattern() -> &'static regex::Regex {
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\ssrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
            .expect("valid image source pattern")
    });
    &PATTERN
}

/// Return `(all resource references, retrievable image references, references
/// already localized below the novel directory)`. Pixiv image markers count as
/// references but not as retrievable images, because conversion may still fail
/// to materialize them. Remote `<img>` URLs are weaker than localized files
/// but stronger than unresolved markers.
fn resource_reference_counts(body: &str) -> (usize, usize, usize) {
    let mut references = 0usize;
    let mut retrievable = 0usize;
    let mut localized = 0usize;
    for tag in image_tag_pattern().find_iter(body) {
        references += 1;
        let Some(source) = image_source_pattern().captures(tag.as_str()) else {
            continue;
        };
        let source = source
            .get(1)
            .or_else(|| source.get(2))
            .or_else(|| source.get(3))
            .map(|capture| capture.as_str().trim())
            .unwrap_or_default();
        if source.is_empty() {
            continue;
        }
        let lower = source.to_ascii_lowercase();
        if !source.starts_with('/') && !source.contains(':') {
            // A relative `挿絵/...` reference is already backed by the library.
            retrievable += 1;
            localized += 1;
        } else if lower.starts_with("https://")
            || lower.starts_with("http://")
            || source.starts_with("//")
            || lower.starts_with("data:")
        {
            retrievable += 1;
        }
    }
    references += pixiv_resource_pattern().find_iter(body).count();
    (references, retrievable, localized)
}

fn pixiv_resource_pattern() -> &'static regex::Regex {
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\[(?:pixivimage|uploadedimage):[^\]\r\n]+\]")
            .expect("valid pixiv resource pattern")
    });
    &PATTERN
}

fn visible_text(text: &str) -> (String, usize) {
    // Pixiv resource markers are references, not prose. `<img>` tags are
    // already removed with the other HTML below; bracketed Pixiv references
    // must be ignored the same way, or a copy that only lost those references
    // looks like different text and cannot be salvaged.
    let without_resources = pixiv_resource_pattern().replace_all(text, "");
    let without_tags = tag_pattern().replace_all(&without_resources, "");
    let mut normalized = String::with_capacity(without_tags.len());
    let mut len = 0usize;
    for character in without_tags
        .chars()
        .filter(|character| !character.is_whitespace())
    {
        normalized.push(character);
        len += 1;
    }
    (normalized, len)
}

/// 本文・前書き・後書きから、HTML タグと空白を除いた可視テキストの指紋を
/// 作る。`<img>` を `<br>` へ置き換えただけの壊れた取得でも、文章そのものが
/// 同じなら同一系統として扱える。区切り文字を挟むのでフィールド境界で
/// 別の文字列が衝突しない。
fn visible_signature(section: &SectionFile) -> ([u8; 32], usize) {
    let (introduction, introduction_len) = visible_text(&section.element.introduction);
    let (body, body_len) = visible_text(&section.element.body);
    let (postscript, postscript_len) = visible_text(&section.element.postscript);
    let mut hasher = Sha256::new();
    hasher.update(introduction.as_bytes());
    hasher.update([0x1e]);
    hasher.update(body.as_bytes());
    hasher.update([0x1e]);
    hasher.update(postscript.as_bytes());
    (
        hasher.finalize().into(),
        introduction_len + body_len + postscript_len,
    )
}

fn bool_rank(value: bool) -> u8 {
    u8::from(value)
}

fn compare_compatible(left: &SectionCandidate, right: &SectionCandidate) -> Ordering {
    left.generation
        .rank()
        .cmp(&right.generation.rank())
        .then_with(|| left.location.rank().cmp(&right.location.rank()))
        .then_with(|| {
            bool_rank(left.file_subtitle_match).cmp(&bool_rank(right.file_subtitle_match))
        })
        .then_with(|| bool_rank(left.subtitle_match).cmp(&bool_rank(right.subtitle_match)))
        .then_with(|| bool_rank(left.href_match).cmp(&bool_rank(right.href_match)))
        .then_with(|| left.resource_refs.cmp(&right.resource_refs))
        .then_with(|| {
            left.retrievable_resource_refs
                .cmp(&right.retrievable_resource_refs)
        })
        .then_with(|| {
            left.localized_resource_refs
                .cmp(&right.localized_resource_refs)
        })
        .then_with(|| left.content_markup_len.cmp(&right.content_markup_len))
        .then_with(|| {
            left.timestamp
                .unwrap_or(i64::MIN)
                .cmp(&right.timestamp.unwrap_or(i64::MIN))
        })
        // Deterministic tie-break: prefer the lexicographically smaller path.
        .then_with(|| right.relative.cmp(&left.relative))
}

fn compare_preserved(left: &SectionCandidate, right: &SectionCandidate) -> Ordering {
    left.resource_refs
        .cmp(&right.resource_refs)
        .then_with(|| {
            left.retrievable_resource_refs
                .cmp(&right.retrievable_resource_refs)
        })
        .then_with(|| {
            left.localized_resource_refs
                .cmp(&right.localized_resource_refs)
        })
        .then_with(|| left.content_markup_len.cmp(&right.content_markup_len))
        // Between equally rich copies, keep the live root/canonical file over
        // resurrecting a cache duplicate. A legacy cache copy is weaker
        // evidence than precise provenance carried by the working file.
        .then_with(|| left.location.rank().cmp(&right.location.rank()))
        .then_with(|| {
            bool_rank(left.file_subtitle_match).cmp(&bool_rank(right.file_subtitle_match))
        })
        .then_with(|| bool_rank(left.subtitle_match).cmp(&bool_rank(right.subtitle_match)))
        .then_with(|| bool_rank(left.href_match).cmp(&bool_rank(right.href_match)))
        .then_with(|| left.visible_len.cmp(&right.visible_len))
        .then_with(|| {
            left.timestamp
                .unwrap_or(i64::MIN)
                .cmp(&right.timestamp.unwrap_or(i64::MIN))
        })
        .then_with(|| left.generation.rank().cmp(&right.generation.rank()))
        .then_with(|| right.relative.cmp(&left.relative))
}

fn choose_candidate(candidates: &[SectionCandidate]) -> Option<(SectionCandidate, RepairReason)> {
    // Legacy-unstamped bodies are readable, but they are weak evidence when
    // choosing between different contents. Only an exact/close generation can
    // authoritatively resolve a conflict; legacy copies participate below only
    // when every candidate is the same visible text.
    let reference = candidates
        .iter()
        .filter(|candidate| {
            matches!(
                candidate.generation,
                GenerationMatch::Exact | GenerationMatch::Close
            )
        })
        .max_by(|left, right| compare_compatible(left, right))
        .cloned();
    if let Some(reference) = reference {
        // 文章が同じなのに最新世代だけ挿絵参照を失っている、という取得時の
        // 欠損では、挿絵を残す旧世代を「内容を保持する正しいコピー」として
        // 優先する。文章そのものが違う候補同士はここで入れ替えない。
        if let Some((preserved, reason)) = candidates
            .iter()
            .filter_map(|candidate| {
                if candidate.visible_signature != reference.visible_signature
                    || candidate.key == reference.key
                {
                    return None;
                }
                let richer_resources = candidate.resource_refs > reference.resource_refs
                    || (candidate.resource_refs == reference.resource_refs
                        && candidate.retrievable_resource_refs
                            > reference.retrievable_resource_refs)
                    || (candidate.resource_refs == reference.resource_refs
                        && candidate.retrievable_resource_refs
                            == reference.retrievable_resource_refs
                        && candidate.localized_resource_refs > reference.localized_resource_refs);
                if richer_resources {
                    return Some((candidate, RepairReason::ResourcePreserved));
                }
                // A cache copy with no timestamp is accepted as legacy, but
                // when its content is exactly as rich as the live copy there
                // is no reason to resurrect it over the current canonical
                // file. Keeping the canonical copy also preserves its more
                // precise download provenance.
                if candidate.resource_refs == reference.resource_refs
                    && candidate.retrievable_resource_refs == reference.retrievable_resource_refs
                    && candidate.localized_resource_refs == reference.localized_resource_refs
                    && candidate.content_markup_len == reference.content_markup_len
                    && candidate.location.rank() > reference.location.rank()
                {
                    return Some((candidate, RepairReason::CanonicalPreserved));
                }
                None
            })
            .max_by(|(left, _), (right, _)| compare_preserved(left, right))
            .map(|(candidate, reason)| (candidate.clone(), reason))
        {
            return Some((preserved, reason));
        }
        let reason = match reference.generation {
            GenerationMatch::Exact => RepairReason::ExactGeneration,
            GenerationMatch::Close => RepairReason::CloseGeneration,
            GenerationMatch::Legacy => RepairReason::SingleContentLineage,
            GenerationMatch::None => unreachable!("generation reference cannot be none"),
        };
        return Some((reference, reason));
    }

    let first = candidates.first()?;
    if candidates
        .iter()
        .any(|candidate| candidate.visible_signature != first.visible_signature)
    {
        return None;
    }
    candidates
        .iter()
        .max_by(|left, right| compare_preserved(left, right))
        .cloned()
        .map(|candidate| (candidate, RepairReason::SingleContentLineage))
}

fn corrected_section(candidate: &SectionCandidate, subtitle: &SubtitleInfo) -> SectionFile {
    let mut corrected = candidate.section.clone();
    corrected.index.clone_from(&subtitle.index);
    corrected.href.clone_from(&subtitle.href);
    corrected.chapter.clone_from(&subtitle.chapter);
    corrected.subchapter.clone_from(&subtitle.subchapter);
    corrected.subtitle.clone_from(&subtitle.subtitle);
    corrected.file_subtitle.clone_from(&subtitle.file_subtitle);
    corrected.subdate.clone_from(&subtitle.subdate);
    corrected.subupdate.clone_from(&subtitle.subupdate);
    // download_time / download_revision は候補の出典情報なので残し、
    // TOC 側をこの値へ合わせる。本文取得時刻を現在時刻へ偽装しない。
    corrected
}

fn build_plan(
    position: usize,
    subtitle: &SubtitleInfo,
    problem: RepairProblem,
    selected: SectionCandidate,
    reason: RepairReason,
    context: &PlanContext<'_>,
) -> Result<InternalSectionPlan> {
    let keys = context.keys;
    let canonical_key = keys.section(&subtitle.index, &subtitle.file_subtitle);
    let corrected = corrected_section(&selected, subtitle);
    let metadata_changed = corrected.index != selected.section.index
        || corrected.href != selected.section.href
        || corrected.chapter != selected.section.chapter
        || corrected.subchapter != selected.section.subchapter
        || corrected.subtitle != selected.section.subtitle
        || corrected.file_subtitle != selected.section.file_subtitle
        || corrected.subdate != selected.section.subdate
        || corrected.subupdate != selected.section.subupdate;
    let write_body = selected.key != canonical_key || metadata_changed;
    let toc_changed = subtitle.download_time != selected.section.download_time
        || subtitle.download_revision != selected.section.download_revision;
    let parks = plan_parks(
        keys,
        context.names,
        subtitle,
        &canonical_key,
        &selected.key,
        context.repair_timestamp,
    )?;
    Ok(InternalSectionPlan {
        position,
        subtitle: subtitle.clone(),
        problem,
        selected,
        reason,
        canonical_key,
        corrected,
        write_body,
        toc_changed,
        parks,
    })
}

fn plan_parks(
    keys: &NovelObjectKeys,
    names: &HashSet<String>,
    subtitle: &SubtitleInfo,
    canonical_key: &ObjectKey,
    selected_key: &ObjectKey,
    repair_timestamp: &str,
) -> Result<Vec<ParkPlan>> {
    let mut parks = Vec::new();
    for name in names {
        let Some(rest) = name.strip_prefix("本文/") else {
            continue;
        };
        // 直接子だけが現行本文。cache 配下は既に退避済みなので触らない。
        if rest.contains('/') || !stem_matches_index(rest, &subtitle.index) {
            continue;
        }
        let source_key = object_key_for_name(keys, name)?;
        // 選択した canonical が現に正しい場所にある場合だけ残す。別候補を
        // canonical へ写す場合は、上書きされる旧 canonical も必ず先に退避する。
        if source_key == *canonical_key && selected_key == canonical_key {
            continue;
        }
        let destination_name = format!("本文/cache/{repair_timestamp}/{rest}");
        let destination_key = object_key_for_name(keys, &destination_name)?;
        parks.push(ParkPlan {
            source_key,
            source_name: name.clone(),
            destination_key,
            destination_name,
        });
    }
    parks.sort_by(|left, right| left.source_name.cmp(&right.source_name));
    Ok(parks)
}

async fn apply_plans(
    write: &NovelWriteGuard,
    lease: &mut NovelReadLease,
    keys: &NovelObjectKeys,
    toc: &mut TocFile,
    plans: &[InternalSectionPlan],
) -> Result<()> {
    // canonical を上書きする前に、外す現行ファイルをすべて cache へ写す。
    // これにより途中失敗しても壊れた原文まで失われない。削除は TOC 公開後。
    let mut parked_bytes = Vec::new();
    for plan in plans {
        for park in &plan.parks {
            let bytes = lease.read_small(&park.source_key).await?.ok_or_else(|| {
                NarouError::Platform(format!("repair source disappeared: {}", park.source_key))
            })?;
            parked_bytes.push((park, bytes));
        }
    }
    for (park, bytes) in &parked_bytes {
        write
            .write_small(&park.destination_key, bytes.clone())
            .await?;
    }

    for plan in plans {
        if plan.write_body {
            write
                .write_small(
                    &plan.canonical_key,
                    serialize_section(&plan.corrected)?.into_bytes(),
                )
                .await?;
        }
    }

    let mut toc_changed = false;
    for plan in plans {
        if plan.toc_changed {
            let entry = &mut toc.subtitles[plan.position];
            entry
                .download_time
                .clone_from(&plan.selected.section.download_time);
            entry.download_revision = plan.selected.section.download_revision;
            toc_changed = true;
        }
    }
    if toc_changed {
        write
            .write_small(&keys.toc(), serialize_toc(toc)?.into_bytes())
            .await?;
    }

    // 公開後に検証してから重複を外す。検証に失敗した場合は cache へ退避済み
    // のまま canonical 側だけを残し、修復し切ったと偽らない。
    for plan in plans {
        let subtitle = &toc.subtitles[plan.position];
        let bytes = lease
            .read_small(&plan.canonical_key)
            .await?
            .ok_or_else(|| {
                NarouError::Platform(format!(
                    "repaired section disappeared: {}",
                    plan.canonical_key
                ))
            })?;
        let section = deserialize_section(&bytes)?;
        if !section_matches_generation(&section, subtitle) {
            return Err(NarouError::Platform(format!(
                "repaired section failed validation: {}",
                plan.canonical_key
            )));
        }
    }

    for plan in plans {
        for park in &plan.parks {
            // The old canonical object is parked before the replacement is
            // written, but its source path is the same as the destination.
            // Deleting that key here would delete the just-written repair.
            if park.source_key == plan.canonical_key {
                continue;
            }
            write.delete(&park.source_key).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloader::types::{SectionElement, TocFile};
    use crate::platform::mocks::MemoryObjectStore;

    fn subtitle(file_subtitle: &str, download_time: Option<&str>) -> SubtitleInfo {
        SubtitleInfo {
            index: "1".to_string(),
            href: "/episode/1".to_string(),
            chapter: String::new(),
            subchapter: String::new(),
            subtitle: "自慢の妹".to_string(),
            file_subtitle: file_subtitle.to_string(),
            subdate: "2026-01-01 00:00:00".to_string(),
            subupdate: None,
            download_time: download_time.map(str::to_string),
            download_revision: 0,
        }
    }

    fn section(
        subtitle: &SubtitleInfo,
        file_subtitle: &str,
        download_time: Option<&str>,
        body: &str,
    ) -> SectionFile {
        SectionFile {
            index: subtitle.index.clone(),
            href: subtitle.href.clone(),
            chapter: String::new(),
            subchapter: String::new(),
            subtitle: subtitle.subtitle.clone(),
            file_subtitle: file_subtitle.to_string(),
            subdate: subtitle.subdate.clone(),
            subupdate: None,
            download_time: download_time.map(str::to_string),
            download_revision: 0,
            element: SectionElement {
                data_type: "text".to_string(),
                introduction: String::new(),
                postscript: String::new(),
                body: body.to_string(),
            },
        }
    }

    fn toc(subtitle: SubtitleInfo) -> TocFile {
        TocFile {
            title: "title".to_string(),
            author: "author".to_string(),
            toc_url: "https://example.test/novel".to_string(),
            story: None,
            subtitles: vec![subtitle],
            novel_type: Some(1),
        }
    }

    async fn write_object(
        write: &NovelWriteGuard,
        keys: &NovelObjectKeys,
        name: &str,
        bytes: Vec<u8>,
    ) {
        let key = ObjectKey::try_new(format!("{}/{name}", keys.prefix().as_ref())).unwrap();
        write.write_small(&key, bytes).await.unwrap();
    }

    async fn read_object(
        objects: &Arc<dyn ObjectStore>,
        keys: &NovelObjectKeys,
        name: &str,
    ) -> Option<Vec<u8>> {
        let key = ObjectKey::try_new(format!("{}/{name}", keys.prefix().as_ref())).unwrap();
        objects.read_small(&key).await.unwrap()
    }

    async fn fixture() -> (Arc<dyn ObjectStore>, NovelWriteGuard, NovelObjectKeys) {
        let objects: Arc<dyn ObjectStore> = Arc::new(MemoryObjectStore::default());
        let keys = NovelObjectKeys::new("site", "title", false).unwrap();
        let write = NovelWriteGuard::capture_for(&objects, None, &keys)
            .await
            .unwrap();
        (objects, write, keys)
    }

    #[tokio::test]
    async fn repair_restores_resource_rich_intact_generation() {
        let (objects, write, keys) = fixture().await;
        let toc_entry = subtitle("自慢の妹", Some("2026-04-28 21:31:13.235795 +0000"));
        let toc_bytes = serialize_toc(&toc(toc_entry.clone())).unwrap().into_bytes();
        write.write_small(&keys.toc(), toc_bytes).await.unwrap();

        // The live canonical file is old but intact; the renamed newer file is
        // the same visible text with every image tag replaced by a blank line.
        let intact = section(
            &toc_entry,
            "自慢の妹",
            Some("2025-11-27 03:56:47.589690 +0900"),
            "<p>同じ文章</p>\n<p><img src=\"image.png\"></p>",
        );
        let broken = section(
            &toc_entry,
            "短編",
            Some("2026-04-28 21:31:13.234229 +0000"),
            "<p>同じ文章</p>\n<p><br></p>",
        );
        write_object(
            &write,
            &keys,
            "本文/1 自慢の妹.yaml",
            serialize_section(&intact).unwrap().into_bytes(),
        )
        .await;
        write_object(
            &write,
            &keys,
            "本文/1 短編.yaml",
            serialize_section(&broken).unwrap().into_bytes(),
        )
        .await;

        let mut lease = NovelReadLease::admit_for(&objects, &keys, "repair-test")
            .await
            .unwrap();
        let report = repair_with_access(&objects, &write, &mut lease, &keys, false)
            .await
            .unwrap();
        lease.release().await.unwrap();

        assert_eq!(report.planned.len(), 1);
        assert_eq!(report.planned[0].reason, RepairReason::ResourcePreserved);
        assert!(report.applied);
        assert_eq!(report.planned[0].parked.len(), 1);
        assert!(report.planned[0].parked[0].starts_with("本文/1 短編.yaml -> 本文/cache/"));
        // Timestamped cache names are reported dynamically; inspect the store instead.
        let names = PersistenceService::new(objects.clone())
            .list_novel_object_names(&keys)
            .await
            .unwrap();
        assert!(!names.contains("本文/1 短編.yaml"));
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("本文/cache/") && name.ends_with("/1 短編.yaml"))
        );

        let repaired_toc: TocFile =
            deserialize_toc(&read_object(&objects, &keys, "toc.yaml").await.unwrap()).unwrap();
        let repaired_bytes = read_object(&objects, &keys, "本文/1 自慢の妹.yaml")
            .await
            .unwrap();
        let repaired = deserialize_section(&repaired_bytes).unwrap();
        assert!(section_matches_generation(
            &repaired,
            &repaired_toc.subtitles[0]
        ));
        assert!(repaired.element.body.contains("<img src=\"image.png\">"));
    }

    #[tokio::test]
    async fn repair_prefers_retrievable_images_over_unresolved_markers() {
        let (objects, write, keys) = fixture().await;
        let toc_entry = subtitle("自慢の妹", Some("2026-01-02 00:00:00 +0900"));
        write
            .write_small(
                &keys.toc(),
                serialize_toc(&toc(toc_entry.clone())).unwrap().into_bytes(),
            )
            .await
            .unwrap();
        let unresolved = section(
            &toc_entry,
            "自慢の妹",
            Some("2026-01-02 00:00:00 +0900"),
            "<p>同じ文章</p>\n<p>[pixivimage:123456]</p>",
        );
        let retrievable = section(
            &toc_entry,
            "自慢の妹",
            Some("2026-01-01 00:00:00 +0900"),
            "<p>同じ文章</p>\n<p><img src=\"https://example.test/image.png\"></p>",
        );
        write_object(
            &write,
            &keys,
            "本文/1 短編.yaml",
            serialize_section(&unresolved).unwrap().into_bytes(),
        )
        .await;
        write_object(
            &write,
            &keys,
            "本文/cache/2026.01.01@00.00.00/1 自慢の妹.yaml",
            serialize_section(&retrievable).unwrap().into_bytes(),
        )
        .await;

        let mut lease = NovelReadLease::admit_for(&objects, &keys, "repair-test")
            .await
            .unwrap();
        let report = repair_with_access(&objects, &write, &mut lease, &keys, false)
            .await
            .unwrap();
        lease.release().await.unwrap();

        assert_eq!(report.planned.len(), 1);
        assert_eq!(report.planned[0].reason, RepairReason::ResourcePreserved);
        let repaired_bytes = read_object(&objects, &keys, "本文/1 自慢の妹.yaml")
            .await
            .unwrap();
        let repaired = deserialize_section(&repaired_bytes).unwrap();
        assert!(
            repaired
                .element
                .body
                .contains("<img src=\"https://example.test/image.png\">")
        );
    }

    #[tokio::test]
    async fn repair_does_not_delete_rewritten_canonical() {
        let (objects, write, keys) = fixture().await;
        let toc_entry = subtitle("第一話", Some("2026-01-02 00:00:00 +0900"));
        write
            .write_small(
                &keys.toc(),
                serialize_toc(&toc(toc_entry.clone())).unwrap().into_bytes(),
            )
            .await
            .unwrap();
        let broken = section(
            &toc_entry,
            "別名",
            Some("2026-01-02 00:00:01 +0900"),
            "<p>同じ文章</p>\n<p><br></p>",
        );
        let intact = section(
            &toc_entry,
            "第一話",
            Some("2026-01-01 00:00:00 +0900"),
            "<p>同じ文章</p>\n<p><img src=\"image.png\"></p>",
        );
        write_object(
            &write,
            &keys,
            "本文/1 第一話.yaml",
            serialize_section(&broken).unwrap().into_bytes(),
        )
        .await;
        write_object(
            &write,
            &keys,
            "本文/cache/2026.01.01@00.00.00/1 第一話.yaml",
            serialize_section(&intact).unwrap().into_bytes(),
        )
        .await;

        let mut lease = NovelReadLease::admit_for(&objects, &keys, "repair-test")
            .await
            .unwrap();
        let report = repair_with_access(&objects, &write, &mut lease, &keys, false)
            .await
            .unwrap();
        lease.release().await.unwrap();

        assert_eq!(report.planned.len(), 1);
        assert_eq!(report.planned[0].reason, RepairReason::ResourcePreserved);
        let repaired_bytes = read_object(&objects, &keys, "本文/1 第一話.yaml")
            .await
            .unwrap();
        let repaired = deserialize_section(&repaired_bytes).unwrap();
        assert!(repaired.element.body.contains("<img src=\"image.png\">"));
        let names = PersistenceService::new(objects.clone())
            .list_novel_object_names(&keys)
            .await
            .unwrap();
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("本文/cache/")
                    && name.ends_with(".repair/1 第一話.yaml")),
            "the overwritten corrupt canonical copy must be parked: {names:?}"
        );
    }

    #[tokio::test]
    async fn dry_run_reports_without_mutating() {
        let (objects, write, keys) = fixture().await;
        let toc_entry = subtitle("第一話", Some("2026-01-02 00:00:00 +0900"));
        write
            .write_small(
                &keys.toc(),
                serialize_toc(&toc(toc_entry.clone())).unwrap().into_bytes(),
            )
            .await
            .unwrap();
        let alternate = section(
            &toc_entry,
            "第一話",
            Some("2026-01-01 00:00:00 +0900"),
            "body",
        );
        write_object(
            &write,
            &keys,
            "本文/1 第一話.yaml",
            serialize_section(&alternate).unwrap().into_bytes(),
        )
        .await;

        let mut lease = NovelReadLease::admit_for(&objects, &keys, "repair-test")
            .await
            .unwrap();
        let report = repair_with_access(&objects, &write, &mut lease, &keys, true)
            .await
            .unwrap();
        lease.release().await.unwrap();

        assert_eq!(report.planned.len(), 1);
        assert!(!report.applied);
        let stored_toc: TocFile =
            deserialize_toc(&read_object(&objects, &keys, "toc.yaml").await.unwrap()).unwrap();
        assert_eq!(
            stored_toc.subtitles[0].download_time.as_deref(),
            Some("2026-01-02 00:00:00 +0900")
        );
    }

    #[tokio::test]
    async fn conflicting_content_is_not_guessed() {
        let (objects, write, keys) = fixture().await;
        let toc_entry = subtitle("第一話", Some("2026-01-02 00:00:00 +0900"));
        write
            .write_small(
                &keys.toc(),
                serialize_toc(&toc(toc_entry.clone())).unwrap().into_bytes(),
            )
            .await
            .unwrap();
        for (name, body) in [("本文/1 旧.yaml", "old"), ("本文/1 新.yaml", "new")] {
            let candidate = section(
                &toc_entry,
                name.trim_start_matches("本文/1 ").trim_end_matches(".yaml"),
                Some("2026-01-01 00:00:00 +0900"),
                body,
            );
            write_object(
                &write,
                &keys,
                name,
                serialize_section(&candidate).unwrap().into_bytes(),
            )
            .await;
        }
        let mut lease = NovelReadLease::admit_for(&objects, &keys, "repair-test")
            .await
            .unwrap();
        let report = repair_with_access(&objects, &write, &mut lease, &keys, false)
            .await
            .unwrap();
        lease.release().await.unwrap();
        assert!(report.planned.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert!(report.unresolved[0].reason.contains("自動判定"));
    }
}
