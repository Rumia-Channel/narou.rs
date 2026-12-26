//! Native browser EPUB plan DTO / engine identity / GPL engine asset contract.
//!
//! Lane selection and structured fallbacks are unit-tested inside
//! `src/native/browser_epub_plan.rs` with an in-memory object store and a fake
//! presigner; the Native HTTP routes (auth, CORS, HEAD, 404/400, fresh
//! `convert.browser-epub` toggle, local fallback) are covered by the router
//! tests in `src/web/external.rs`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::Utc;
use narou_rs::application::browser_epub::{
    BROWSER_EPUB_MAX_ILLUSTRATIONS, BROWSER_EPUB_URL_TTL_SECONDS,
};
use narou_rs::db::NovelRecord;
use narou_rs::native::browser_epub_plan::{
    InputResolution, NativePlanRequest, PlanInputResolver, PresignedInputObject, SettingMap,
    artifact_identity_from_manifest, build_plan_response, embedded_artifact_identity,
    embedded_engine_for_origin, engine_for_origin_from_manifest,
};
use narou_rs::platform::mocks::{MemoryNovelRepository, MemoryObjectStore};
use narou_rs::platform::{NovelObjectKeys, ObjectKey, ObjectStore};
use narou_rs::virtual_novel::VirtualNovelMembers;

const MANIFEST: &str = r#"{
    "schema_version": 3,
    "abi_version": 2,
    "build_id": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "files": {
        "epub_wasm.js": {"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "size": 10},
        "epub_wasm_bg.wasm": {"sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "size": 20}
    }
}"#;

const BUILD_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn record() -> NovelRecord {
    NovelRecord {
        id: 1,
        author: "作者".to_string(),
        title: "題名".to_string(),
        file_title: "本題".to_string(),
        toc_url: "https://example.com/1".to_string(),
        sitename: "site".to_string(),
        novel_type: 0,
        end: false,
        last_update: Utc::now(),
        new_arrivals_date: None,
        use_subdirectory: false,
        general_firstup: None,
        novelupdated_at: None,
        general_lastup: None,
        last_mail_date: None,
        tags: Vec::new(),
        ncode: Some("n1aaaaa".to_string()),
        domain: Some("example.com".to_string()),
        general_all_no: Some(1),
        length: Some(10),
        suspend: false,
        is_narou: false,
        last_check_date: None,
        convert_failure: false,
        requires_login: false,
        login_session: None,
        extra_fields: Default::default(),
    }
}

struct FakePresigner {
    store: Arc<MemoryObjectStore>,
    allow_illustrations: bool,
}

impl PlanInputResolver for FakePresigner {
    fn resolve<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl_secs: u64,
    ) -> Pin<Box<dyn Future<Output = narou_rs::error::Result<InputResolution>> + Send + 'a>> {
        Box::pin(async move {
            let name = key.as_ref();
            let is_illustration = name.contains("/挿絵/");
            if is_illustration && !self.allow_illustrations {
                return Ok(InputResolution::Missing);
            }
            let Some(bytes) = self.store.read_small(key).await? else {
                return Ok(InputResolution::Missing);
            };
            let is_text = name.ends_with("/novel.txt");
            let sha256 = if is_text {
                // Deliberately fixed metadata to assert every wire field is
                // carried from the resolver into the DTO (the real presigner
                // reads these from content_objects / transfer_object_refs).
                Some("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".to_string())
            } else {
                None
            };
            Ok(InputResolution::Ready(PresignedInputObject {
                url: format!(
                    "https://s3.example.test/bucket/content/blob.bin?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Expires={ttl_secs}&X-Amz-Signature=fake"
                ),
                size: if is_text { 321 } else { bytes.len() as u64 },
                stored_size: if is_text { 200 } else { bytes.len() as u64 },
                encoding: if is_text {
                    "brotli".to_string()
                } else {
                    "none".to_string()
                },
                crc32: if is_text { Some(0x1234_5678) } else { None },
                sha256,
            }))
        })
    }
}

