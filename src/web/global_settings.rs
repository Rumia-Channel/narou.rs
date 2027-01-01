//! `GET/POST /api/global_setting`。JSON の組み立ては
//! [`crate::application::settings_view`] にあり、Worker と同じものを使う。

use axum::{extract::State, http::StatusCode, response::{IntoResponse, Json, Response}};
use serde_json::Value;

use crate::application::settings_view;
use crate::application::SettingsEffect;
use crate::converter::device::embedded_epub_engine_unavailable_message;
use crate::setting_core::SettingScope;

use super::AppState;
use super::settings_restrictions::{
    positive_integer_json_setting, positive_integer_yaml_setting, restriction_for,
    RuntimeCapabilities,
};

fn current_runtime_capabilities() -> RuntimeCapabilities {
    let sqlite_storage = crate::db::inventory::Inventory::with_default_root()
        .ok()
        .is_some_and(|inventory| {
            !crate::native::sqlite::state::legacy_yaml_active()
                && crate::native::sqlite::state::read_mode(&inventory.root_dir().join(".narou"))
                    == crate::native::sqlite::state::StorageMode::Sqlite
        });
    RuntimeCapabilities {
        container: crate::version::is_container_runtime(),
        server_profile: crate::server_profile::is_server(),
        content_s3: crate::native::s3::content_in_s3(),
        asset_s3: crate::native::s3::illustrations_in_s3(),
        sqlite_storage,
        embedded_epub_engine: cfg!(feature = "lite"),
        browser_epub_engine: cfg!(feature = "lite")
            && crate::web::frontend::browser_epub_engine_available(),
        external_aozora_available: crate::version::aozoraepub3_jar_path().is_some(),
    }
}

fn download_parallel_configured_in_view(view: &Value) -> bool {
    view.get("settings")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("name").and_then(Value::as_str) == Some("download.parallel"))
        })
        .and_then(|item| item.get("value"))
        .is_some_and(positive_integer_json_setting)
}

/// `GET /api/global_setting` の項目に、実行構成から変更できない理由を付ける。
fn apply_settings_restrictions(
    view: &mut Value,
    caps: &RuntimeCapabilities,
    download_parallel_configured: bool,
    env: &dyn Fn(&str) -> Option<String>,
) {
    let Some(items) = view.get_mut("settings").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if let Some(restriction) = restriction_for(name, caps, download_parallel_configured, env) {
            item["ineffective"] = serde_json::json!(true);
            item["ineffective_note"] = serde_json::json!(restriction.note);
            item["ineffective_label"] = serde_json::json!(restriction.label);
            item["requires_restart"] = serde_json::json!(false);
            continue;
        }
        // 通常版 (非 GPL) では組み込み EPUB エンジンが無いため、選べないことを
        // 選択肢と説明に明示する。既存値が lite のままでも設定画面は壊さない。
        if name == "convert.epub-engine" && !caps.embedded_epub_engine {
            let keys = item.get("select_keys").and_then(Value::as_array).cloned();
            if let (Some(keys), Some(summaries)) = (
                keys,
                item.get_mut("select_summaries")
                    .and_then(Value::as_array_mut),
            ) {
                for (key, summary) in keys.iter().zip(summaries.iter_mut()) {
                    if key.as_str() == Some("lite") {
                        *summary =
                            serde_json::json!("組み込み (このビルドでは利用不可・GPL 版が必要)");
                    }
                }
            }
            if let Some(help) = item.get("help").and_then(Value::as_str) {
                item["help"] = serde_json::json!(format!(
                    "{help}\n※ {}",
                    embedded_epub_engine_unavailable_message()
                ));
            }
        }
    }
}

fn rejected_restricted_changes(
    body: &Value,
    caps: &RuntimeCapabilities,
    download_parallel_configured: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let Some(changes) = settings_view::parse_changes(body) else {
        return Vec::new();
    };
    changes
        .into_iter()
        .filter_map(|(name, _)| {
            restriction_for(&name, caps, download_parallel_configured, env).map(|_| name)
        })
        .collect()
}

