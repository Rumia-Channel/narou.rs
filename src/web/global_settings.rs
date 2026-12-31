//! `GET/POST /api/global_setting`。JSON の組み立ては
//! [`crate::application::settings_view`] にあり、Worker と同じものを使う。

use axum::{extract::State, http::StatusCode, response::{IntoResponse, Json, Response}};

use crate::application::settings_view;
use crate::application::SettingsEffect;

use super::AppState;

/// コンテナ環境で無効表示にするときの見出し。
const CONTAINER_INEFFECTIVE_LABEL: &str = "コンテナでは変更不可";

/// 環境変数が優先されるため Web UI から変更しても効かない設定。
/// (設定名, 優先される環境変数)
const ENV_OVERRIDDEN_SETTINGS: &[(&str, &str)] = &[
    ("server-profile", crate::server_profile::PROFILE_ENV),
    ("server-bind", crate::server_profile::BIND_ENV),
    ("server-port", crate::server_profile::PORT_ENV),
    ("server-ws-port", crate::server_profile::WS_PORT_ENV),
    ("cache.dir", crate::server_profile::CACHE_DIR_ENV),
    ("cache.max-bytes", crate::server_profile::CACHE_MAX_BYTES_ENV),
    ("tmp.dir", crate::server_profile::TMP_DIR_ENV),
    ("logging.level", crate::server_profile::LOG_LEVEL_ENV),
    ("download.parallel", crate::server_profile::DOWNLOAD_PARALLEL_ENV),
    ("convert.parallel", crate::server_profile::CONVERT_PARALLEL_ENV),
];

/// 値の有無にかかわらず環境変数が存在すれば設定より優先される項目。
const ENV_FLAG_OVERRIDDEN_SETTINGS: &[(&str, &str)] = &[
    ("convert.keep-txt", "NAROU_RS_KEEP_TXT"),
    ("convert.section-cache", "NAROU_RS_SECTION_CACHE"),
    ("sqlite.mirror-files", "NAROU_RS_MIRROR_FILES"),
];

fn env_nonempty(env: &dyn Fn(&str) -> Option<String>, name: &str) -> bool {
    env(name).is_some_and(|value| !value.trim().is_empty())
}

fn env_bool(value: &str) -> Option<bool> {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// コンテナ環境で Web UI から変更できない設定の理由。
/// 環境変数で値が固定されている項目と、コンテナでは実行経路が無い
/// セルフアップデート設定を対象にする。
fn container_setting_lock_reason(
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
    is_container: bool,
) -> Option<String> {
    if !is_container {
        return None;
    }
    if let Some((_, variable)) = ENV_OVERRIDDEN_SETTINGS.iter().find(|(setting, _)| *setting == name) {
        if env_nonempty(env, variable) {
            return Some(format!(
                "環境変数 {variable} で固定されているため、Web UI からは変更できません"
            ));
        }
        return None;
    }
    if let Some((_, variable)) = ENV_FLAG_OVERRIDDEN_SETTINGS
        .iter()
        .find(|(setting, _)| *setting == name)
        && env(variable).is_some()
    {
        return Some(format!(
            "環境変数 {variable} で固定されているため、Web UI からは変更できません"
        ));
    }
    match name {
        "convert.epub-engine" => env("NAROU_RS_EPUB_ENGINE")
            .filter(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "auto" | "lite" | "builtin" | "external" | "java"
                )
            })
            .map(|_| {
                "環境変数 NAROU_RS_EPUB_ENGINE で固定されているため、Web UI からは変更できません"
                    .to_string()
            }),
        "server-basic-auth.enable" | "server-basic-auth.user" | "server-basic-auth.password" => {
            let variable = if env_nonempty(env, "NAROU_WEB_PASSWORD") {
                Some("NAROU_WEB_PASSWORD")
            } else if env_nonempty(env, "NAROU_WEB_PASSWORD_FILE") {
                Some("NAROU_WEB_PASSWORD_FILE")
            } else {
                None
            }?;
            Some(format!(
                "環境変数 {variable} で Basic 認証が設定されているため、Web UI からは変更できません"
            ))
        }
        "server-basic-auth.require-for-external-bind" => env("NAROU_ALLOW_NO_PASSWORD")
            .as_deref()
            .and_then(env_bool)
            .is_some_and(|value| value)
            .then(|| {
                "環境変数 NAROU_ALLOW_NO_PASSWORD が設定されているため、Web UI からは変更できません".to_string()
            }),
        "download.browser-token" => env("NAROU_RS_BROWSER_TOKEN")
            .as_deref()
            .and_then(env_bool)
            .is_some()
            .then(|| {
                "環境変数 NAROU_RS_BROWSER_TOKEN が設定されているため、Web UI からは変更できません".to_string()
            }),
        "self-update.variant" => Some(
            "コンテナ環境では自動アップデートを実行できないため、この設定は変更しても効きません".to_string(),
        ),
        _ => None,
    }
}