#[test]
fn engine_urls_and_hashes_are_built_from_the_manifest() {
    let identity = artifact_identity_from_manifest(MANIFEST).expect("manifest identity");
    assert_eq!(identity.build_id, BUILD_ID);
    assert_eq!(identity.abi_version, 2);
    assert_eq!(identity.schema_version, 3);
    let engine =
        engine_for_origin_from_manifest("https://narou.example/", MANIFEST).expect("engine");
    assert_eq!(engine.build_id, BUILD_ID);
    assert_eq!(engine.abi_version, 2);
    assert_eq!(engine.schema_version, 3);
    assert_eq!(
        engine.manifest_url,
        format!("https://narou.example/assets/epub-wasm/manifest.json?v={BUILD_ID}")
    );
    assert_eq!(
        engine.loader_url,
        format!("https://narou.example/assets/epub-wasm/epub_wasm.js?v={BUILD_ID}")
    );
    assert_eq!(
        engine.wasm_url,
        format!("https://narou.example/assets/epub-wasm/epub_wasm_bg.wasm?v={BUILD_ID}")
    );
    assert_eq!(engine.loader_sha256, "aa".repeat(32));
    assert_eq!(engine.wasm_sha256, "bb".repeat(32));

    // Mismatched schema/ABI, malformed digests, or missing files fail closed.
    for broken in [
        MANIFEST.replace("\"abi_version\": 2", "\"abi_version\": 1"),
        MANIFEST.replace("\"schema_version\": 3", "\"schema_version\": 2"),
        MANIFEST.replace("\"build_id\": \"0123", "\"build_id\": \"XYZ"),
        MANIFEST.replace(&"aa".repeat(32), "not-hex"),
        "not json".to_string(),
    ] {
        assert!(
            artifact_identity_from_manifest(&broken).is_none(),
            "{broken}"
        );
        assert!(engine_for_origin_from_manifest("https://narou.example", &broken).is_none());
    }
}

#[test]
fn embedded_engine_matches_the_gpl_lite_build_boundary() {
    let manifest = narou_rs::web::frontend::EPUB_ARTIFACT_MANIFEST;
    if cfg!(feature = "lite") {
        let manifest = manifest.expect("--features lite embeds the GPL EPUB artifacts");
        let identity = embedded_artifact_identity().expect("embedded identity");
        assert_eq!(identity.abi_version, 2);
        assert_eq!(identity.schema_version, 3);
        let engine = embedded_engine_for_origin("https://narou.example")
            .expect("embedded engine for origin");
        assert_eq!(engine.build_id, identity.build_id);
        assert_eq!(engine.loader_sha256, identity.loader_sha256);
        assert_eq!(engine.wasm_sha256, identity.wasm_sha256);
        assert!(
            engine
                .manifest_url
                .contains("/assets/epub-wasm/manifest.json?v=")
        );
        assert_eq!(
            engine_for_origin_from_manifest("https://narou.example", manifest).unwrap(),
            engine
        );
    } else {
        // The standard non-GPL Native build embeds no engine artifact.
        assert!(manifest.is_none());
        assert!(embedded_artifact_identity().is_none());
        assert!(embedded_engine_for_origin("https://narou.example").is_none());
    }
}

