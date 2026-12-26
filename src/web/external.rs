//! 外部公開 API (読み取り専用) の HTTP 層。
//!
//! `/api/v1` の下に、外部連携向けの読み取り専用 API を置く。返り値は
//! JSON / JSON Lines / XML から選べる (`format` パラメータ)。
//!
//! 認証は Bearer トークン。トークンは `Authorization: Bearer <token>` または
//! `x-narou-api-token` ヘッダで送る。トークンの作成・確認・削除は
//! `narou api token` と設定ページの「外部API」タブから行える。
//!
//! `external-api.require-token` が false のときは認証しない (Cloudflare
//! Zero Trust の内側で使う場合など)。

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::application::external_api::{
    parse_format, render, ExternalListRequest, OutputFormat, RenderOptions,
};
use crate::application::job_status::ExternalJobService;
use crate::application::mcp::McpServer;
use crate::platform::NovelId;
use crate::web::AppState;

/// Serialize a browser EPUB plan response with `Cache-Control: no-store`.
/// Presigned URLs are short-lived read grants and must never be cached.
fn browser_epub_plan_response(
    plan: crate::application::browser_epub::BrowserEpubPlanResponse,
) -> Response {
    let mut response = Json(plan).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().expect("static header value"));
    response
}

/// 外部 API のパス前缀。
pub const API_PREFIX: &str = "/api/v1";

/// Bearer 認証を必須にするかどうかの設定。
pub use crate::application::external_api::REQUIRE_TOKEN_SETTING;

/// トークンを送る別のヘッダ名。
pub const TOKEN_HEADER: &str = "x-narou-api-token";

/// 一覧のエンドポイント。
pub async fn api_novels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<Vec<(String, String)>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    // Vec のペアで受けるのは、繰り返しの `tag` / `not_tag` を AND 条件として
    // 残すため (HashMap では重複キーが潰れる)。
    let request = match ExternalListRequest::from_pairs(&params) {
        Ok(request) => request,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, "bad_request", error.message()),
    };
    let hidden = crate::native::hidden::load().unwrap_or_default();
    let mut reads = state.services.content.read_scope("external-list");
    let result = state.services.external_api.list(&mut reads, &request, Some(hidden)).await;
    let response = match result {
        Ok(list) => {
            let document = list.to_json();
            respond(
                request.format,
                &document,
                "novels",
                &[("data", "novel"), ("tags", "tag"), ("members", "member")],
                "novel",
                document.get("data").and_then(Value::as_array).map(Vec::as_slice),
            )
        }
        Err(error) => application_error(error),
    };
    super::novels::leased_response(response, reads)
}

/// 作品 1 件の情報。
pub async fn api_novel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let format = match format_of(&params) {
        Ok(format) => format,
        Err(error) => return application_error(error),
    };
    let mut reads = state.services.content.read_scope("external-novel");
    let result = state.services.external_api.novel(&mut reads, id).await;
    let response = match result {
        Ok(novel) => {
            let document = serde_json::to_value(&novel).unwrap_or(Value::Null);
            respond(
                format,
                &document,
                "novel",
                &[("tags", "tag"), ("members", "member")],
                "novel",
                None,
            )
        }
        Err(error) => application_error(error),
    };
    super::novels::leased_response(response, reads)
}

/// 作品 1 件の目次。
pub async fn api_novel_toc(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let format = match format_of(&params) {
        Ok(format) => format,
        Err(error) => return application_error(error),
    };
    let mut reads = state.services.content.read_scope("external-toc");
    let result = state.services.external_api.toc(&mut reads, id).await;
    let response = match result {
        Ok(toc) => {
            let document = serde_json::to_value(&toc).unwrap_or(Value::Null);
            respond(
                format,
                &document,
                "toc",
                &[("sections", "section"), ("members", "member")],
                "section",
                None,
            )
        }
        Err(error) => application_error(error),
    };
    super::novels::leased_response(response, reads)
}

/// 作品 1 件の全話の本文。
pub async fn api_novel_sections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let format = match format_of(&params) {
        Ok(format) => format,
        Err(error) => return application_error(error),
    };
    // 目次は所有者ごとに 1 回だけ読む (話ごとに目次を読み直さない)。
    let mut reads = state.services.content.read_scope("external-sections");
    let result = state.services.external_api.sections(&mut reads, id).await;
    let sections = match result {
        Ok(sections) => sections,
        Err(error) => return super::novels::leased_response(application_error(error), reads),
    };
    let document = serde_json::to_value(&sections).unwrap_or(Value::Null);
    super::novels::leased_response(respond(
        format,
        &document,
        "sections",
        &[("sections", "section")],
        "section",
        document.get("sections").and_then(Value::as_array).map(Vec::as_slice),
    ), reads)
}

/// 作品 1 件の 1 話の本文。
pub async fn api_novel_section(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let format = match format_of(&params) {
        Ok(format) => format,
        Err(error) => return application_error(error),
    };
    let mut reads = state.services.content.read_scope("external-section");
    let result = state.services.external_api.section(&mut reads, id, &key).await;
    let response = match result {
        Ok(section) => {
            let document = serde_json::to_value(&section).unwrap_or(Value::Null);
            respond(format, &document, "section", &[], "section", None)
        }
        Err(error) => application_error(error),
    };
    super::novels::leased_response(response, reads)
}

/// 作品 1 件の EPUB。
///
/// 保存済みの EPUB があればそれを、無ければその場で生成する (lite ビルド)。
pub async fn api_novel_epub(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let mut reads = state.services.content.read_scope("external-epub");
    let record = match state.services.content.read_record(&mut reads, NovelId(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            let _ = reads.release_all().await;
            return error_response(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("作品が見つかりません: {id}"),
            );
        }
        Err(error) => { let _ = reads.release_all().await; return application_error(error); }
    };
    let novel_dir = match crate::db::with_database(|db| {
        crate::web::safe_existing_novel_dir(db.archive_root(), &record).map_err(crate::error::NarouError::Database)
    }) {
        Ok(novel_dir) => novel_dir,
        Err(error) => {
            let _ = reads.release_all().await;
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                &error.to_string(),
            );
        }
    };
    let response = match crate::web::novels::serve_epub(&state, &mut reads, id, &record, &novel_dir).await {
        Ok(response) => response,
        Err((status, message)) => error_response(status, super::novels::epub_error_code(status, &message), &message),
    };
    super::novels::leased_response(response, reads)
}

/// 作品 1 件のブラウザ EPUB 変換プラン。
///
/// 認証は他の外部 API と同じ Bearer。Native は S3 コンテンツバックエンドの
/// 作品のみ実プラン (schema 3) を返す。ローカル保存では `unsupported_platform`、
/// 非 GPL ビルドでは `engine_unavailable`、`convert.browser-epub=false` では
/// `browser_epub_disabled` の構造化フォールバックを 200 で返す。
/// 存在しない作品は 404、不正な ID は 400。
pub async fn api_novel_browser_epub_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(id) = parse_id(&id) else {
        return invalid_id(&id);
    };
    let origin = super::public_request_origin(&headers, &state);
    match crate::native::browser_epub_plan::plan_response_for_web(&state, id, &origin).await {
        Ok(plan) => browser_epub_plan_response(plan),
        Err(error) => application_error(error),
    }
}

