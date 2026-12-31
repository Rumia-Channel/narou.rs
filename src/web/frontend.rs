use axum::{
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use std::borrow::Cow;
use std::collections::HashMap;

include!(concat!(env!("OUT_DIR"), "/web_asset_versions.rs"));
include!(concat!(env!("OUT_DIR"), "/web_transfer_artifacts.rs"));
include!(concat!(env!("OUT_DIR"), "/web_epub_artifacts.rs"));

/// `/assets/transfer/manifest.json` — the generated WASM artifact manifest.
///
/// `None` when this binary was built without the transfer artifact set
/// (development build before `scripts/build-transfer-wasm.mjs` ran). The
/// capabilities endpoint and the UI report the codec as unavailable from this
/// truth; the raw manifest string is never served in that case either.
pub fn transfer_asset_manifest() -> Option<&'static str> {
    TRANSFER_ARTIFACT_MANIFEST
}

/// Build identity baked into the compiled codec (`codec_info().build_id`).
/// The UI compares this with the manifest `build_id` it fetched; `None` when
/// the artifact set is absent.
pub fn transfer_build_id() -> Option<&'static str> {
    TRANSFER_ARTIFACT_BUILD_ID
}

/// Whether this binary embeds the browser EPUB WASM artifacts.
pub fn browser_epub_engine_available() -> bool {
    EPUB_ARTIFACT_MANIFEST.is_some()
}

/// ABI verified against the content-hashed artifact set at compile time.
pub fn transfer_abi_version() -> Option<u32> {
    TRANSFER_ARTIFACT_ABI_VERSION
}

/// Serves `/assets/transfer/*` — generated WASM/glue/worker artifacts.
///
/// Hashed immutable files are cached for a year; the stable manifest URL is
/// `no-store` so a stale loader can never pair an old manifest with new
/// artifacts. Missing artifacts are a plain 404 (fail closed), never a
/// redirect to any server-side archive endpoint.
fn transfer_artifact_response(name: &str) -> Response {
    if name == "manifest.json" {
        if let Some(manifest) = transfer_asset_manifest() {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                manifest,
            )
                .into_response();
        }
    } else if let Some((content_type, bytes)) = web_transfer_artifact(name) {
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            bytes,
        )
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Not found",
    )
        .into_response()
}

/// Serves `/assets/epub-wasm/*` for GPL Native builds. The generated GPL
/// engine and its license/source notice travel inside the binary; standard
/// builds embed nothing here and return 404. The public artifacts are fetched
/// cross-origin by Dantalian/browser workers, so every successful response
/// carries `Access-Control-Allow-Origin: *` and omits credentials.
fn epub_artifact_response(name: &str) -> Response {
    if name == "manifest.json" {
        if let Some(manifest) = EPUB_ARTIFACT_MANIFEST {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                    (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
                ],
                manifest,
            )
                .into_response();
        }
    } else if let Some((content_type, bytes)) = web_epub_artifact(name) {
        let cache = if name.ends_with(".js") || name.ends_with(".wasm") {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        };
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, cache),
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            ],
            bytes,
        )
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Not found",
    )
        .into_response()
}

fn render_page(source: &'static str) -> Html<String> {
    Html(inject_build_info(&apply_asset_versions(source)))
}

fn inject_build_info(source: &str) -> String {
    let main_js_version = asset_version("js/main.js").unwrap_or("unknown");
    let build_script = format!(
        r#"<script>
window.__NAROU_RS_WEBUI_BUILD__ = Object.freeze({{
  appVersion: "{app_version}",
  mainJsVersion: "{main_js_version}"
}});
console.info("[narou_rs webui build]", window.__NAROU_RS_WEBUI_BUILD__);
</script>"#,
        app_version = crate::version::VERSION,
        main_js_version = main_js_version,
    );
    if source.contains("<head>") {
        source.replacen("<head>", &format!("<head>\n    {build_script}"), 1)
    } else {
        format!("{build_script}{source}")
    }
}

fn apply_asset_versions(source: &'static str) -> String {
    let mut rendered = source.to_string();
    for path in ASSET_PATHS {
        let Some(version) = asset_version(path) else {
            continue;
        };
        let asset_path = format!("/assets/{path}");
        let versioned_path = format!("{asset_path}?v={version}");
        rendered = rendered.replace(&asset_path, &versioned_path);
    }
    rendered
}

