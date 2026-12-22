//! Engine artifact identity for browser EPUB conversion (filled by build.rs).
use narou_rs::application::browser_epub::BrowserEpubEngine;

const MANIFEST_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/epub_engine.json"));

/// Return the browser engine matching this Worker build, or None when the
/// GPL browser artifact was not installed for this build.
pub(crate) fn engine_for_origin(origin: &str) -> Option<BrowserEpubEngine> {
    let manifest: serde_json::Value = serde_json::from_str(MANIFEST_JSON).ok()?;
    let build_id = manifest.get("build_id")?.as_str()?.to_owned();
    if build_id.is_empty() {
        return None;
    }
    let abi_version = u32::try_from(manifest.get("abi_version")?.as_u64()?).ok()?;
    let schema_version = u32::try_from(manifest.get("schema_version")?.as_u64()?).ok()?;
    let files = manifest.get("files")?.as_object()?;
    let loader_sha256 = files
        .get("epub_wasm.js")?
        .get("sha256")?
        .as_str()?
        .to_owned();
    let wasm_sha256 = files
        .get("epub_wasm_bg.wasm")?
        .get("sha256")?
        .as_str()?
        .to_owned();
    let origin = origin.trim_end_matches('/');
    Some(BrowserEpubEngine {
        build_id: build_id.clone(),
        abi_version,
        schema_version,
        manifest_url: format!("{origin}/assets/epub-wasm/manifest.json?v={build_id}"),
        loader_url: format!("{origin}/assets/epub-wasm/epub_wasm.js?v={build_id}"),
        loader_sha256,
        wasm_url: format!("{origin}/assets/epub-wasm/epub_wasm_bg.wasm?v={build_id}"),
        wasm_sha256,
    })
}
