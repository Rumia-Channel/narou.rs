//! Wire contract for browser-side EPUB assembly (`AozoraEpub3_Lite` wasm).
//!
//! The server resolves all mutable state (record, settings, illustration
//! presence, logical-to-physical storage references, cheap signed URLs) into
//! one immutable plan. The browser engine receives only this plan and fetches
//! the listed S3 objects directly. Keep DTO changes additive and bump
//! `BROWSER_EPUB_SCHEMA_VERSION` / `BROWSER_EPUB_ABI_VERSION` together with the
//! wasm artifact when an older client can no longer consume a plan.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Version of the JSON plan below. Mirrored by the wasm artifact.
/// v2 adds `source` (render from raw TOC/sections instead of a cached
/// converted_text) and `illustration_sources` (virtual-book aliases).
/// v3 adds metadata-only virtual plans: `virtual_members` carry per-member
/// identity/illustration indexes and wasm allocates aliases dynamically.
pub const BROWSER_EPUB_SCHEMA_VERSION: u32 = 3;
/// Version of the wasm call ABI (`convert_epub` callbacks).
pub const BROWSER_EPUB_ABI_VERSION: u32 = 2;
/// Lifetime of presigned input GET URLs returned in a plan. Short enough that
/// a leaked URL is not a durable read grant; clients can re-request the plan
/// (immutable input blobs make repeated resolution safe when the novel and
/// conversion inputs have not changed).
pub const BROWSER_EPUB_URL_TTL_SECONDS: u64 = 300;
/// Matches the Worker's EPUB illustration cap (`MAX_IMAGES`).
pub const BROWSER_EPUB_MAX_ILLUSTRATIONS: usize = 512;

/// Response envelope for `GET .../novels/{id}/browser-epub/plan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubPlanResponse {
    pub schema_version: u32,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<BrowserEpubPlan>,
}

impl BrowserEpubPlanResponse {
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self {
            schema_version: BROWSER_EPUB_SCHEMA_VERSION,
            supported: false,
            fallback_reason: Some(reason.into()),
            plan: None,
        }
    }

    pub fn supported(plan: BrowserEpubPlan) -> Self {
        Self {
            schema_version: BROWSER_EPUB_SCHEMA_VERSION,
            supported: true,
            fallback_reason: None,
            plan: Some(plan),
        }
    }
}

/// Complete, self-consistent input plan for one EPUB conversion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubPlan {
    pub schema_version: u32,
    pub engine: BrowserEpubEngine,
    pub novel: BrowserEpubNovel,
    pub options: BrowserEpubOptions,
    /// Transparent JSON form of `IllustrationIndex` (legacy flat YAML map), or
    /// null when the novel has no index. The engine deserializes it with the
    /// same core type used by the server.
    #[serde(default)]
    pub illustration_index: Option<serde_json::Value>,
    /// Illustration names seeded into `StreamingPreparation::set_image_names`,
    /// in the same order the Worker's stored illustration collection produces.
    #[serde(default)]
    pub stored_illustrations: Vec<String>,
    /// Explicit cover file name (`cover.jpg` / `cover.png` / `cover.jpeg`).
    #[serde(default)]
    pub cover_image: Option<String>,
    /// Logical object prefix (`NovelObjectKeys::prefix`) used to derive image
    /// keys exactly like the Worker path.
    pub object_prefix: String,
    /// All fetchable inputs (converted text and stored illustrations/cover).
    pub inputs: Vec<BrowserEpubInput>,
    pub max_images: usize,
    pub url_ttl_seconds: u64,
    /// When present, the engine renders the converted text from raw TOC and
    /// section inputs before assembling the EPUB (uncached text, custom EPUB
    /// order, virtual novels). When absent, the cached `converted_text` input
    /// is used directly (schema v1 compatible path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<BrowserEpubRenderSource>,
    /// Virtual-book illustration reference aliases (for example
    /// `挿絵/v12-0.png`) mapped to the original member logical object key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub illustration_sources: BTreeMap<String, String>,
}

/// Raw source snapshot for browser-side text rendering. `record`, `settings`
/// and `toc` are JSON forms of the core Rust structs (`NovelRecord`,
/// `converter::settings::NovelSettings`, `downloader::types::TocFile`); they
/// stay JSON here so the DTO module also compiles in transfer-only builds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubRenderSource {
    pub record: serde_json::Value,
    pub settings: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converter_yaml: Option<String>,
    pub toc: serde_json::Value,
    pub sections: Vec<BrowserEpubSectionInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub virtual_members: Vec<BrowserEpubVirtualMember>,
}