fn apply_js_module_versions(module_path: &str, source: &'static str) -> String {
    let mut rendered = source.to_string();
    for path in ASSET_PATHS {
        if !path.ends_with(".js") {
            continue;
        }
        let Some(version) = asset_version(path) else {
            continue;
        };
        let specifier = relative_module_specifier(module_path, path);
        let versioned = format!("{specifier}?v={version}");
        rendered = rendered
            .replace(
                &format!("from '{specifier}'"),
                &format!("from '{versioned}'"),
            )
            .replace(
                &format!("from \"{specifier}\""),
                &format!("from \"{versioned}\""),
            )
            .replace(
                &format!("import('{specifier}')"),
                &format!("import('{versioned}')"),
            )
            .replace(
                &format!("import(\"{specifier}\")"),
                &format!("import(\"{versioned}\")"),
            )
            .replace(
                &format!("import '{specifier}'"),
                &format!("import '{versioned}'"),
            )
            .replace(
                &format!("import \"{specifier}\""),
                &format!("import \"{versioned}\""),
            );
    }
    rendered
}

fn relative_module_specifier(from_asset_path: &str, to_asset_path: &str) -> String {
    let mut from_parts: Vec<&str> = from_asset_path.split('/').collect();
    from_parts.pop();
    let to_parts: Vec<&str> = to_asset_path.split('/').collect();

    let mut common = 0usize;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }

    let mut rel_parts = vec![".."; from_parts.len() - common];
    rel_parts.extend(to_parts[common..].iter().copied());

    if rel_parts.first() == Some(&"..") {
        rel_parts.join("/")
    } else {
        format!("./{}", rel_parts.join("/"))
    }
}

/// `/` — 起動 URL の `?narou_ui_token=<token>` を検証し、HttpOnly Cookie に
/// 変換してからトークン無しの URL へリダイレクトする (loopback UI 認証)。
///
/// Cookie 化に成功すると、以後の API/WebSocket/ダウンロードはブラウザが
/// 自動で送る Cookie で認証される。トークンを URL に残さないため、
/// アドレスバーや履歴に秘密が残らない。
///
/// チケットは使う origin (Host) ごとに 1 回だけ使える。reverse proxy 経由の
/// 公開ホストと直接アクセスの両方から開く構成でも、チケットを取り直さずに
/// それぞれの origin で Cookie を作れる。
fn host_of(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}
pub async fn index(
    State(state): State<super::AppState>,
    Query(params): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> Response {
    if state.local_ui_auth_required()
        && let Some(token) = params.get(super::UI_AUTH_QUERY_PARAM)
        && super::consume_ui_bootstrap_ticket(&state, token, host_of(&headers))
    {
        let cookie = format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000",
            super::UI_AUTH_COOKIE,
            state.ui_token
        );
        let mut response = Redirect::to("/").into_response();
        if let Ok(value) = header::HeaderValue::from_str(&cookie) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
        return response;
    }
    render_page(include_str!("assets/index.html")).into_response()
}

pub async fn settings_page() -> Html<String> {
    render_page(include_str!("assets/settings.html"))
}

pub async fn help_page() -> Html<String> {
    render_page(include_str!("assets/help.html"))
}

pub async fn about_page() -> Html<String> {
    render_page(include_str!("assets/about.html"))
}

pub async fn bookmarklet_page() -> Html<String> {
    render_page(include_str!("assets/bookmarklet.html"))
}

pub async fn novel_setting_page(Path(_id): Path<i64>) -> Html<String> {
    render_page(include_str!("assets/novel_setting.html"))
}

pub async fn rebooting_page() -> Html<String> {
    render_page(include_str!("assets/rebooting.html"))
}

pub async fn notepad_page() -> Html<String> {
    render_page(include_str!("assets/notepad.html"))
}

pub async fn author_comments_page(Path(_id): Path<i64>) -> Html<String> {
    render_page(include_str!("assets/author_comments.html"))
}

pub async fn dnd_window_page() -> Html<String> {
    render_page(include_str!("assets/dnd_window.html"))
}

pub async fn edit_menu_page() -> Html<String> {
    render_page(include_str!("assets/edit_menu.html"))
}