#[tokio::test]
async fn cached_plan_serializes_schema_3_wire_shape() {
    let record = record();
    let keys = NovelObjectKeys::new(
        &record.sitename,
        &record.file_title,
        record.use_subdirectory,
    )
    .unwrap();
    let store = Arc::new(MemoryObjectStore::new());
    let novel_txt = "<html><body><p>本文</p><img src=\"挿絵/a.png\"></body></html>";
    store
        .write_small(&keys.converted_text(), novel_txt.as_bytes().to_vec())
        .await
        .unwrap();
    store
        .write_small(&keys.illustration("a.png").unwrap(), vec![1u8, 2, 3, 4])
        .await
        .unwrap();
    let objects: Arc<dyn ObjectStore> = store.clone();
    let assets: Arc<dyn narou_rs::platform::AssetStore> = store.clone();
    let resolver = FakePresigner {
        store: store.clone(),
        allow_illustrations: true,
    };
    let repository = MemoryNovelRepository::from_records(vec![record.clone()]);
    let members = VirtualNovelMembers::default();
    let local = SettingMap::new();
    let mut global = SettingMap::new();
    global.insert(
        "convert.epub-font".to_string(),
        serde_yaml::Value::String("always".to_string()),
    );
    global.insert(
        "line-height".to_string(),
        serde_yaml::Value::String("2.0".to_string()),
    );
    let request = NativePlanRequest {
        objects: &objects,
        assets: &assets,
        resolver: &resolver,
        repository: &repository,
        virtual_members: &members,
        local_map: &local,
        global_map: &global,
    };
    let engine = engine_for_origin_from_manifest("https://narou.example", MANIFEST).unwrap();
    let response = build_plan_response(&request, &record, engine)
        .await
        .unwrap();
    assert!(response.supported, "{response:?}");
    let document = serde_json::to_value(&response).unwrap();

    assert_eq!(document["schema_version"], 3);
    assert_eq!(document["supported"], true);
    assert!(document.get("fallback_reason").is_none());
    let plan = &document["plan"];
    assert_eq!(plan["schema_version"], 3);
    assert_eq!(plan["engine"]["build_id"], BUILD_ID);
    assert_eq!(plan["engine"]["abi_version"], 2);
    assert_eq!(plan["engine"]["schema_version"], 3);
    assert_eq!(
        plan["engine"]["manifest_url"],
        format!("https://narou.example/assets/epub-wasm/manifest.json?v={BUILD_ID}")
    );
    assert_eq!(plan["engine"]["loader_sha256"], "aa".repeat(32));
    assert_eq!(plan["engine"]["wasm_sha256"], "bb".repeat(32));
    assert_eq!(plan["novel"]["id"], 1);
    assert_eq!(plan["novel"]["title"], "題名");
    assert_eq!(plan["novel"]["author"], "作者");
    assert!(plan["novel"]["revision"].as_str().is_some());
    assert!(
        plan["novel"]["filename"]
            .as_str()
            .unwrap()
            .ends_with(".epub")
    );
    assert_eq!(plan["options"]["vertical"], true);
    assert_eq!(plan["options"]["font_always"], true);
    assert_eq!(plan["options"]["line_height"], 2.0);
    assert_eq!(plan["options"]["rotate_image"], serde_json::Value::Null);
    assert!(plan["illustration_index"].is_null());
    assert_eq!(
        plan["stored_illustrations"],
        serde_json::json!(["挿絵/a.png"])
    );
    assert!(plan["cover_image"].is_null());
    assert_eq!(plan["object_prefix"], keys.prefix().as_ref());
    assert_eq!(plan["max_images"], BROWSER_EPUB_MAX_ILLUSTRATIONS);
    assert_eq!(plan["url_ttl_seconds"], BROWSER_EPUB_URL_TTL_SECONDS);
    assert!(plan.get("source").is_none());
    assert!(plan.get("illustration_sources").is_none());

    let inputs = plan["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 2);
    let text = &inputs[0];
    assert_eq!(text["key"], keys.converted_text().as_ref());
    assert_eq!(text["role"], "text");
    assert!(
        text["url"]
            .as_str()
            .unwrap()
            .starts_with("https://s3.example.test/")
    );
    assert!(text["url"].as_str().unwrap().contains("X-Amz-Expires=300"));
    assert_eq!(text["size"], 321);
    assert_eq!(text["stored_size"], 200);
    assert_eq!(text["encoding"], "brotli");
    assert_eq!(text["crc32"], 0x1234_5678u32);
    assert_eq!(text["sha256"], "cc".repeat(32));
    let expires_at = text["expires_at"].as_str().unwrap();
    let expires = chrono::DateTime::parse_from_rfc3339(expires_at).unwrap();
    let delta = expires.signed_duration_since(Utc::now()).num_seconds();
    assert!((250..=300).contains(&delta), "expires_at delta={delta}");
    let illustration = &inputs[1];
    assert_eq!(illustration["role"], "illustration");
    assert_eq!(
        illustration["key"],
        keys.illustration("a.png").unwrap().as_ref()
    );
    assert_eq!(illustration["size"], 4);
    assert_eq!(illustration["stored_size"], 4);
    assert_eq!(illustration["encoding"], "none");
    assert_eq!(illustration["crc32"], 0);
    assert!(illustration["sha256"].is_null());
}

#[tokio::test]
async fn gpl_engine_assets_are_served_with_worker_compatible_headers() {
    use axum::body::to_bytes;
    use axum::extract::Path;
    use axum::http::{StatusCode, header};

    let manifest = narou_rs::web::frontend::EPUB_ARTIFACT_MANIFEST;
    let response =
        narou_rs::web::frontend::asset(Path("epub-wasm/manifest.json".to_string())).await;
    if cfg!(feature = "lite") {
        let manifest = manifest.expect("manifest embedded in lite builds");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.as_ref(), manifest.as_bytes());
        let identity = embedded_artifact_identity().expect("identity");
        assert!(manifest.contains(&identity.build_id));

        for (name, expected_cache, expected_type) in [
            (
                "epub-wasm/epub_wasm.js",
                "public, max-age=31536000, immutable",
                "application/javascript",
            ),
            (
                "epub-wasm/epub_wasm_bg.wasm",
                "public, max-age=31536000, immutable",
                "application/wasm",
            ),
            ("epub-wasm/LICENSE.md", "no-store", "text/markdown"),
            ("epub-wasm/SOURCE.txt", "no-store", "text/plain"),
        ] {
            let response = narou_rs::web::frontend::asset(Path(name.to_string())).await;
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                expected_cache,
                "{name}"
            );
            assert_eq!(
                response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
                "*",
                "{name}"
            );
            assert!(
                response.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with(expected_type),
                "{name}"
            );
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert!(!body.is_empty(), "{name}");
            if name.ends_with("SOURCE.txt") {
                let text = String::from_utf8_lossy(&body);
                assert!(text.contains("GPL-3.0-only"), "{text}");
                assert!(text.contains(&identity.build_id), "{text}");
            }
        }
    } else {
        // Non-GPL builds never embed or serve the GPL engine artifacts.
        assert!(manifest.is_none());
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        for name in [
            "epub-wasm/epub_wasm.js",
            "epub-wasm/epub_wasm_bg.wasm",
            "epub-wasm/LICENSE.md",
            "epub-wasm/SOURCE.txt",
        ] {
            let response = narou_rs::web::frontend::asset(Path(name.to_string())).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{name}");
        }
    }
}
