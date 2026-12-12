//! EPUB 話順の Web API。
//!
//! `GET /api/novels/{id}/epub_order` は現在の並び (`EpubOrderView`) を
//! そのまま JSON で返す。`POST` は `{revision, order:[...]}` (元位置
//! 1 始まりの全件列挙) か `{revision, reset:true}` を受けて更新後の
//! ビューを返す。revision がずれていれば 409 (楽観排他)。

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Json,
};

use crate::application::epub_order::{EpubOrderRequest, EpubOrderView};

use super::AppState;
use super::state::IdPath;

fn map_application_error(error: crate::application::ApplicationError) -> (StatusCode, String) {
    let (status, _) = crate::application::external_api::http_error(&error);
    (
        StatusCode::from_u16(status).expect("application status"),
        error.message().to_owned(),
    )
}

pub async fn get_epub_order(
    State(state): State<AppState>,
    Path(IdPath { id }): Path<IdPath>,
) -> Result<Json<EpubOrderView>, (StatusCode, String)> {
    state
        .services
        .epub_order(id, None)
        .await
        .map(Json)
        .map_err(map_application_error)
}

pub async fn post_epub_order(
    State(state): State<AppState>,
    Path(IdPath { id }): Path<IdPath>,
    Json(body): Json<EpubOrderRequest>,
) -> Result<Json<EpubOrderView>, (StatusCode, String)> {
    state
        .services
        .epub_order(id, Some(body))
        .await
        .map(Json)
        .map_err(map_application_error)
}
