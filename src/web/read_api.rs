//! Browser reads remain behind the normal UI authentication middleware.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

use super::AppState;
use crate::application::ApplicationError;
use crate::application::external_api::{ExternalListRequest, http_error};
use crate::application::read_api::{
    ALLOWED_ORIGINS_SETTING, EXPOSE_HEADERS, is_read_path, origin_allowed, preflight_allowed,
};
use crate::platform::NovelId;

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error":{"code":code,"message":message}})),
    )
        .into_response()
}

fn application_error(error_value: ApplicationError) -> Response {
    let (status, code) = http_error(&error_value);
    error(
        StatusCode::from_u16(status).expect("application HTTP status"),
        code,
        error_value.message(),
    )
}

pub async fn cors(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    if !is_read_path(request.uri().path()) {
        return next.run(request).await;
    }
    let origin = request.headers().get(header::ORIGIN).cloned();
    let allowed = if let Some(origin) = origin.as_ref() {
        let configured = match state.services.settings.get(ALLOWED_ORIGINS_SETTING).await {
            Ok(value) => value,
            Err(error_value) => return application_error(error_value),
        };
        origin.to_str().is_ok_and(|origin| {
            origin_allowed(
                configured
                    .as_ref()
                    .and_then(|value| value.as_str())
                    .unwrap_or(""),
                origin,
            )
        })
    } else {
        true
    };
    if !allowed {
        return error(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "Origin is not allowed",
        );
    }
    let mut response = if request.method() == Method::OPTIONS && origin.is_some() {
        let method = request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|value| value.to_str().ok());
        let headers = request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|value| value.to_str().ok());
        if preflight_allowed(method, headers) {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, HEAD"),
            );
            response.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Range"),
            );
            response
        } else {
            error(
                StatusCode::FORBIDDEN,
                "preflight_not_allowed",
                "Read-only preflight required",
            )
        }
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        response.headers_mut().insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(EXPOSE_HEADERS),
        );
        response
            .headers_mut()
            .append(header::VARY, HeaderValue::from_static("Origin"));
    }
    response
}

pub async fn novels(
    State(state): State<AppState>,
    Query(params): Query<Vec<(String, String)>>,
) -> Response {
    // Vec のペアで受けるのは、繰り返しの `tag` / `not_tag` を AND 条件として
    // 残すため (HashMap では重複キーが潰れる)。
    let request = match ExternalListRequest::from_pairs(&params) {
        Ok(request) => request,
        Err(error_value) => return application_error(error_value),
    };
    let hidden = crate::native::hidden::load().unwrap_or_default();
    let mut reads = state.services.content.read_scope("read-api-list");
    let result = state.services.external_api.list(&mut reads, &request, Some(hidden)).await;
    let response = match result {
        Ok(list) => Json(list.to_json()).into_response(),
        Err(error_value) => application_error(error_value),
    };
    super::novels::leased_response(response, reads)
}

pub async fn novel(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let mut reads = state.services.content.read_scope("read-api-novel");
    let result = state.services.external_api.novel(&mut reads, id).await;
    let response = match result {
        Ok(novel) => Json(novel).into_response(),
        Err(error_value) => application_error(error_value),
    };
    super::novels::leased_response(response, reads)
}

pub async fn epub(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    let mut reads = state.services.content.read_scope("read-api-epub");
    let record = match state.services.content.read_record(&mut reads, NovelId(id)).await {
        Ok(Some(record)) => record,
        Ok(None) => { let _ = reads.release_all().await; return error(StatusCode::NOT_FOUND, "not_found", "Novel not found"); }
        Err(error_value) => { let _ = reads.release_all().await; return application_error(error_value); }
    };
    let novel_dir = match crate::db::with_database(|db| {
        super::safe_existing_novel_dir(db.archive_root(), &record)
            .map_err(crate::error::NarouError::Database)
    }) {
        Ok(dir) => dir,
        Err(error_value) => {
            let _ = reads.release_all().await;
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                &error_value.to_string(),
            );
        }
    };
    let response = match super::novels::serve_epub(&state, &mut reads, id, &record, &novel_dir).await {
        Ok(response) => response,
        Err((status, message)) => error(status, super::novels::epub_error_code(status, &message), &message),
    };
    super::novels::leased_response(response, reads)
}

/// Browser EPUB conversion plan. Authentication and CORS remain the read-API
/// middleware's; the native plan builder applies the fresh
/// `convert.browser-epub` setting, S3 presigning and engine lookup.
pub async fn browser_epub_plan(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let origin = super::public_request_origin(&headers, &state);
    match crate::native::browser_epub_plan::plan_response_for_web(&state, id, &origin).await {
        Ok(plan) => {
            let mut response = Json(plan).into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(error_value) => application_error(error_value),
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn repeated_query_keys_survive_vec_pair_extraction() {
        // `tag` の繰り返しは AND 条件なので、HashMap へ潰れないことを固定する。
        let uri = "/api/read/v1/novels?tag=sf&tag=%E6%81%8B%E6%84%9B%7C%E3%83%A9%E3%83%96%E3%82%B3%E3%83%A1&not_tag=r15&limit=all"
            .parse::<axum::http::Uri>()
            .unwrap();
        let axum::extract::Query(pairs): axum::extract::Query<Vec<(String, String)>> =
            axum::extract::Query::try_from_uri(&uri).unwrap();
        assert_eq!(
            pairs,
            vec![
                ("tag".to_string(), "sf".to_string()),
                ("tag".to_string(), "恋愛|ラブコメ".to_string()),
                ("not_tag".to_string(), "r15".to_string()),
                ("limit".to_string(), "all".to_string()),
            ]
        );
    }
}