/// `GET /api/global_setting` の項目に、コンテナ環境では変更できない理由を付ける。
fn apply_container_ineffective(
    view: &mut serde_json::Value,
    is_container: bool,
    env: &dyn Fn(&str) -> Option<String>,
) {
    let Some(items) = view.get_mut("settings").and_then(serde_json::Value::as_array_mut) else {
        return;
    };
    for item in items {
        let Some(name) = item.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(reason) = container_setting_lock_reason(name, env, is_container) else {
            continue;
        };
        item["ineffective"] = serde_json::json!(true);
        item["ineffective_note"] = serde_json::json!(reason);
        item["ineffective_label"] = serde_json::json!(CONTAINER_INEFFECTIVE_LABEL);
        item["requires_restart"] = serde_json::json!(false);
    }
}

fn mark_container_ineffective(view: &mut serde_json::Value) {
    apply_container_ineffective(
        view,
        crate::version::is_container_runtime(),
        &|variable| std::env::var(variable).ok(),
    );
}

fn rejected_container_changes(
    body: &serde_json::Value,
    is_container: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let Some(changes) = settings_view::parse_changes(body) else {
        return Vec::new();
    };
    changes
        .into_iter()
        .filter_map(|(name, _)| {
            container_setting_lock_reason(&name, env, is_container)
                .map(|_| name)
        })
        .collect()
}

/// GET /api/global_setting — 設定一覧（タブ・項目メタデータ・置換設定）
pub async fn get_global_settings(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let mut view = settings_view::load_view(&state.services.settings).await;
    mark_container_ineffective(&mut view);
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
    let rejected = rejected_container_changes(
        &body,
        crate::version::is_container_runtime(),
        &|variable| std::env::var(variable).ok(),
    );
    if !rejected.is_empty() {
        return (StatusCode::OK, Json(serde_json::json!({
            "success": false,
            "conflict": false,
            "message": format!(
                "この設定はコンテナ環境では変更できません: {}",
                rejected.join(", ")
            ),
        }))).into_response();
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

    #[test]
    fn container_env_locked_settings_are_marked_ineffective() {
        let env = env_map(&[
            ("NAROU_RS_PROFILE", "server"),
            ("NAROU_RS_BIND", "0.0.0.0"),
            ("NAROU_RS_PORT", "8080"),
            ("NAROU_RS_CACHE_DIR", "/cache"),
            ("NAROU_RS_TMP_DIR", "/tmp"),
            ("NAROU_RS_DOWNLOAD_PARALLEL", "2"),
            ("NAROU_RS_KEEP_TXT", "0"),
            ("NAROU_WEB_PASSWORD", "secret"),
            ("NAROU_ALLOW_NO_PASSWORD", "1"),
            ("NAROU_RS_BROWSER_TOKEN", "false"),
        ]);
        for name in [
            "server-profile",
            "server-bind",
            "server-port",
            "cache.dir",
            "tmp.dir",
            "download.parallel",
            "convert.keep-txt",
            "server-basic-auth.enable",
            "server-basic-auth.user",
            "server-basic-auth.password",
            "server-basic-auth.require-for-external-bind",
            "download.browser-token",
            "self-update.variant",
        ] {
            let reason = container_setting_lock_reason(name, &env, true)
                .unwrap_or_else(|| panic!("{name} must be locked in container"));
            assert!(reason.contains("変更できません") || reason.contains("効きません"), "{name}: {reason}");
        }
        for name in ["update.interval", "download.interval", "webui.theme", "logging"] {
            assert!(
                container_setting_lock_reason(name, &env, true).is_none(),
                "{name} must remain editable"
            );
        }
    }

    #[test]
    fn unset_env_and_non_container_runtime_do_not_lock_settings() {
        let empty = env_map(&[]);
        assert!(container_setting_lock_reason("server-port", &empty, true).is_none());
        assert!(container_setting_lock_reason("server-basic-auth.enable", &empty, true).is_none());
        let env = env_map(&[("NAROU_RS_PORT", "8080")]);
        assert!(container_setting_lock_reason("server-port", &env, false).is_none());
        assert!(container_setting_lock_reason("self-update.variant", &env, false).is_none());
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
        apply_container_ineffective(&mut view, true, &env);
        let items = view["settings"].as_array().unwrap();
        assert_eq!(items[0]["ineffective"], true);
        assert_eq!(items[0]["ineffective_label"], CONTAINER_INEFFECTIVE_LABEL);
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
        assert_eq!(rejected_container_changes(&body, true, &env), vec!["server-port"]);
        assert!(rejected_container_changes(&body, false, &env).is_empty());
    }
}