/// タグの一覧。
pub async fn api_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let format = match format_of(&params) {
        Ok(format) => format,
        Err(error) => return application_error(error),
    };
    let mut reads = state.services.content.read_scope("external-tags");
    let result = state.services.external_api.tags(&mut reads).await;
    let response = match result {
        Ok(tags) => {
            let document = serde_json::to_value(&tags).unwrap_or(Value::Null);
            // タグ一覧は 1 件ずつ並べる (JSON Lines も XML も 1 タグ = 1 要素)。
            respond(format, &document, "tags", &[], "tag", document.as_array().map(Vec::as_slice))
        }
        Err(error) => application_error(error),
    };
    super::novels::leased_response(response, reads)
}

/// MCP の JSON-RPC 窓口。
pub async fn api_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("JSON を解釈できません: {error}") }
            }))
            .into_response();
        }
    };
    let hidden = crate::native::hidden::load().unwrap_or_default();
    let server = McpServer::new(&state.services.external_api)
        .with_jobs(std::sync::Arc::new(external_jobs(&state)));
    let mut reads = state.services.content.read_scope("http-mcp");
    let result = server.handle(&mut reads, &request, Some(hidden)).await;
    let response = match result {
        Some(response) => Json(response).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    };
    super::novels::leased_response(response, reads)
}

/// API の案内。
pub async fn api_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    Json(json!({
        "name": "narou.rs external API",
        "version": crate::version::VERSION,
        "authentication": "Bearer",
        "endpoints": [
            { "path": "/api/v1/novels", "description": "一覧 (条件・並び替え・出力形式を選べる)" },
            { "path": "/api/v1/novels/{id}", "description": "作品 1 件の情報" },
            { "path": "/api/v1/novels/{id}/toc", "description": "作品 1 件の目次 (バーチャル小説は連結)" },
            { "path": "/api/v1/novels/{id}/sections", "description": "作品 1 件の全話の本文" },
            { "path": "/api/v1/novels/{id}/sections/{key}", "description": "作品 1 件の 1 話の本文" },
            { "path": "/api/v1/novels/{id}/epub", "description": "作品 1 件の EPUB" },
            { "path": "/api/v1/novels/{id}/browser-epub/plan", "description": "ブラウザ EPUB 変換プラン" },
            { "path": "/api/v1/tags", "description": "タグの一覧" },
            { "path": "/api/v1/mcp", "description": "MCP (JSON-RPC 2.0) の窓口" }
        ],
        "formats": ["json", "jsonl", "xml"]
    }))
    .into_response()
}

/// 外部 API の設定情報 (トークン一覧・認証モード)。
///
/// WEB UI の設定ページ (外部API タブ) から使う。ブラウザの UI トークンで
/// 保護されるため、ここにトークン本体を返してよい。
pub async fn api_external_api_info(State(state): State<AppState>) -> Response {
    let base_url = format!(
        "http://{}:{}{}",
        state.bind_host.as_ref(),
        state.port,
        API_PREFIX
    );
    match state
        .services
        .external_api
        .info(Some(base_url), None, None)
        .await
    {
        Ok(info) => Json(serde_json::to_value(info).unwrap_or(Value::Null)).into_response(),
        Err(error) => application_error(error),
    }
}

/// 新しい Bearer トークンを作る。
///
/// 本文に `{"name": "..."}` を渡すと名前を付けられる。
pub async fn api_external_api_token_create(State(state): State<AppState>, body: Bytes) -> Response {
    let name = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|name| !name.trim().is_empty());
    let created = state
        .services
        .api_tokens
        .create(name.as_deref())
        .await
        .map(|token| token.to_info());
    match created {
        Ok(info) => Json(json!({ "success": true, "token": info })).into_response(),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &error.to_string(),
        ),
    }
}

/// Bearer トークンを削除する。
pub async fn api_external_api_token_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.services.api_tokens.delete(&id).await {
        Ok(true) => Json(json!({ "success": true, "message": "削除しました" })).into_response(),
        Ok(false) => error_response(StatusCode::NOT_FOUND, "not_found", "トークンが見つかりません"),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            &error.to_string(),
        ),
    }
}

/// Bearer トークンを検証する。
///
/// 認証に成功した場合は `None`、失敗した場合は返す応答を `Some` で返す。
async fn authorize(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if !require_token(state).await {
        return None;
    }
    let Some(presented) = presented_token(headers) else {
        return Some(error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "Bearer トークンが必要です (Authorization: Bearer <token>)",
        ));
    };
    let accepted = state
        .services
        .api_tokens
        .verify(&presented)
        .await
        .unwrap_or(false);
    if accepted {
        None
    } else {
        Some(error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "Bearer トークンが不正です",
        ))
    }
}

/// Bearer 認証を必須にするか。
async fn require_token(state: &AppState) -> bool {
    state
        .services
        .settings
        .get(REQUIRE_TOKEN_SETTING)
        .await
        .ok()
        .flatten()
        .and_then(|value| crate::setting_core::setting_bool_value(&value))
        .unwrap_or(true)
}

/// ヘッダから提示されたトークンを取り出す。
fn presented_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        && let Some((scheme, token)) = value.trim().split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
    {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

/// パスの ID を取り出す (不正なら `None`)。
fn parse_id(id: &str) -> Option<i64> {
    id.parse::<i64>().ok()
}

/// 不正な ID の応答 (JSON の 400)。
fn invalid_id(id: &str) -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        "bad_request",
        &format!("ID が不正です: {id}"),
    )
}

/// 出力形式を取り出す (不正なら 400 のメッセージを返す)。
///
/// 一覧以外でも同じ規則を使う (不正な形式を黙って JSON へ落とさない)。
fn format_of(params: &HashMap<String, String>) -> Result<OutputFormat, crate::application::error::ApplicationError> {
    match params.get("format") {
        Some(value) => parse_format(value),
        None => Ok(OutputFormat::default()),
    }
}

/// 応答を組み立てる。
fn respond(
    format: OutputFormat,
    document: &Value,
    root: &str,
    array_names: &[(&str, &str)],
    xml_item: &str,
    jsonl_items: Option<&[Value]>,
) -> Response {
    let body = render(
        document,
        &RenderOptions {
            format,
            root,
            array_names,
            xml_item,
            jsonl_items,
        },
    );
    ([(header::CONTENT_TYPE, format.content_type())], body).into_response()
}

/// エラー応答 (`{"error":{"code":..,"message":..}}`)。
fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// アプリケーションエラーを HTTP 応答にする。
fn application_error(error: crate::application::error::ApplicationError) -> Response {
    let (status, code) = crate::application::external_api::http_error(&error);
    error_response(StatusCode::from_u16(status).expect("valid application error status"), code, error.message())
}


