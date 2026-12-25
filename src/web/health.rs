//! 軽量な運用ヘルスチェック (`/healthz`, `/readyz`, `/version`)。
//!
//! これらは認証・S3 アクセスを必要としない監視用エンドポイント。`/healthz`
//! はプロセスが応答できることだけを示し、`/readyz` は起動完了と SQLite の
//! 直近の構成失敗だけを確認する (呼び出すたびに S3 へアクセスしない)。
//! 秘密情報や署名付き URL は一切返さない。

use std::sync::atomic::{AtomicU8, Ordering};

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

const READINESS_UNKNOWN: u8 = 0;
const READINESS_READY: u8 = 1;
const READINESS_NOT_READY: u8 = 2;

static READINESS: AtomicU8 = AtomicU8::new(READINESS_UNKNOWN);

/// サーバーの listen / 初期化が完了し、リクエストを受け付けられる状態。
pub fn mark_ready() {
    READINESS.store(READINESS_READY, Ordering::Release);
}

/// 起動前、または graceful shutdown 開始後。
pub fn mark_not_ready() {
    READINESS.store(READINESS_NOT_READY, Ordering::Release);
}

fn no_store_json(status: StatusCode, value: serde_json::Value) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /healthz`: liveness。DB / S3 / ファイルシステムへアクセスしない。
pub async fn healthz() -> Response {
    no_store_json(
        StatusCode::OK,
        serde_json::json!({ "status": "ok", "service": "narou_rs" }),
    )
}

/// `GET /readyz`: readiness。起動状態と SQLite の構成失敗のみを確認する。
pub async fn readyz() -> Response {
    let state = READINESS.load(Ordering::Acquire);
    let configured_failure = crate::native::sqlite::state::current_configured_failure();
    let ready = state != READINESS_NOT_READY && configured_failure.is_none();
    if ready {
        no_store_json(
            StatusCode::OK,
            serde_json::json!({
                "status": "ready",
                "service": "narou_rs",
                "profile": crate::server_profile::profile().as_str(),
            }),
        )
    } else {
        let reason = if configured_failure.is_some() {
            "storage_unavailable"
        } else {
            "shutting_down"
        };
        no_store_json(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({
                "status": "not_ready",
                "service": "narou_rs",
                "reason": reason,
            }),
        )
    }
}

/// `GET /version`: ビルドと実行プロファイルの機械可読な情報。
pub async fn version() -> Response {
    let info = crate::version::version_info();
    no_store_json(
        StatusCode::OK,
        serde_json::json!({
            "name": "narou.rs",
            "version": crate::version::VERSION,
            "version_string": info.version,
            "profile": crate::server_profile::profile().as_str(),
            "build_variant": crate::version::BUILD_VARIANT,
            "release_build": crate::version::IS_RELEASE_BUILD,
            "local_build": info.local_build,
            "container": info.container,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        }),
    )
}