pub async fn asset(Path(path): Path<String>) -> Response {
    // Generated transfer WASM artifacts are dynamic per build, so they live
    // outside the static table below (exact-name lookup only).
    if let Some(name) = path.strip_prefix("transfer/") {
        return transfer_artifact_response(name);
    }
    if let Some(name) = path.strip_prefix("epub-wasm/") {
        return epub_artifact_response(name);
    }
    // WEB UI assets are embedded at compile time, so this routing table must stay
    // aligned with the files under src/web/assets/.
    let (content_type, body): (&'static str, Cow<'static, [u8]>) = match path.as_str() {
        "css/theme.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(apply_asset_versions(include_str!("assets/css/theme.css")).into_bytes()),
        ),
        "css/base.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(apply_asset_versions(include_str!("assets/css/base.css")).into_bytes()),
        ),
        "css/layout.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(apply_asset_versions(include_str!("assets/css/layout.css")).into_bytes()),
        ),
        "css/components.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(
                apply_asset_versions(include_str!("assets/css/components.css")).into_bytes(),
            ),
        ),
        "css/responsive.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(apply_asset_versions(include_str!("assets/css/responsive.css")).into_bytes()),
        ),
        "css/settings.css" => (
            "text/css; charset=utf-8",
            Cow::Owned(apply_asset_versions(include_str!("assets/css/settings.css")).into_bytes()),
        ),
        "js/main.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/main.js", include_str!("assets/js/main.js"))
                    .into_bytes(),
            ),
        ),
        "js/authors.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(apply_js_module_versions("js/authors.js", include_str!("assets/js/authors.js")).into_bytes()),
        ),
        "js/core/state.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/core/state.js", include_str!("assets/js/core/state.js"))
                    .into_bytes(),
            ),
        ),
        "js/core/http.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/core/http.js", include_str!("assets/js/core/http.js"))
                    .into_bytes(),
            ),
        ),
        "js/core/console_html.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions(
                    "js/core/console_html.js",
                    include_str!("assets/js/core/console_html.js"),
                )
                .into_bytes(),
            ),
        ),
        "js/core/console_history.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions(
                    "js/core/console_history.js",
                    include_str!("assets/js/core/console_history.js"),
                )
                .into_bytes(),
            ),
        ),
        "js/core/websocket.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions(
                    "js/core/websocket.js",
                    include_str!("assets/js/core/websocket.js"),
                )
                .into_bytes(),
            ),
        ),
        "js/core/notepad.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/core/notepad.js", include_str!("assets/js/core/notepad.js"))
                    .into_bytes(),
            ),
        ),
        "js/core/sort_state.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/core/sort_state.js", include_str!("assets/js/core/sort_state.js"))
                    .into_bytes(),
            ),
        ),
        "js/core/capabilities.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/core/capabilities.js", include_str!("assets/js/core/capabilities.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/i18n.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/i18n.js", include_str!("assets/js/ui/i18n.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/render.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/render.js", include_str!("assets/js/ui/render.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/console_size.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/console_size.js", include_str!("assets/js/ui/console_size.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/actions.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/actions.js", include_str!("assets/js/ui/actions.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/transfer.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/transfer.js", include_str!("assets/js/ui/transfer.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/transfer-worker.js" => (
            "application/javascript; charset=utf-8",
            Cow::Borrowed(include_bytes!("assets/js/ui/transfer-worker.js")),
        ),
        "js/ui/transfer-download-sw.js" => (
            "application/javascript; charset=utf-8",
            Cow::Borrowed(include_bytes!("assets/js/ui/transfer-download-sw.js")),
        ),
        "js/ui/dialog.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/dialog.js", include_str!("assets/js/ui/dialog.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/dropdown.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/dropdown.js", include_str!("assets/js/ui/dropdown.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/shortcuts.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/ui/shortcuts.js", include_str!("assets/js/ui/shortcuts.js"))
                    .into_bytes(),
            ),
        ),
        "js/ui/context_menu.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions(
                    "js/ui/context_menu.js",
                    include_str!("assets/js/ui/context_menu.js"),
                )
                .into_bytes(),
            ),
        ),
        "js/ui/feature_tour.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions(
                    "js/ui/feature_tour.js",
                    include_str!("assets/js/ui/feature_tour.js"),
                )
                .into_bytes(),
            ),
        ),
        "js/settings.js" => (
            "application/javascript; charset=utf-8",
            Cow::Owned(
                apply_js_module_versions("js/settings.js", include_str!("assets/js/settings.js"))
                    .into_bytes(),
            ),
        ),
        "fonts/Material_Symbols/MaterialSymbolsOutlined-VariableFont_FILL,GRAD,opsz,wght.woff2" => (
            "font/woff2",
            Cow::Borrowed(include_bytes!(
                "assets/fonts/Material_Symbols/MaterialSymbolsOutlined-VariableFont_FILL,GRAD,opsz,wght.woff2"
            )
            .as_slice()),
        ),
        "fonts/FORMUDPGothic/FORMUDPGothic-Regular.woff2" => (
            "font/woff2",
            Cow::Borrowed(
                include_bytes!("assets/fonts/FORMUDPGothic/FORMUDPGothic-Regular.woff2").as_slice(),
            ),
        ),
        "fonts/FORMUDPGothic/FORMUDPGothic-Bold.woff2" => (
            "font/woff2",
            Cow::Borrowed(
                include_bytes!("assets/fonts/FORMUDPGothic/FORMUDPGothic-Bold.woff2").as_slice(),
            ),
        ),
        _ => {
            return (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "Not found",
            )
                .into_response();
        }
    };

    (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        ASSET_PATHS, apply_asset_versions, apply_js_module_versions, asset_version,
        inject_build_info,
    };
    use axum::{
        extract::Path,
        http::{StatusCode, header},
    };

    #[test]
    fn apply_asset_versions_appends_query_hashes_to_known_assets() {
        let html = r#"<script src="/assets/js/main.js"></script><link rel="stylesheet" href="/assets/css/base.css">"#;
        let rendered = apply_asset_versions(html);
        assert!(rendered.contains("/assets/js/main.js?v="));
        assert!(rendered.contains("/assets/css/base.css?v="));
    }

    #[test]
    fn inject_build_info_adds_bootstrap_console_log_to_head() {
        let rendered = inject_build_info("<html><head></head><body></body></html>");
        assert!(rendered.contains("window.__NAROU_RS_WEBUI_BUILD__"));
        assert!(rendered.contains(crate::version::VERSION));
        assert!(rendered.contains("console.info(\"[narou_rs webui build]\""));
    }

    #[test]
    fn asset_versions_use_url_safe_base64_without_padding() {
        let version = asset_version("js/main.js").unwrap();
        assert!(!version.contains('='));
        assert!(
            version
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        );
    }

    #[test]
    fn js_module_versions_append_query_hashes_to_static_and_dynamic_imports() {
        let actions_version = asset_version("js/ui/actions.js").unwrap();
        let rendered_main =
            apply_js_module_versions("js/main.js", include_str!("assets/js/main.js"));
        assert!(rendered_main.contains(&format!("from './ui/actions.js?v={actions_version}'")));

        let rendered_render =
            apply_js_module_versions("js/ui/render.js", include_str!("assets/js/ui/render.js"));
        assert!(rendered_render.contains(&format!("import('./actions.js?v={actions_version}')")));
    }

    #[test]
    fn css_asset_versions_append_query_hashes_to_font_urls() {
        let font_version = asset_version("fonts/FORMUDPGothic/FORMUDPGothic-Regular.woff2").unwrap();
        let rendered = apply_asset_versions(include_str!("assets/css/base.css"));
        assert!(rendered.contains(&format!(
            "/assets/fonts/FORMUDPGothic/FORMUDPGothic-Regular.woff2?v={font_version}"
        )));
    }

    #[tokio::test]
    async fn font_asset_is_served() {
        let response = super::asset(Path(
            "fonts/Material_Symbols/MaterialSymbolsOutlined-VariableFont_FILL,GRAD,opsz,wght.woff2"
                .to_string(),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
    }

    #[tokio::test]
    async fn all_versioned_assets_are_served() {
        for path in ASSET_PATHS {
            if path.ends_with(".html") {
                continue;
            }
            let response = super::asset(Path((*path).to_string())).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    #[test]
    fn transfer_manifest_matches_embedded_artifact_table() {
        let Some(manifest) = super::transfer_asset_manifest() else {
            // Development builds without generated artifacts embed nothing and
            // must report that absence consistently.
            assert!(super::transfer_build_id().is_none());
            assert!(super::web_transfer_artifact("manifest.json").is_none());
            return;
        };
        let json: serde_json::Value = serde_json::from_str(manifest).unwrap();
        assert_eq!(json["protocol_version"].as_i64(), Some(2));
        assert!(json["abi_version"].is_i64());
        let files = json["files"].as_object().expect("files map");
        assert!(!files.is_empty());
        for field in ["worker_url", "glue_url", "wasm_url"] {
            let url = json[field].as_str().expect(field);
            let name = url
                .strip_prefix("/assets/transfer/")
                .expect("artifact URL prefix");
            assert!(files.contains_key(name), "{field} target {name}");
            assert!(
                super::web_transfer_artifact(name).is_some(),
                "embedded artifact {name}"
            );
        }
    }

    #[test]
    fn epub_manifest_matches_embedded_artifact_table() {
        let Some(manifest) = super::EPUB_ARTIFACT_MANIFEST else {
            // Standard (non-GPL) builds must not embed the GPL browser engine.
            assert!(super::EPUB_ARTIFACT_BUILD_ID.is_none());
            assert!(super::EPUB_ARTIFACT_SCHEMA_VERSION.is_none());
            assert!(super::EPUB_ARTIFACT_ABI_VERSION.is_none());
            assert!(super::web_epub_artifact("epub_wasm.js").is_none());
            assert!(super::web_epub_artifact("epub_wasm_bg.wasm").is_none());
            return;
        };
        let json: serde_json::Value = serde_json::from_str(manifest).unwrap();
        assert_eq!(json["schema_version"].as_u64(), Some(3));
        assert_eq!(json["abi_version"].as_u64(), Some(2));
        assert_eq!(json["build_id"].as_str(), super::EPUB_ARTIFACT_BUILD_ID);
        assert_eq!(super::EPUB_ARTIFACT_SCHEMA_VERSION, Some(3));
        assert_eq!(super::EPUB_ARTIFACT_ABI_VERSION, Some(2));
        let files = json["files"].as_object().expect("files map");
        assert!(files.contains_key("epub_wasm.js"));
        assert!(files.contains_key("epub_wasm_bg.wasm"));
        for name in files.keys() {
            assert!(super::web_epub_artifact(name).is_some(), "embedded artifact {name}");
        }
        assert!(super::web_epub_artifact("LICENSE.md").is_some());
        assert!(super::web_epub_artifact("SOURCE.txt").is_some());
    }

    #[tokio::test]
    async fn epub_manifest_route_agrees_with_helper() {
        let response = super::asset(Path("epub-wasm/manifest.json".to_string())).await;
        assert_eq!(
            response.status() == StatusCode::OK,
            super::EPUB_ARTIFACT_MANIFEST.is_some()
        );
        if response.status() == StatusCode::OK {
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/json; charset=utf-8"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        }
    }

    #[tokio::test]
    async fn epub_artifact_lookup_is_exact() {
        for path in ["epub-wasm/", "epub-wasm/../secret", "epub-wasm/nonexistent.js"] {
            let response = super::asset(Path(path.to_string())).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn epub_wasm_artifact_is_served_with_wasm_mime_and_cors() {
        let Some(manifest) = super::EPUB_ARTIFACT_MANIFEST else {
            let response = super::asset(Path("epub-wasm/epub_wasm_bg.wasm".to_string())).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            return;
        };
        let json: serde_json::Value = serde_json::from_str(manifest).unwrap();
        let build_id = json["build_id"].as_str().unwrap();
        let response = super::asset(Path("epub-wasm/epub_wasm_bg.wasm".to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/wasm");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let loader = super::asset(Path("epub-wasm/epub_wasm.js".to_string())).await;
        assert_eq!(loader.status(), StatusCode::OK);
        assert!(loader.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("application/javascript"));
        assert_eq!(loader.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let source = super::asset(Path("epub-wasm/SOURCE.txt".to_string())).await;
        assert_eq!(source.status(), StatusCode::OK);
        assert!(source.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN] == "*");
        let _ = build_id;
    }

    #[tokio::test]
    async fn transfer_manifest_route_agrees_with_helper() {
        let response = super::asset(Path("transfer/manifest.json".to_string())).await;
        assert_eq!(
            response.status() == StatusCode::OK,
            super::transfer_asset_manifest().is_some()
        );
        if response.status() == StatusCode::OK {
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/json; charset=utf-8"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }

    #[tokio::test]
    async fn transfer_artifact_lookup_is_exact() {
        for path in ["transfer/", "transfer/../secret", "transfer/nonexistent.js"] {
            let response = super::asset(Path(path.to_string())).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn transfer_wasm_artifact_is_served_with_wasm_mime() {
        let Some(manifest) = super::transfer_asset_manifest() else {
            return;
        };
        let json: serde_json::Value = serde_json::from_str(manifest).unwrap();
        let url = json["wasm_url"].as_str().unwrap();
        let path = url.strip_prefix("/assets/").unwrap();
        let response = super::asset(Path(path.to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/wasm");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
    }
}