// ---------------------------------------------------------------------------
// API v2: ジョブの投入と状態確認 (issue #63)。
//
// v1 の読み取りエンドポイントはそのまま `/api/v2` にも載る (ルート登録は
// `src/web/mod.rs`)。ここには v2 固有のジョブ API だけを置く。認証は v1 と
// 同じ Bearer トークンで、保存形式 (キュー meta の outcome JSON) は
// Worker の台帳が返す結果と同じ共有契約
// (`application::job_status`) を使う。
// ---------------------------------------------------------------------------

/// v2 のエンドポイント一覧。
pub async fn api_index_v2(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    Json(json!({
        "name": "narou.rs external API",
        "version": crate::version::VERSION,
        "authentication": "Bearer",
        "endpoints": [
            { "path": "/api/v2/novels", "description": "一覧 (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}", "description": "作品 1 件の情報 (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}/toc", "description": "作品 1 件の目次 (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}/sections", "description": "作品 1 件の全話の本文 (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}/sections/{key}", "description": "作品 1 件の 1 話の本文 (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}/epub", "description": "作品 1 件の EPUB (v1 と同じ)" },
            { "path": "/api/v2/novels/{id}/browser-epub/plan", "description": "ブラウザ EPUB 変換プラン (v1 と同じ)" },
            { "path": "/api/v2/tags", "description": "タグの一覧 (v1 と同じ)" },
            { "path": "/api/v2/mcp", "description": "MCP (JSON-RPC 2.0) の窓口 (v1 と同じ)" },
            { "path": "/api/v2/jobs", "description": "取得・更新ジョブの投入 (POST)" },
            { "path": "/api/v2/jobs/{id}", "description": "ジョブの状態・進捗・結果" }
        ],
        "formats": ["json", "jsonl", "xml"]
    }))
    .into_response()
}

/// `POST /api/v2/jobs` — download / update ジョブを対象ごとに 1 件ずつ投入する。
///
/// 応答は対象ごとに `queued` / `already_active` / `invalid` を分ける。
/// 既に同じジョブが待機・実行中なら新しいジョブは作らず既存の ID を返す
/// (Worker の台帳 dedupe と同じ意味付け)。
pub async fn api_v2_create_jobs(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    let request = match serde_json::from_slice::<crate::application::job_status::JobsCreateRequest>(&body) {
        Ok(request) => request,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, "bad_request", &format!("JSON を解釈できません: {error}")),
    };
    match external_jobs(&state).create_jobs(request).await {
        Ok(created) => Json(created).into_response(),
        Err(error) => application_error(error),
    }
}

/// `GET /api/v2/jobs/{id}` — ジョブの状態・進捗・完了結果を返す。
pub async fn api_v2_job_status(
    State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>,
) -> Response {
    if let Some(response) = authorize(&state, &headers).await {
        return response;
    }
    match external_jobs(&state).job_status(&id).await {
        Ok(status) => Json(status).into_response(),
        Err(error) => application_error(error),
    }
}

/// このサーバーのキューを処理する外部ジョブサービス。オーナーインスタン
/// スなので永続化された状態の再読み込みは行わない (インメモリが正)。
///
/// HTTP の `/api/v2/jobs` ハンドラと MCP のツールで同じアダプタを使い、
/// 同じ要求へ同じ結果を返す。
fn external_jobs(state: &AppState) -> crate::native::external_jobs::NativeExternalJobService {
    crate::native::external_jobs::NativeExternalJobService::new(
        state.queue.clone(),
        state.job_outcomes.clone(),
        state.job_progress.clone(),
        state.services.library.clone(),
        false,
    )
}