fn rejected_unsupported_epub_engine(
    body: &Value,
    caps: &RuntimeCapabilities,
    current_engine: Option<&str>,
) -> Option<String> {
    if caps.embedded_epub_engine {
        return None;
    }
    let selected = settings_view::parse_changes(body)?
        .into_iter()
        .find(|(name, _)| name == "convert.epub-engine")
        .and_then(|(_, value)| value.as_str().map(str::to_owned))?
        .trim()
        .to_ascii_lowercase();
    if !matches!(selected.as_str(), "lite" | "builtin") {
        return None;
    }
    // 通常版へ切り替えた環境では UI が全項目を再送信するため、
    // 既存値がすでに lite のときは別設定の保存を阻塞しない。
    let current = current_engine.unwrap_or("").trim().to_ascii_lowercase();
    if matches!(current.as_str(), "lite" | "builtin") {
        return None;
    }
    Some(format!(
        "convert.epub-engine に組み込み (lite) は指定できません。{}",
        embedded_epub_engine_unavailable_message()
    ))
}

/// 保存後の `download.parallel` が `update.max-parallel-domains` を遮蔽するか。
/// 同じリクエストで両方を変更する場合は保存後の値で判定する。
fn download_parallel_configured_for_save(body: &Value, stored: bool) -> bool {
    settings_view::parse_changes(body)
        .and_then(|changes| {
            changes
                .into_iter()
                .find(|(name, _)| name == "download.parallel")
                .map(|(_, value)| value)
        })
        .map_or(stored, |value| positive_integer_json_setting(&value))
}

/// GET /api/global_setting — 設定一覧（タブ・項目メタデータ・置換設定）
pub async fn get_global_settings(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let mut view = settings_view::load_view(&state.services.settings).await;
    let caps = current_runtime_capabilities();
    let download_parallel_configured = download_parallel_configured_in_view(&view);
    apply_settings_restrictions(
        &mut view,
        &caps,
        download_parallel_configured,
        &|variable| std::env::var(variable).ok(),
    );
    Json(view)
}

/// POST /api/server_security/reload — `server-*` 設定を即時に再適用する。
///
/// `narou setting` で設定を変えたときに、CLI 側からこの API を呼ぶと
/// サーバ側の許可ホストと WebSocket の Origin 許可リストをすぐ反映する。
/// 反映までの待ち時間を 30 秒のポーリングに依存させないため。
///
/// 内部制御トークン (`x-narou-internal-token`) を要求する — 外部から
/// 許可ホストを書き換えられないようにするため。
pub async fn reload_server_security(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> (StatusCode, Json<serde_json::Value>) {
    if !super::internal_control_token_matches(&headers, &state) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "success": false,
                "message": "internal control token required",
            })),
        );
    }
    match state.reload_server_security() {
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": true,
                "message": "サーバー設定を再適用しました",
            })),
        ),
        Err(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "success": false,
                "message": message,
            })),
        ),
    }
}