/// One raw section YAML input in final output order. The section body is
/// fetched through `plan.inputs[input_key]` and parsed by the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubSectionInput {
    pub input_key: String,
    /// Custom EPUB order for normal novels: set chapter/subchapter from the
    /// final TOC subtitle, exactly like `stream_reordered_snapshot`.
    #[serde(default)]
    pub override_headings: bool,
    /// Virtual-book localization: synthetic index/chapter/href and image
    /// aliases from `virtual_members[member_index]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_transform: Option<BrowserEpubVirtualTransform>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubVirtualTransform {
    pub member_index: usize,
    pub index: String,
    pub href: String,
    pub chapter: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubVirtualMember {
    pub id: i64,
    /// Reference string in this member's sections (source URL, relative name,
    /// mitemin id, etc.) -> book-local alias (e.g. `挿絵/v3-0.png`).
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// Schema 3 metadata-only plan: wasm resolves each member's references
    /// through `image_key` and assigns first-appearance aliases itself, so the
    /// server never has to read every section body to build the plan.
    #[serde(default)]
    pub dynamic_aliases: bool,
    #[serde(default)]
    pub sitename: String,
    #[serde(default)]
    pub file_title: String,
    #[serde(default)]
    pub use_subdirectory: bool,
    /// Member illustration index in transparent JSON form, used only when
    /// `dynamic_aliases` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub illustration_index: Option<serde_json::Value>,
}

/// Artifact and protocol identity served by narou.rs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubEngine {
    pub build_id: String,
    pub abi_version: u32,
    pub schema_version: u32,
    pub manifest_url: String,
    /// wasm-bindgen ES module loader. Clients either host this script on their
    /// own origin or allow the narou.rs origin in their worker CSP.
    pub loader_url: String,
    pub loader_sha256: String,
    /// Raw WebAssembly binary fetched/verified by the client.
    pub wasm_url: String,
    pub wasm_sha256: String,
}

/// Server-observed novel snapshot used for cache and stale-plan checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubNovel {
    pub id: i64,
    /// `NovelRecord.last_update` serialized as RFC3339.
    pub revision: String,
    pub title: String,
    pub author: String,
    /// Suggested download filename (including `.epub`).
    pub filename: String,
}

/// Conversion options resolved server-side. No raw YAML maps or filesystem
/// paths cross the boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubOptions {
    pub title: String,
    pub author: String,
    pub vertical: bool,
    pub cover_from_first_image: bool,
    pub font_always: bool,
    pub line_height: f64,
    /// `null` = follow embedded INI; otherwise `off`, `cw90`, `ccw90`.
    #[serde(default)]
    pub rotate_image: Option<String>,
    #[serde(default)]
    pub image_compress: Option<BrowserImageCompressOptions>,
}

/// Mirrors `converter::image_compress::ImageCompressOptions` (serde DTO).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserImageCompressOptions {
    #[serde(default)]
    pub compress: Option<bool>,
    #[serde(default)]
    pub jpeg_quality: Option<u32>,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
}

/// One presigned input object. `key` is the logical `ObjectKey`; for
/// illustrations it is derived through `NovelObjectKeys` / `illustration_key`
/// and the real storage backend (pool dedup, content encoding, transfer
/// override) has already been resolved into the URL and decoder fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserEpubInput {
    pub key: String,
    pub role: String,
    pub url: String,
    /// Decoded/logical byte length (text) or raw byte length (illustrations).
    pub size: u64,
    /// Object-storage blob length before decoding.
    pub stored_size: u64,
    /// `none` | `brotli` | `deflate`.
    pub encoding: String,
    pub crc32: u32,
    /// Lowercase SHA-256 of the decoded/logical bytes when the server knows it
    /// (always for converted text and transfer references; optional for
    /// ordinary illustrations).
    #[serde(default)]
    pub sha256: Option<String>,
    /// RFC3339 expiry of `url`.
    pub expires_at: String,
}

/// Fallback reason used for every API only when the server cannot offer
/// browser conversion (for example a Native server without remote S3).
pub const FALLBACK_UNSUPPORTED_PLATFORM: &str = "unsupported_platform";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_response_is_versioned_and_has_no_plan() {
        let response = BrowserEpubPlanResponse::unsupported("not_cached");
        assert_eq!(response.schema_version, BROWSER_EPUB_SCHEMA_VERSION);
        assert!(!response.supported);
        assert!(response.plan.is_none());
        assert_eq!(response.fallback_reason.as_deref(), Some("not_cached"));
    }
}