#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use narou_rs::application::api_tokens::ApiToken;
    use narou_rs::db::NovelRecord;
    use narou_rs::downloader::{SectionElement, SectionFile, SubtitleInfo, TocFile};
    use narou_rs::platform::mocks::{MemoryNovelRepository, MemoryObjectStore};
    use narou_rs::platform::{NovelObjectKeys, PlatformFuture};
    use narou_rs::virtual_novel::VirtualNovelMembers;

    use crate::web::AppState;

    const TOKEN: &str = "nrt_test_token_value";

    #[tokio::test]
    async fn v2_virtual_update_reports_blocked_instead_of_inventing_acquisition() {
        let mut virtual_record = record(10, "結合作品", "結合作品");
        virtual_record.ncode = Some("vs_10".into());
        let mut state = build_state(vec![virtual_record], VirtualNovelMembers::default());
        let temp = tempfile::tempdir().unwrap();
        state.queue = Arc::new(crate::queue::PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap());
        let queue = state.queue.clone();
        let (base, server) = serve(state).await;
        let client = client();
        let created = client.post(format!("{base}/api/v2/jobs")).bearer_auth(TOKEN)
            .body(r#"{"kind":"update","targets":["10"]}"#).send().await.unwrap().json_value().await;
        let id = created["jobs"][0]["job_id"].as_str().unwrap();
        queue.pop().unwrap();
        queue.complete(id).unwrap();
        let view = client.get(format!("{base}/api/v2/jobs/{id}")).bearer_auth(TOKEN)
            .send().await.unwrap().json_value().await;
        assert_eq!(view["status"], "blocked");
        assert_eq!(view["raw_status"], "completed");
        assert!(view.get("results").is_none());
        assert!(view["error"].as_str().unwrap().contains("メンバー作品"));
        server.abort();
    }

    #[tokio::test]
    async fn v2_preserves_reads_and_requires_bearer_for_job_creation() {
        let mut state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let temp = tempfile::tempdir().unwrap();
        state.queue = Arc::new(crate::queue::PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap());
        let queue = state.queue.clone();
        let (base, server) = serve(state).await;
        let client = client();
        for version in ["v1", "v2"] {
            let document = client.get(format!("{base}/api/{version}/novels"))
                .bearer_auth(TOKEN).send().await.unwrap().json_value().await;
            assert_eq!(document["data"][0]["title"], "通常");
        }
        let request = r#"{"kind":"download","targets":["N123AB","n123ab","--force"]}"#;
        let denied = client.post(format!("{base}/api/v2/jobs")).body(request).send().await.unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(queue.pending_count(), 0);
        let create = client.post(format!("{base}/api/v2/jobs")).bearer_auth(TOKEN)
            .body(request).send().await.unwrap().json_value().await;
        assert_eq!(create["jobs"][0]["status"], "queued");
        assert_eq!(create["jobs"][0]["target"], "n123ab");
        assert_eq!(create["duplicates"][0], "n123ab");
        assert_eq!(create["invalid"][0], "--force");
        let again = client.post(format!("{base}/api/v2/jobs")).bearer_auth(TOKEN)
            .body(request).send().await.unwrap().json_value().await;
        assert_eq!(again["jobs"][0]["status"], "already_active");
        assert_eq!(again["jobs"][0]["job_id"], create["jobs"][0]["job_id"]);
        let id = create["jobs"][0]["job_id"].as_str().unwrap();
        let pending = client.get(format!("{base}/api/v2/jobs/{id}")).bearer_auth(TOKEN)
            .send().await.unwrap().json_value().await;
        assert_eq!(pending["status"], "pending");
        assert_eq!(pending["attempts"], 0);
        for body in [r#"{"kind":"convert","targets":["1"]}"#, r#"{"kind":"update","targets":[]}"#] {
            let invalid = client.post(format!("{base}/api/v2/jobs")).bearer_auth(TOKEN)
                .body(body).send().await.unwrap();
            assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
        }
        assert_eq!(queue.pending_count(), 1);
        let missing = client.get(format!("{base}/api/v2/jobs/missing")).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
        server.abort();
    }

    #[tokio::test]
    async fn mcp_job_tools_match_the_http_v2_job_api() {
        let mut state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let temp = tempfile::tempdir().unwrap();
        state.queue = Arc::new(crate::queue::PersistentQueue::new(&temp.path().join("queue.yaml")).unwrap());
        let queue = state.queue.clone();
        let (base, server) = serve(state).await;
        let client = client();
        let rpc = |id: i64, method: &str, params: serde_json::Value| {
            serde_json::to_string(&serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": method, "params": params,
            })).unwrap()
        };
        // tools/list exposes the job tools on both versions of the endpoint.
        for version in ["v1", "v2"] {
            let listed = client.post(format!("{base}/api/{version}/mcp")).bearer_auth(TOKEN)
                .header("content-type", "application/json").body(rpc(1, "tools/list", serde_json::json!({})))
                .send().await.unwrap().json_value().await;
            let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap()
                .iter().map(|tool| tool["name"].as_str().unwrap()).collect();
            assert!(names.contains(&"create_job"), "{version}: {names:?}");
            assert!(names.contains(&"get_job_status"), "{version}: {names:?}");
        }
        // create_job through MCP goes through the same adapter as the REST API:
        // the same request shape is enqueued and the job id round-trips.
        let created = client.post(format!("{base}/api/v2/mcp")).bearer_auth(TOKEN)
            .header("content-type", "application/json").body(rpc(2, "tools/call", serde_json::json!({
                "name": "create_job",
                "arguments": { "kind": "download", "targets": ["n123ab"] },
            })))
            .send().await.unwrap().json_value().await;
        assert_eq!(created["result"]["isError"], false, "{created}");
        let created_text = created["result"]["content"][0]["text"].as_str().unwrap();
        let created_body: serde_json::Value = serde_json::from_str(created_text).unwrap();
        assert_eq!(created_body["jobs"][0]["status"], "queued");
        assert_eq!(created_body["jobs"][0]["target"], "n123ab");
        assert_eq!(queue.pending_count(), 1);
        let job_id = created_body["jobs"][0]["job_id"].as_str().unwrap();
        // The REST status endpoint and the MCP tool agree on the same job.
        let rest = client.get(format!("{base}/api/v2/jobs/{job_id}")).bearer_auth(TOKEN)
            .send().await.unwrap().json_value().await;
        let status = client.post(format!("{base}/api/v2/mcp")).bearer_auth(TOKEN)
            .header("content-type", "application/json").body(rpc(3, "tools/call", serde_json::json!({
                "name": "get_job_status", "arguments": { "job_id": job_id },
            })))
            .send().await.unwrap().json_value().await;
        assert_eq!(status["result"]["isError"], false, "{status}");
        let status_body: serde_json::Value = serde_json::from_str(
            status["result"]["content"][0]["text"].as_str().unwrap(),
        ).unwrap();
        assert_eq!(status_body["target"], rest["target"]);
        assert_eq!(status_body["status"], rest["status"]);
        // An unknown job id is a tool error (isError), not a JSON-RPC error.
        let missing = client.post(format!("{base}/api/v2/mcp")).bearer_auth(TOKEN)
            .header("content-type", "application/json").body(rpc(4, "tools/call", serde_json::json!({
                "name": "get_job_status", "arguments": { "job_id": "missing" },
            })))
            .send().await.unwrap().json_value().await;
        assert!(missing.get("error").is_none(), "{missing}");
        assert_eq!(missing["result"]["isError"], true);
        // Non-string targets are tool errors, matching the REST 400.
        let mistyped = client.post(format!("{base}/api/v2/mcp")).bearer_auth(TOKEN)
            .header("content-type", "application/json")
            .body(rpc(5, "tools/call", serde_json::json!({
                "name": "create_job", "arguments": { "kind": "download", "targets": [1] },
            })))
            .send().await.unwrap().json_value().await;
        assert_eq!(mistyped["result"]["isError"], true, "{mistyped}");
        server.abort();
    }

    #[tokio::test]
    async fn v2_results_survive_retry_and_reload_with_failure_detail() {
        use crate::application::job_status::{JobNewSection, JobOutcomeReport};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.yaml");
        let mut state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        state.queue = Arc::new(crate::queue::PersistentQueue::new(&path).unwrap());
        let id = state.queue.push(crate::queue::JobType::Update, "1").unwrap();
        state.queue.pop().unwrap();
        let first = JobOutcomeReport {
            novel_id: 1, title: "通常".into(), status: "partial".into(),
            new_sections: vec![JobNewSection { index: "2".into(), subtitle: "第二話".into() }],
            total_sections: 3, updated_count: 1,
        };
        state.queue.record_execution_details(&id, vec![first], Some("temporary fetch failure")).unwrap();
        state.queue.requeue(&id, None).unwrap();
        state.queue.pop().unwrap();
        let last = JobOutcomeReport {
            novel_id: 1, title: "通常".into(), status: "ok".into(),
            new_sections: vec![JobNewSection { index: "3".into(), subtitle: "第三話".into() }],
            total_sections: 3, updated_count: 1,
        };
        state.queue.record_execution_details(&id, vec![last], None).unwrap();
        state.queue.complete(&id).unwrap();
        state.queue = Arc::new(crate::queue::PersistentQueue::new(&path).unwrap());
        let failed_id = state.queue.push(crate::queue::JobType::Download, "n999zz").unwrap();
        state.queue.pop().unwrap();
        state.queue.record_execution_details(&failed_id, Vec::new(), Some("novel not found")).unwrap();
        state.queue.fail(&failed_id).unwrap();
        let (base, server) = serve(state).await;
        let client = client();
        let completed = client.get(format!("{base}/api/v2/jobs/{id}")).bearer_auth(TOKEN)
            .send().await.unwrap().json_value().await;
        assert_eq!(completed["status"], "succeeded");
        assert_eq!(completed["attempts"], 2);
        assert_eq!(completed["results"][0]["novel_id"], 1);
        assert_eq!(completed["results"][0]["new_sections"], serde_json::json!([
            {"index":"2","subtitle":"第二話"}, {"index":"3","subtitle":"第三話"},
        ]));
        assert!(completed.get("error").is_none());
        let failed = client.get(format!("{base}/api/v2/jobs/{failed_id}")).bearer_auth(TOKEN)
            .send().await.unwrap().json_value().await;
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["error"], "novel not found");
        server.abort();
    }

    fn record(id: i64, title: &str, file_title: &str) -> NovelRecord {
        NovelRecord {
            id,
            author: "作者".to_string(),
            title: title.to_string(),
            file_title: file_title.to_string(),
            toc_url: format!("https://example.com/{id}"),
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
            tags: vec!["共通".to_string()],
            ncode: Some(format!("n{id}aaaaa")),
            domain: Some("example.com".to_string()),
            general_all_no: Some(1),
            length: Some(100),
            suspend: false,
            is_narou: false,
            last_check_date: None,
            convert_failure: false,
            requires_login: false,
            login_session: None,
            extra_fields: Default::default(),
        }
    }

    /// テスト用のバーチャル小説ディレクトリ。
    struct TestDirectory {
        members: VirtualNovelMembers,
    }

    impl narou_rs::application::external_api::VirtualNovelDirectory for TestDirectory {
        fn members(
            &self,
        ) -> PlatformFuture<'_, narou_rs::error::Result<VirtualNovelMembers>> {
            Box::pin(async move { Ok(self.members.clone()) })
        }
    }

    /// 目次と本文をオブジェクトストアに置く。
    fn seed_objects(objects: &Arc<dyn narou_rs::platform::ObjectStore>, file_title: &str) {
        let keys = NovelObjectKeys::new("site", file_title, false).unwrap();
        let toc = TocFile {
            title: "タイトル".to_string(),
            author: "作者".to_string(),
            toc_url: "https://example.com/1".to_string(),
            story: Some("あらすじ".to_string()),
            subtitles: vec![SubtitleInfo {
                index: "1".to_string(),
                href: "https://example.com/1/1".to_string(),
                chapter: "第一章".to_string(),
                subchapter: String::new(),
                subtitle: "第一話".to_string(),
                file_subtitle: "第一話".to_string(),
                subdate: "2026-01-01".to_string(),
                subupdate: None,
                download_time: None,
                download_revision: 0,
            }],
            novel_type: Some(0),
        };
        let toc_bytes = serde_yaml::to_string(&toc).unwrap().into_bytes();
        futures::executor::block_on(objects.write_small(&keys.toc(), toc_bytes)).unwrap();

        let section = SectionFile {
            index: "1".to_string(),
            href: "https://example.com/1/1".to_string(),
            chapter: "第一章".to_string(),
            subchapter: String::new(),
            subtitle: "第一話".to_string(),
            file_subtitle: "第一話".to_string(),
            subdate: "2026-01-01".to_string(),
            subupdate: None,
            download_time: None,
            element: SectionElement {
                data_type: "html".to_string(),
                introduction: String::new(),
                postscript: String::new(),
                body: "<p>本文</p>".to_string(),
            },
            download_revision: 0,
        };
        let section_bytes = serde_yaml::to_string(&section).unwrap().into_bytes();
        futures::executor::block_on(
            objects.write_small(&keys.section("1", "第一話"), section_bytes),
        )
        .unwrap();
    }

    /// テスト用の状態を作る。
    fn build_state(records: Vec<NovelRecord>, members: VirtualNovelMembers) -> AppState {
        let objects: Arc<dyn narou_rs::platform::ObjectStore> = Arc::new(MemoryObjectStore::new());
        for record in ["通常", "メンバー"].iter() {
            seed_objects(&objects, record);
        }
        build_state_with_objects(records, members, objects)
    }

    fn build_state_with_objects(
        records: Vec<NovelRecord>,
        members: VirtualNovelMembers,
        objects: Arc<dyn narou_rs::platform::ObjectStore>,
    ) -> AppState {
        let novels = Arc::new(MemoryNovelRepository::from_records(records));
        let tokens = vec![ApiToken {
            id: "token-1".to_string(),
            name: "test".to_string(),
            token: TOKEN.to_string(),
            created_at: "2026-01-01 00:00:00.000000 +0900".to_string(),
        }];
        let services = crate::web::default_app_services_with(
            novels,
            objects,
            tokens,
            Arc::new(TestDirectory { members }),
        );
        crate::web::tests::test_state_with_services(services, None)
    }

    /// サーバーを起動して URL を返す。
    async fn serve(mut state: AppState) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Host ヘッダの検査で待ち受けポートを照合するため、実ポートを state's
        // 側にも反映する。
        state.port = port;
        let router = crate::web::create_router(state);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://127.0.0.1:{port}"), server)
    }

    fn client() -> reqwest::Client {
        reqwest::Client::new()
    }

    /// 応答本文を JSON として読む (reqwest の json 機能を使わないため)。
    trait JsonValueExt {
        async fn json_value(self) -> serde_json::Value;
    }

    impl JsonValueExt for reqwest::Response {
        async fn json_value(self) -> serde_json::Value {
            let text = self.text().await.unwrap();
            serde_json::from_str(&text).unwrap()
        }
    }

    #[tokio::test]
    async fn read_api_reuses_ui_session_and_rejects_untrusted_origins() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let origin = "https://books.example";
        state.services.settings.set(
            narou_rs::application::read_api::ALLOWED_ORIGINS_SETTING,
            &serde_json::json!(origin),
        ).await.unwrap();
        let cookie = format!("{}={}", crate::web::UI_AUTH_COOKIE, state.ui_token);
        let (base, server) = serve(state).await;
        let client = client();
        let endpoint = format!("{base}/api/read/v1/novels?limit=all");
        let denied = client.get(&endpoint).header("Origin", origin)
            .bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(denied.headers()["access-control-allow-origin"], origin);
        let allowed = client.get(&endpoint).header("Origin", origin)
            .header("Cookie", &cookie).send().await.unwrap();
        assert_eq!(allowed.status(), reqwest::StatusCode::OK);
        assert_eq!(allowed.headers()["access-control-allow-credentials"], "true");
        assert_eq!(allowed.headers()["cache-control"], "no-store");
        let body = allowed.json_value().await;
        assert_eq!(body["data"][0]["author"], "作者");
        assert_eq!(body["data"][0]["title"], "通常");
        let foreign = client.get(&endpoint).header("Origin", "https://attacker.example")
            .header("Cookie", &cookie).send().await.unwrap();
        assert_eq!(foreign.status(), reqwest::StatusCode::FORBIDDEN);
        assert!(foreign.headers().get("access-control-allow-origin").is_none());
        let preflight = client.request(reqwest::Method::OPTIONS, &endpoint)
            .header("Origin", origin).header("Access-Control-Request-Method", "GET")
            .header("Access-Control-Request-Headers", "Range").send().await.unwrap();
        assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
        assert_eq!(preflight.headers()["access-control-allow-methods"], "GET, HEAD");
        let credentials = client.request(reqwest::Method::OPTIONS, &endpoint)
            .header("Origin", origin).header("Access-Control-Request-Method", "GET")
            .header("Access-Control-Request-Headers", "Authorization").send().await.unwrap();
        assert_eq!(credentials.status(), reqwest::StatusCode::FORBIDDEN);
        let write = client.post(&endpoint).header("Cookie", &cookie).send().await.unwrap();
        assert!(matches!(write.status(), reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::METHOD_NOT_ALLOWED));
        server.abort();
    }

    #[tokio::test]
    async fn the_list_needs_a_bearer_token() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let denied = client
            .get(format!("{base}/api/v1/novels"))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);

        let wrong = client
            .get(format!("{base}/api/v1/novels"))
            .header("Authorization", "Bearer wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

        let allowed = client
            .get(format!("{base}/api/v1/novels"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), reqwest::StatusCode::OK);

        // 認証方式の大文字小文字は区別しない。
        let lower = client
            .get(format!("{base}/api/v1/novels"))
            .header("Authorization", format!("bearer {TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(lower.status(), reqwest::StatusCode::OK);
        server.abort();
    }

    #[tokio::test]
    async fn the_list_serves_json_jsonl_and_xml() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let json = client
            .get(format!("{base}/api/v1/novels"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(json.status(), reqwest::StatusCode::OK);
        assert_eq!(
            json.headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            Some("application/json; charset=utf-8")
        );
        let document: serde_json::Value = json.json_value().await;
        assert_eq!(document["records_filtered"], 1);
        assert_eq!(document["data"][0]["title"], "通常");

        let jsonl = client
            .get(format!("{base}/api/v1/novels?format=jsonl"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        let body = jsonl.text().await.unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["title"], "通常");

        let xml = client
            .get(format!("{base}/api/v1/novels?format=xml"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        let body = xml.text().await.unwrap();
        assert!(body.contains("<novels>"), "{body}");
        assert!(body.contains("<novel>"), "{body}");
        assert!(body.contains("<title>通常</title>"), "{body}");
        server.abort();
    }

    #[tokio::test]
    async fn the_list_groups_virtual_novels_unless_asked_otherwise() {
        let mut members = VirtualNovelMembers::default();
        members.insert(9, vec![1, 2]).unwrap();
        let mut virtual_record = record(9, "まとめ", "まとめ");
        virtual_record.ncode = Some("vs_9".to_string());
        let records = vec![record(1, "通常", "通常"), record(2, "メンバー", "メンバー"), virtual_record];
        let state = build_state(records, members);
        let (base, server) = serve(state).await;
        let client = client();

        let grouped: serde_json::Value = client
            .get(format!("{base}/api/v1/novels"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        let titles: Vec<&str> = grouped["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert!(titles.contains(&"まとめ"), "{titles:?}");
        assert!(!titles.contains(&"メンバー"), "{titles:?}");

        let expanded: serde_json::Value = client
            .get(format!("{base}/api/v1/novels?virtual=expand"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        let titles: Vec<&str> = expanded["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert!(titles.contains(&"メンバー"), "{titles:?}");
        assert!(!titles.contains(&"まとめ"), "{titles:?}");

        let excluded: serde_json::Value = client
            .get(format!("{base}/api/v1/novels?virtual=exclude"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        let titles: Vec<&str> = excluded["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert!(!titles.contains(&"まとめ"), "{titles:?}");
        assert!(!titles.contains(&"メンバー"), "{titles:?}");
        server.abort();
    }

    #[tokio::test]
    async fn ncode_filter_finds_the_virtual_novel_containing_that_member() {
        let mut members = VirtualNovelMembers::default();
        members.insert(9, vec![1, 2]).unwrap();
        let mut virtual_record = record(9, "まとめ", "まとめ");
        virtual_record.ncode = Some("vs_9".to_string());
        let records = vec![record(1, "通常", "通常"), record(2, "メンバー", "メンバー"), virtual_record];
        let state = build_state(records, members);
        let (base, server) = serve(state).await;
        let client = client();
        let list = |query: &str| {
            let client = client.clone();
            let url = format!("{base}/api/v1/novels?{query}");
            async move {
                client.get(url).header("x-narou-api-token", TOKEN)
                    .send().await.unwrap().json_value().await
            }
        };

        for ncode in ["n1aaaaa", "N1AAAAA", "n2aaaaa"] {
            let grouped = list(&format!("ncode={ncode}")).await;
            assert_eq!(grouped["records_filtered"], 1, "{ncode}: {grouped}");
            let rows = grouped["data"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{ncode}: {grouped}");
            assert_eq!(rows[0]["id"], 9, "{ncode}: {grouped}");
            assert_eq!(rows[0]["title"], "まとめ", "{ncode}: {grouped}");
            assert_eq!(rows[0]["ncode"], "vs_9", "{ncode}: {grouped}");
            assert_eq!(rows[0]["virtual_novel"]["id"], 9, "{ncode}: {grouped}");
            assert_eq!(rows[0]["virtual_novel"]["members"].as_array().unwrap().len(), 2, "{ncode}: {grouped}");
            assert_eq!(rows[0]["virtual_novel"]["members"][0]["id"], 1, "{ncode}: {grouped}");
            assert_eq!(rows[0]["virtual_novel"]["members"][0]["title"], "通常", "{ncode}: {grouped}");
        }

        let own_ncode = list("ncode=vs_9").await;
        assert_eq!(own_ncode["records_filtered"], 1, "{own_ncode}");
        assert_eq!(own_ncode["data"][0]["id"], 9, "{own_ncode}");
        let old_ncode = list("ncode=n9aaaaa").await;
        assert_eq!(old_ncode["records_filtered"], 0, "{old_ncode}");
        let missing = list("ncode=n000000").await;
        assert_eq!(missing["records_filtered"], 0, "{missing}");

        let expanded = list("ncode=n1aaaaa&virtual=expand").await;
        assert_eq!(expanded["records_filtered"], 1, "{expanded}");
        assert_eq!(expanded["data"][0]["id"], 1, "{expanded}");
        assert_eq!(expanded["data"][0]["title"], "通常", "{expanded}");
        assert_eq!(expanded["data"][0]["virtual_parent_id"], 9, "{expanded}");
        assert_eq!(expanded["data"][0]["virtual_parent_title"], "まとめ", "{expanded}");
        assert!(expanded["data"][0].get("virtual_novel").is_none(), "{expanded}");
        let excluded = list("ncode=n1aaaaa&virtual=exclude").await;
        assert_eq!(excluded["records_filtered"], 0, "{excluded}");
        assert!(excluded["data"].as_array().unwrap().is_empty(), "{excluded}");
        server.abort();
    }

    #[tokio::test]
    async fn the_toc_and_the_section_body_are_served() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let toc: serde_json::Value = client
            .get(format!("{base}/api/v1/novels/1/toc"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        assert_eq!(toc["sections"][0]["index"], "1");
        assert_eq!(toc["sections"][0]["subtitle"], "第一話");
        // 通常作品の話の識別子は話番号だけ (バーチャル小説は
        // `メンバーID:話番号`)。
        assert_eq!(toc["sections"][0]["key"], "1");

        let section: serde_json::Value = client
            .get(format!("{base}/api/v1/novels/1/sections/1"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        assert_eq!(section["body"], "<p>本文</p>");
        assert_eq!(section["index"], "1");

        let missing = client
            .get(format!("{base}/api/v1/novels/1/sections/9"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

        // 全話 (目次順) を返す経路。
        let sections: serde_json::Value = client
            .get(format!("{base}/api/v1/novels/1/sections"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value()
            .await;
        assert_eq!(sections["id"], 1);
        assert_eq!(sections["sections"].as_array().unwrap().len(), 1);
        assert_eq!(sections["sections"][0]["body"], "<p>本文</p>");
        // 通常作品の話の識別子は話番号だけ。
        assert_eq!(sections["sections"][0]["key"], "1");
        server.abort();
    }

    #[tokio::test]
    async fn browser_epub_plan_is_unsupported_on_native_and_requires_auth() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let cookie = format!("{}={}", crate::web::UI_AUTH_COOKIE, state.ui_token);
        let (base, server) = serve(state).await;
        let client = client();
        for version in ["v1", "v2"] {
            let denied = client
                .get(format!("{base}/api/{version}/novels/1/browser-epub/plan"))
                .send().await.unwrap();
            assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED, "{version}");
            let allowed = client
                .get(format!("{base}/api/{version}/novels/1/browser-epub/plan"))
                .header("x-narou-api-token", TOKEN)
                .send().await.unwrap();
            assert_eq!(allowed.status(), reqwest::StatusCode::OK, "{version}");
            assert_eq!(allowed.headers()["cache-control"], "no-store");
            let body = allowed.json_value().await;
            assert_eq!(body["supported"], false);
            assert_eq!(body["fallback_reason"], "unsupported_platform");
            assert!(body.get("plan").is_none(), "{body}");
            let head = client
                .head(format!("{base}/api/{version}/novels/1/browser-epub/plan"))
                .header("x-narou-api-token", TOKEN)
                .send().await.unwrap();
            assert_eq!(head.status(), reqwest::StatusCode::OK, "{version} HEAD");
            let index = client
                .get(format!("{base}/api/{version}"))
                .header("x-narou-api-token", TOKEN)
                .send().await.unwrap().json_value().await;
            let paths: Vec<&str> = index["endpoints"].as_array().unwrap()
                .iter().map(|entry| entry["path"].as_str().unwrap()).collect();
            assert!(paths.contains(&format!("/api/{version}/novels/{{id}}/browser-epub/plan").as_str()), "{version}: {paths:?}");
        }
        let invalid = client
            .get(format!("{base}/api/v1/novels/abc/browser-epub/plan"))
            .header("x-narou-api-token", TOKEN)
            .send().await.unwrap();
        assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
        // The read API keeps the normal UI-session authentication.
        let denied = client
            .get(format!("{base}/api/read/v1/novels/1/browser-epub/plan"))
            .bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        let allowed = client
            .get(format!("{base}/api/read/v1/novels/1/browser-epub/plan"))
            .header("Cookie", &cookie).send().await.unwrap();
        assert_eq!(allowed.status(), reqwest::StatusCode::OK);
        assert_eq!(allowed.headers()["cache-control"], "no-store");
        let body = allowed.json_value().await;
        assert_eq!(body["fallback_reason"], "unsupported_platform");
        server.abort();
    }

    #[tokio::test]
    async fn browser_epub_plan_returns_404_for_missing_novels_and_honors_the_fresh_toggle() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let cookie = format!("{}={}", crate::web::UI_AUTH_COOKIE, state.ui_token);
        // Global convert.browser-epub=false is read fresh and answered before
        // any S3 presign or engine lookup.
        state
            .services
            .settings
            .set("convert.browser-epub", &serde_json::json!(false))
            .await
            .unwrap();
        let (base, server) = serve(state).await;
        let client = client();
        for version in ["v1", "v2"] {
            let missing = client
                .get(format!("{base}/api/{version}/novels/999/browser-epub/plan"))
                .header("x-narou-api-token", TOKEN)
                .send()
                .await
                .unwrap();
            assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND, "{version}");
            let body = missing.json_value().await;
            assert_eq!(body["error"]["code"], "not_found", "{version}: {body}");
            for method in ["GET", "HEAD"] {
                let request = if method == "HEAD" {
                    client.head(format!("{base}/api/{version}/novels/1/browser-epub/plan"))
                } else {
                    client.get(format!("{base}/api/{version}/novels/1/browser-epub/plan"))
                };
                let response = request
                    .header("x-narou-api-token", TOKEN)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), reqwest::StatusCode::OK, "{version} {method}");
                assert_eq!(response.headers()["cache-control"], "no-store");
                let text = response.text().await.unwrap();
                if method == "HEAD" {
                    assert!(text.is_empty(), "{version} HEAD must have no body");
                } else {
                    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(body["schema_version"], 3, "{version}");
                    assert_eq!(body["supported"], false, "{version}");
                    assert_eq!(body["fallback_reason"], "browser_epub_disabled", "{version}");
                    assert!(body.get("plan").is_none(), "{version}: {body}");
                }
            }
        }
        // The read API keeps the existing UI session authentication.
        let missing = client
            .get(format!("{base}/api/read/v1/novels/999/browser-epub/plan"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
        let disabled = client
            .get(format!("{base}/api/read/v1/novels/1/browser-epub/plan"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(disabled.status(), reqwest::StatusCode::OK);
        assert_eq!(disabled.headers()["cache-control"], "no-store");
        let body = disabled.json_value().await;
        assert_eq!(body["schema_version"], 3);
        assert_eq!(body["supported"], false);
        assert_eq!(body["fallback_reason"], "browser_epub_disabled");
        // Invalid path IDs remain a 400 on the read API.
        let invalid = client
            .get(format!("{base}/api/read/v1/novels/abc/browser-epub/plan"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
        server.abort();
    }

    #[tokio::test]
    async fn browser_epub_plan_read_api_keeps_session_cors_and_supports_head() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let origin = "https://books.example";
        state
            .services
            .settings
            .set(
                narou_rs::application::read_api::ALLOWED_ORIGINS_SETTING,
                &serde_json::json!(origin),
            )
            .await
            .unwrap();
        let cookie = format!("{}={}", crate::web::UI_AUTH_COOKIE, state.ui_token);
        let (base, server) = serve(state).await;
        let client = client();
        let endpoint = format!("{base}/api/read/v1/novels/1/browser-epub/plan");
        // Bearer tokens do not authenticate the browser read API.
        let denied = client
            .get(&endpoint)
            .header("Origin", origin)
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(denied.headers()["access-control-allow-origin"], origin);
        let allowed = client
            .get(&endpoint)
            .header("Origin", origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), reqwest::StatusCode::OK);
        assert_eq!(allowed.headers()["access-control-allow-origin"], origin);
        assert_eq!(allowed.headers()["access-control-allow-credentials"], "true");
        assert_eq!(allowed.headers()["cache-control"], "no-store");
        let body = allowed.json_value().await;
        assert_eq!(body["schema_version"], 3);
        assert_eq!(body["supported"], false);
        // Local (non-S3) storage keeps the legacy unsupported_platform fallback.
        assert_eq!(body["fallback_reason"], "unsupported_platform");
        assert!(body.get("plan").is_none());
        let head = client
            .head(&endpoint)
            .header("Origin", origin)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), reqwest::StatusCode::OK);
        assert_eq!(head.headers()["access-control-allow-origin"], origin);
        assert_eq!(head.headers()["cache-control"], "no-store");
        assert!(head.text().await.unwrap().is_empty());
        let foreign = client
            .get(&endpoint)
            .header("Origin", "https://attacker.example")
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(foreign.status(), reqwest::StatusCode::FORBIDDEN);
        assert!(foreign.headers().get("access-control-allow-origin").is_none());
        let preflight = client
            .request(reqwest::Method::OPTIONS, &endpoint)
            .header("Origin", origin)
            .header("Access-Control-Request-Method", "GET")
            .header("Access-Control-Request-Headers", "Range")
            .send()
            .await
            .unwrap();
        assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
        server.abort();
    }

    #[tokio::test]
    async fn the_mcp_endpoint_lists_and_calls_tools() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let initialize: serde_json::Value = client
            .post(format!("{base}/api/v1/mcp"))
            .header("x-narou-api-token", TOKEN)
            .header("content-type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .send()
            .await
            .unwrap()
            .json_value().await;
        assert_eq!(initialize["result"]["serverInfo"]["name"], "narou.rs");

        let tools: serde_json::Value = client
            .post(format!("{base}/api/v1/mcp"))
            .header("x-narou-api-token", TOKEN)
            .header("content-type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .send()
            .await
            .unwrap()
            .json_value().await;
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"list_novels"), "{names:?}");
        assert!(names.contains(&"get_novel_toc"), "{names:?}");

        let call: serde_json::Value = client
            .post(format!("{base}/api/v1/mcp"))
            .header("x-narou-api-token", TOKEN)
            .header("content-type", "application/json")
            .body(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_novels","arguments":{"format":"json"}}}"#,
            )
            .send()
            .await
            .unwrap()
            .json_value().await;
        let text = call["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("通常"), "{text}");
        server.abort();
    }

    /// バーチャル小説の目次はメンバーの目次を連結し、識別子は
    /// `メンバーID:話番号` になる (通常作品の話番号だけと区別する)。
    #[tokio::test]
    async fn the_virtual_novel_sections_use_a_member_prefixed_key() {
        let mut members = VirtualNovelMembers::default();
        members.insert(9, vec![1, 2]).unwrap();
        let mut virtual_record = record(9, "まとめ", "まとめ");
        virtual_record.ncode = Some("vs_9".to_string());
        let records = vec![
            record(1, "通常", "通常"),
            record(2, "メンバー", "メンバー"),
            virtual_record,
        ];
        let state = build_state(records, members);
        let (base, server) = serve(state).await;
        let client = client();

        let toc: serde_json::Value = client
            .get(format!("{base}/api/v1/novels/9/toc"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        let keys: Vec<&str> = toc["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|section| section["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, vec!["1:1", "2:1"]);

        // 識別子のとおりですべての本文が引ける。
        let section: serde_json::Value = client
            .get(format!("{base}/api/v1/novels/9/sections/2:1"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json_value().await;
        assert_eq!(section["body"], "<p>本文</p>");
        assert_eq!(section["member_id"], 2);

        // メンバー数 2 のバーチャル小説では話番号だけでは特定できない。
        let ambiguous = client
            .get(format!("{base}/api/v1/novels/9/sections/1"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(ambiguous.status(), reqwest::StatusCode::NOT_FOUND);
        server.abort();
    }

    /// タグ一覧は JSON Lines でも XML でも 1 タグ = 1 要素にする。
    #[tokio::test]
    async fn the_tags_are_served_as_one_record_per_line_and_one_xml_root() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let jsonl = client
            .get(format!("{base}/api/v1/tags?format=jsonl"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        let body = jsonl.text().await.unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["name"], "共通");
        assert_eq!(parsed["count"], 1);

        let xml = client
            .get(format!("{base}/api/v1/tags?format=xml"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        let body = xml.text().await.unwrap();
        // XML 文書としてルート要素は 1 つだけ。
        assert_eq!(body.matches("<tags>").count(), 1);
        assert_eq!(body.matches("<tag>").count(), 1);
        assert!(body.contains("<name>共通</name>"), "{body}");
        server.abort();
    }

    /// 不正な形式は一覧以外でも 400 にする (黙って JSON へ落とさない)。
    #[tokio::test]
    async fn an_unknown_format_is_rejected_on_every_endpoint() {
        let state = build_state(vec![record(1, "通常", "通常")], VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        for path in [
            "/api/v1/novels?format=yaml",
            "/api/v1/novels/1?format=yaml",
            "/api/v1/novels/1/toc?format=yaml",
            "/api/v1/novels/1/sections?format=yaml",
            "/api/v1/novels/1/sections/1?format=yaml",
            "/api/v1/tags?format=yaml",
        ] {
            let response = client
                .get(format!("{base}{path}"))
                .header("x-narou-api-token", TOKEN)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{path}"
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn missing_novels_are_not_internal_errors() {
        let state = build_state(Vec::new(), VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();
        for suffix in ["", "/toc", "/sections", "/sections/1"] {
            let response = client.get(format!("{base}/api/v1/novels/999999999{suffix}"))
                .header("x-narou-api-token", TOKEN).send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "{suffix}");
            assert_eq!(response.json_value().await["error"]["code"], "not_found");
        }
        server.abort();
    }

    #[tokio::test]
    async fn all_sections_rejects_missing_or_corrupt_bodies() {
        let objects: Arc<dyn narou_rs::platform::ObjectStore> = Arc::new(MemoryObjectStore::new());
        seed_objects(&objects, "通常");
        let state = build_state_with_objects(
            vec![record(1, "通常", "通常")], VirtualNovelMembers::default(), objects.clone(),
        );
        let (base, server) = serve(state).await;
        let client = client();
        let keys = NovelObjectKeys::new("site", "通常", false).unwrap();
        let body_key = keys.section("1", "第一話");
        for (body, expected) in [
            (None, reqwest::StatusCode::NOT_FOUND),
            (Some(b"[broken".to_vec()), reqwest::StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            match body {
                None => { objects.delete(&body_key).await.unwrap(); }
                Some(bytes) => objects.write_small(&body_key, bytes).await.unwrap(),
            }
            for format in ["json", "jsonl", "xml"] {
                let response = client.get(format!("{base}/api/v1/novels/1/sections?format={format}"))
                    .header("x-narou-api-token", TOKEN).send().await.unwrap();
                assert_eq!(response.status(), expected, "{format}: incomplete books must not succeed");
            }
        }
        server.abort();
    }

    /// 無制限 (`limit=all`) と開始位置の組合せで、続きが返る (落ちない)。
    #[tokio::test]
    async fn an_unbounded_list_starts_at_the_requested_offset() {
        let records = vec![record(1, "一", "通常"), record(2, "二", "メンバー")];
        let state = build_state(records, VirtualNovelMembers::default());
        let (base, server) = serve(state).await;
        let client = client();

        let response = client
            .get(format!("{base}/api/v1/novels?limit=all&offset=1"))
            .header("x-narou-api-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let document: serde_json::Value = response.json_value().await;
        assert_eq!(document["records_filtered"], 2);
        let titles: Vec<&str> = document["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, vec!["二"]);
        server.abort();
    }
}