/// POST /api/global_setting — 設定と置換設定の保存
pub async fn save_global_settings(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let caps = current_runtime_capabilities();
    let stored_download_parallel_configured = state
        .services
        .settings
        .get_raw(SettingScope::Local, "download.parallel")
        .await
        .ok()
        .flatten()
        .is_some_and(|value| positive_integer_yaml_setting(&value));
    let download_parallel_configured =
        download_parallel_configured_for_save(&body, stored_download_parallel_configured);
    let rejected = rejected_restricted_changes(
        &body,
        &caps,
        download_parallel_configured,
        &|variable| std::env::var(variable).ok(),
    );
    if !rejected.is_empty() {
        return (StatusCode::OK, Json(serde_json::json!({
            "success": false,
            "conflict": false,
            "message": format!(
                "この設定は現在の環境では変更できません: {}",
                rejected.join(", ")
            ),
        }))).into_response();
    }
    let mut current_engine = state
        .services
        .settings
        .get_raw(SettingScope::Local, "convert.epub-engine")
        .await
        .ok()
        .flatten();
    if current_engine.is_none() {
        current_engine = state
            .services
            .settings
            .get_raw(SettingScope::Global, "convert.epub-engine")
            .await
            .ok()
            .flatten();
    }
    if let Some(message) = rejected_unsupported_epub_engine(
        &body,
        &caps,
        current_engine.as_ref().and_then(serde_yaml::Value::as_str),
    ) {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": false,
                "conflict": false,
                "message": message,
            })),
        )
            .into_response();
    }
    let result = match settings_view::apply_save(&state.services.settings, &body).await {
        Ok(result) => result,
        Err(error) => {
            let conflict = matches!(&error, crate::application::ApplicationError::Conflict(_));
            return (if conflict { StatusCode::CONFLICT } else { StatusCode::OK }, Json(serde_json::json!({
                "success": false,
                "conflict": conflict,
                "message": error.to_string(),
            }))).into_response();
        }
    };
    let effects = &result.effects;
    let mut response = settings_view::save_response(&result);
    response["reboot"] = serde_json::json!(false);
    response["requires_restart"] = serde_json::json!(effects.contains(&SettingsEffect::StorageRestartRequired));

    if effects
        .iter()
        .any(|effect| matches!(effect, SettingsEffect::AutoScheduleChanged))
    {
        let started = crate::web::scheduler::start_or_restart_auto_update_scheduler(
            state.services.scheduler.clone(),
            state.queue.clone(),
            state.running_jobs.clone(),
            state.push_server.clone(),
            &state.auto_update_scheduler,
        );
        let message = if started {
            "自動アップデートスケジューラーを更新しました"
        } else {
            "自動アップデートスケジューラーを停止しました"
        };
        state.push_server.broadcast_echo(message, "stdout");
    }
    if effects
        .iter()
        .any(|effect| matches!(effect, SettingsEffect::WebuiConfigChanged))
    {
        state.push_server.broadcast_event("webui.config.reload", "");
    }
    if effects
        .iter()
        .any(|effect| matches!(effect, SettingsEffect::ServerSecurityChanged))
    {
        match state.reload_server_security() {
            Ok(_) => state
                .push_server
                .broadcast_echo("サーバー設定を再適用しました", "stdout"),
            Err(message) => state.push_server.broadcast_echo(
                &format!("サーバー設定の再適用に失敗しました: {message}"),
                "stdout",
            ),
        }
    }

    if result.failure.is_none() && effects.contains(&SettingsEffect::StorageRestartRequired) {
        match super::jobs::schedule_server_reboot(state.clone()).await {
            Ok(()) => {
                state.push_server.broadcast_event("reboot", "");
                response["reboot"] = serde_json::json!(true);
                response["message"] = serde_json::json!(crate::native::application::STORAGE_RESTART_REQUIRED_NOTE);
            }
            Err(error) => {
                response["message"] = serde_json::json!(
                    format!("設定を保存しました。再起動の開始に失敗したため手動で再起動してください: {error}")
                );
            }
        }
    }
    let status = if response["conflict"] == true { StatusCode::CONFLICT } else { StatusCode::OK };
    (status, Json(response)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    fn test_caps(container: bool) -> RuntimeCapabilities {
        RuntimeCapabilities {
            container,
            server_profile: false,
            content_s3: false,
            asset_s3: false,
            sqlite_storage: true,
            embedded_epub_engine: true,
            browser_epub_engine: true,
            external_aozora_available: false,
        }
    }

    #[test]
    fn view_marks_locked_items_and_keeps_reason() {
        let mut view = serde_json::json!({
            "settings": [
                {"name": "server-port", "requires_restart": true},
                {"name": "update.interval"},
                {"name": "self-update.variant"}
            ]
        });
        let env = env_map(&[("NAROU_RS_PORT", "8080")]);
        apply_settings_restrictions(&mut view, &test_caps(true), false, &env);
        let items = view["settings"].as_array().unwrap();
        assert_eq!(items[0]["ineffective"], true);
        assert_eq!(items[0]["ineffective_label"], "環境変数で固定");
        assert!(items[0]["ineffective_note"].as_str().unwrap().contains("NAROU_RS_PORT"));
        assert_eq!(items[0]["requires_restart"], false);
        assert!(items[1].get("ineffective").is_none());
        assert_eq!(items[2]["ineffective"], true);
    }

    #[test]
    fn locked_setting_changes_are_rejected_before_save() {
        let env = env_map(&[("NAROU_RS_PORT", "8080")]);
        let body = serde_json::json!({
            "settings": {"server-port": 9999, "update.interval": 3.0}
        });
        assert_eq!(rejected_restricted_changes(&body, &test_caps(true), false, &env), vec!["server-port"]);
        assert_eq!(rejected_restricted_changes(&body, &test_caps(false), false, &env), vec!["server-port"]);
    }

    #[test]
    fn download_parallel_view_value_detects_shadowing() {
        let view = serde_json::json!({
            "settings": [{"name": "download.parallel", "value": "2"}]
        });
        assert!(download_parallel_configured_in_view(&view));
        let empty = serde_json::json!({"settings": [{"name": "download.parallel", "value": null}]});
        assert!(!download_parallel_configured_in_view(&empty));
    }

    #[test]
    fn save_uses_posted_download_parallel_to_decide_shadowing() {
        let enabling = serde_json::json!({"settings": {"download.parallel": 2}});
        assert!(download_parallel_configured_for_save(&enabling, false));
        let clearing = serde_json::json!({"settings": {"download.parallel": null}});
        assert!(!download_parallel_configured_for_save(&clearing, true));
        let unrelated = serde_json::json!({"settings": {"update.interval": 3.0}});
        assert!(!download_parallel_configured_for_save(&unrelated, false));
        assert!(download_parallel_configured_for_save(&unrelated, true));
    }

    #[test]
    fn standard_build_marks_lite_epub_engine_unavailable_in_view() {
        let mut view = serde_json::json!({
            "settings": [{
                "name": "convert.epub-engine",
                "value": "lite",
                "help": "EPUB 生成エンジンの選択",
                "select_keys": ["auto", "lite", "external"],
                "select_summaries": ["自動 (外部があれば外部)", "組み込み (AozoraEpub3_Lite)", "外部 AozoraEpub3"]
            }]
        });
        let caps = RuntimeCapabilities {
            embedded_epub_engine: false,
            browser_epub_engine: false,
            ..test_caps(false)
        };
        apply_settings_restrictions(&mut view, &caps, false, &env_map(&[]));
        let item = &view["settings"][0];
        assert!(
            item["select_summaries"][1]
                .as_str()
                .unwrap()
                .contains("GPL 版")
        );
        assert!(item["help"].as_str().unwrap().contains("GPL 版"));
        assert!(item.get("ineffective").is_none());
    }

    #[test]
    fn standard_build_rejects_new_lite_epub_engine_value() {
        let caps = RuntimeCapabilities {
            embedded_epub_engine: false,
            browser_epub_engine: false,
            ..test_caps(false)
        };
        let body = serde_json::json!({"settings": {"convert.epub-engine": "lite"}});
        let message = rejected_unsupported_epub_engine(&body, &caps, Some("auto")).unwrap();
        assert!(message.contains("GPL 版"), "{message}");
        assert!(message.contains("self-update.variant=gpl"), "{message}");
        assert!(rejected_unsupported_epub_engine(&body, &test_caps(false), Some("auto")).is_none());
        let auto = serde_json::json!({"settings": {"convert.epub-engine": "auto"}});
        assert!(rejected_unsupported_epub_engine(&auto, &caps, Some("auto")).is_none());
    }

    #[test]
    fn standard_build_keeps_existing_lite_epub_engine_value_when_saving_other_settings() {
        let caps = RuntimeCapabilities {
            embedded_epub_engine: false,
            browser_epub_engine: false,
            ..test_caps(false)
        };
        let body = serde_json::json!({
            "settings": {"convert.epub-engine": "lite", "update.interval": 3.0}
        });
        assert!(rejected_unsupported_epub_engine(&body, &caps, Some("lite")).is_none());
    }

    #[cfg(not(feature = "lite"))]
    #[tokio::test]
    async fn standard_build_http_api_guides_and_rejects_lite() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut state = crate::web::tests::test_state();
        state.port = listener.local_addr().unwrap().port();
        let router = crate::web::create_router(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{}", state.port);

        let view_response = client
            .get(format!("{base}/api/global_setting"))
            .header("Authorization", "Basic dXNlcjpwYXNz")
            .send()
            .await
            .unwrap();
        let view: Value = serde_json::from_str(&view_response.text().await.unwrap()).unwrap();
        let item = view["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "convert.epub-engine")
            .unwrap();
        assert!(
            item["select_summaries"][1]
                .as_str()
                .unwrap()
                .contains("GPL 版")
        );
        assert!(
            item["help"]
                .as_str()
                .unwrap()
                .contains("self-update.variant=gpl")
        );

        let rejected_response = client
            .post(format!("{base}/api/global_setting"))
            .header("Authorization", "Basic dXNlcjpwYXNz")
            .header("Origin", &base)
            .header("Content-Type", "application/json")
            .body(serde_json::json!({"settings": {"convert.epub-engine": "lite"}}).to_string())
            .send()
            .await
            .unwrap();
        let rejected_status = rejected_response.status();
        let rejected_text = rejected_response.text().await.unwrap();
        assert_eq!(rejected_status, reqwest::StatusCode::OK, "{rejected_text}");
        let rejected: Value = serde_json::from_str(&rejected_text)
            .unwrap_or_else(|error| panic!("invalid response ({error}): {rejected_text}"));
        assert_eq!(rejected["success"], false);
        assert!(
            rejected["message"]
                .as_str()
                .unwrap()
                .contains("self-update.variant=gpl"),
            "{rejected}"
        );

        server.abort();
    }
}
