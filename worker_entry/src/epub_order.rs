//! `/api/novels/{id}/epub_order` — EPUB の話順ビュー (GET) と更新 (POST)。
//!
//! native `src/web` の同名ルートと同じ契約を共有サービス
//! (`AppServices::epub_order`) で実現する:
//!
//! - `GET` — 現在の表示順 (`EpubOrderView`) をそのまま返す。
//! - `POST` — `{revision, order}` (原著位置 1..=N の完全な並べ替え) または
//!   `{revision, reset:true}` を受け、更新後のビューを返す。
//!
//! 順列の完全性や revision の鮮度といった検証はサービス側の責務。応答は
//! 成功時にビュー JSON をそのまま返し、失敗は `application_error_response`
//! の標準写像 (stale revision は 409 conflict) に流す。
//!
//! ルーティング: GET は読み取りだけ (`change: None` は sidecar を 1 回読む
//! だけで書き込まない) なので、配信 Worker も `worker_role::owns_request`
//! でローカル実行できる (`author_comments` と同じ扱い)。POST は常に
//! writer へ転送される。どちらも primary 束縛の services で処理するので
//! read-after-write が成り立つ。writer では GET を読み取り面
//! (`build_services`)、POST を更新面 (`build_mutation_services` = primary
//! 直行・キャッシュ無し) で組み立て、POST 応答は書き込み確定後のビューを
//! 返す。

use narou_rs::application::epub_order::EpubOrderRequest;
use worker::{Env, Method, Request, Response};

use crate::webui::{application_error_response, json_error};

/// `GET|HEAD|POST /api/novels/{id}/epub_order` (認証は `api_novel` が済ませる)。
///
/// `id` は通常・バーチャルどちらの作品でも novels の主キー。バーチャル
/// (`vs_<id>` 行) ではメンバー横断の話リストが並べ替えの対象になる。
pub async fn handle(mut req: Request, env: Env, id: i64) -> worker::Result<Response> {
    match req.method() {
        Method::Get | Method::Head => {
            let services = match crate::composition::build_services(&env).await {
                Ok(services) => services,
                Err(_) => return Response::error("Service unavailable", 503),
            };
            match services.epub_order(id, None).await {
                Ok(view) => Response::from_json(&view),
                Err(error) => application_error_response(&error),
            }
        }
        Method::Post => {
            let change: EpubOrderRequest = match req.json().await {
                Ok(change) => change,
                Err(_) => return json_error(400, "bad_request", Some("invalid JSON body")),
            };
            let services = match crate::composition::build_mutation_services(&env).await {
                Ok(services) => services,
                Err(_) => return Response::error("Service unavailable", 503),
            };
            match services.epub_order(id, Some(change)).await {
                Ok(view) => Response::from_json(&view),
                Err(error) => application_error_response(&error),
            }
        }
        _ => Response::error("Method Not Allowed", 405),
    }
}
