//! native の S3 互換ストレージ設定。
//!
//! 通常のローカル実行では `local_setting` の `s3.*` を先に見て、無ければ
//! 環境変数 (`S3_*` / `NAROU_RS_*`) を使う。コンテナ / サーバープロファイル
//! では環境変数を優先し、運用構成を保存済み設定で上書きできないようにする。
//!
//! 挿絵を S3 に置くかは `s3.asset-backend` (`local` | `s3`、環境変数
//! `NAROU_RS_ASSET_BACKEND`) で決める。`s3` を選んだのに接続情報が欠けて
//! いれば失敗させる (fail-closed)。黙ってローカル保存へ落とすと、利用者が
//! 気付かないままディスクを食い潰す。
//!
//! 本文・履歴素材・変換済みテキストの正本を S3 に置くかは
//! `s3.content-backend` (`sqlite` | `s3`、環境変数 `NAROU_RS_CONTENT_BACKEND`)
//! で決める。既定は `sqlite` (既存のローカル保存)。server profile
//! (`NAROU_RS_PROFILE=server` / `server-profile: server`) では、明示が無い
//! 限り挿絵と本文の両方を S3 に置く。`s3` を選んだのに接続情報が欠けている、
//! または SQLite 以外の保存方式と組み合わされた場合は失敗させる。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use sha2::{Digest, Sha256};

use crate::error::{NarouError, Result};
use crate::platform::http::{
    HttpClient, HttpMethod, HttpPacing, HttpRequest, HttpResponse, HttpStreamResponse,
};
use crate::platform::{PlatformFuture, S3Store, S3StoreConfig, SystemClock};

/// 挿絵の保存先を選ぶ設定 (`local` | `s3`)。既定は `local`
/// (server profile では `s3`)。
pub const ASSET_BACKEND_SETTING: &str = "s3.asset-backend";
/// 本文系コンテンツの正本を選ぶ設定 (`sqlite` | `s3`)。既定は `sqlite`
/// (server profile では `s3`)。
pub const CONTENT_BACKEND_SETTING: &str = "s3.content-backend";
/// S3 転送の 1 リクエスト上限秒数。
pub const TIMEOUT_SECONDS_SETTING: &str = "s3.timeout-seconds";
/// S3 転送の再試行回数 (初回試行を除く上限)。
pub const MAX_RETRIES_SETTING: &str = "s3.max-retries";
/// S3 転送で同時に開く接続の上限。
pub const MAX_CONNECTIONS_SETTING: &str = "s3.max-connections";

pub const CONTENT_BACKEND_ENV: &str = "NAROU_RS_CONTENT_BACKEND";
pub const ASSET_BACKEND_ENV: &str = "NAROU_RS_ASSET_BACKEND";
pub const TIMEOUT_SECONDS_ENV: &str = "NAROU_RS_S3_TIMEOUT_SECONDS";
pub const MAX_RETRIES_ENV: &str = "NAROU_RS_S3_MAX_RETRIES";
pub const MAX_CONNECTIONS_ENV: &str = "NAROU_RS_S3_MAX_CONNECTIONS";
/// Optional files containing S3 credential values. Used only when the local
/// setting and the direct environment variable for that credential are unset.
pub const ACCESS_KEY_ID_FILE_ENV: &str = "S3_ACCESS_KEY_ID_FILE";
pub const SECRET_ACCESS_KEY_FILE_ENV: &str = "S3_SECRET_ACCESS_KEY_FILE";

/// 本文系コンテンツの正本バックエンド。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentBackend {
    /// 従来どおり SQLite / ローカルオブジェクト (`objects` 等)。
    Sqlite,
    /// Worker 互換の `content_objects` + S3 `content/<nonce>.bin`。
    S3,
}

impl ContentBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::S3 => "s3",
        }
    }
}

/// 設定 (`s3.*`) → 環境変数 (`S3_*`) の順に値を解決する。
///
/// 空文字は未設定として扱う (コンテナの未設定変数がそのまま入るケース)。
fn choose_value(
    local: Option<String>,
    environment: impl FnOnce() -> Option<String>,
) -> (Option<String>, &'static str) {
    let nonempty = |value: String| {
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    if let Some(value) = local.and_then(nonempty) {
        return (Some(value), "local-setting");
    }
    match environment().and_then(nonempty) {
        Some(value) => (Some(value), "environment"),
        None => (None, "unset"),
    }
}

fn choose_value_env_first(
    local: Option<String>,
    environment: impl FnOnce() -> Option<String>,
) -> (Option<String>, &'static str) {
    let nonempty = |value: String| {
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    if let Some(value) = environment().and_then(nonempty) {
        return (Some(value), "environment");
    }
    match local.and_then(nonempty) {
        Some(value) => (Some(value), "local-setting"),
        None => (None, "unset"),
    }
}

/// コンテナ / サーバープロファイルでは環境変数で運用構成を固定する。
fn environment_takes_precedence() -> bool {
    crate::version::is_container_runtime() || crate::server_profile::is_server()
}

fn resolve_with_source(setting: &str, env: &str) -> (Option<String>, &'static str) {
    if environment_takes_precedence() {
        return choose_value_env_first(crate::compat::load_local_setting_string(setting), || {
            std::env::var(env).ok()
        });
    }
    choose_value(crate::compat::load_local_setting_string(setting), || {
        std::env::var(env).ok()
    })
}

fn resolve(setting: &str, env: &str) -> Option<String> {
    resolve_with_source(setting, env).0
}

/// Resolve one S3 credential: local setting, direct environment variable,
/// then an optional `*_FILE` path. File content is trimmed and bounded; read
/// failures are fail-closed errors and never fall back to local storage.
fn resolve_secret(
    setting: &str,
    env: &str,
    file_env: &str,
) -> Result<(Option<String>, &'static str)> {
    let nonempty = |value: String| {
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    if environment_takes_precedence() {
        if let Some(value) = std::env::var(env).ok().and_then(nonempty) {
            return Ok((Some(value), "environment"));
        }
        if let Some(value) = read_secret_file(file_env)? {
            return Ok((Some(value), "file"));
        }
        return Ok(
            match crate::compat::load_local_setting_string(setting).and_then(nonempty) {
                Some(value) => (Some(value), "local-setting"),
                None => (None, "unset"),
            },
        );
    }
    if let Some(value) = crate::compat::load_local_setting_string(setting).and_then(nonempty) {
        return Ok((Some(value), "local-setting"));
    }
    if let Some(value) = std::env::var(env).ok().and_then(nonempty) {
        return Ok((Some(value), "environment"));
    }
    if let Some(value) = read_secret_file(file_env)? {
        return Ok((Some(value), "file"));
    }
    Ok((None, "unset"))
}

fn read_secret_file(file_env: &str) -> Result<Option<String>> {
    let Some(path) = std::env::var(file_env)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    use std::io::Read as _;
    let file = std::fs::File::open(&path).map_err(|error| {
        NarouError::Platform(format!(
            "could not read {file_env} credential file: {error}"
        ))
    })?;
    let mut content = String::new();
    file.take(16 * 1024 + 1)
        .read_to_string(&mut content)
        .map_err(|error| {
            NarouError::Platform(format!(
                "could not read {file_env} credential file: {error}"
            ))
        })?;
    if content.len() > 16 * 1024 {
        return Err(NarouError::Platform(format!(
            "{file_env} credential file exceeds 16 KiB"
        )));
    }
    let value = content.trim().to_string();
    if value.is_empty() {
        return Err(NarouError::Platform(format!(
            "{file_env} credential file is empty"
        )));
    }
    Ok(Some(value))
}

/// 挿絵を S3 に置く構成か。
///
/// 明示値 (`s3.asset-backend` / `NAROU_RS_ASSET_BACKEND`) が無い場合は
/// server profile のときだけ S3 既定になる。local profile の既定は従来どおり
/// `local`。
pub fn illustrations_in_s3() -> bool {
    match resolve(ASSET_BACKEND_SETTING, ASSET_BACKEND_ENV) {
        Some(value) => value.eq_ignore_ascii_case("s3"),
        None => crate::server_profile::is_server(),
    }
}

/// 本文系コンテンツの正本バックエンドを解決する。
///
/// 明示値が `sqlite` / `s3` 以外なら fail-closed でエラーにする (黙って
/// ローカルへ落とさない)。明示が無い場合、server profile では `s3`、
/// local profile では `sqlite`。
pub fn content_backend_choice() -> Result<ContentBackend> {
    match resolve(CONTENT_BACKEND_SETTING, CONTENT_BACKEND_ENV) {
        Some(value) if value.eq_ignore_ascii_case("sqlite") => Ok(ContentBackend::Sqlite),
        Some(value) if value.eq_ignore_ascii_case("s3") => Ok(ContentBackend::S3),
        Some(value) => Err(NarouError::Platform(format!(
            "invalid {CONTENT_BACKEND_SETTING} value {value:?} (expected sqlite or s3)"
        ))),
        None if crate::server_profile::is_server() => Ok(ContentBackend::S3),
        None => Ok(ContentBackend::Sqlite),
    }
}

/// 本文系コンテンツを S3 に置く構成か (不正値は false、構築時に
/// content_backend_choice で fail-closed する)。
pub fn content_in_s3() -> bool {
    content_backend_choice().is_ok_and(|backend| backend == ContentBackend::S3)
}

/// S3 転送ポリシー。秘密情報は含まない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S3TransportPolicy {
    pub timeout_seconds: u64,
    pub max_retries: u32,
    pub max_connections: usize,
}

impl Default for S3TransportPolicy {
    fn default() -> Self {
        Self {
            timeout_seconds: crate::server_profile::DEFAULT_S3_TIMEOUT_SECONDS,
            max_retries: crate::server_profile::DEFAULT_S3_MAX_RETRIES,
            max_connections: crate::server_profile::DEFAULT_S3_MAX_CONNECTIONS,
        }
    }
}

fn policy_number(
    setting: &str,
    env: &str,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<u64> {
    let Some(raw) = resolve(setting, env) else {
        return Ok(default);
    };
    let value = raw.parse::<u64>().map_err(|_| {
        NarouError::Platform(format!(
            "{setting} ({env}) must be an integer between {} and {}",
            range.start(),
            range.end()
        ))
    })?;
    if !range.contains(&value) {
        return Err(NarouError::Platform(format!(
            "{setting} ({env}) must be an integer between {} and {}",
            range.start(),
            range.end()
        )));
    }
    Ok(value)
}

/// S3 転送の timeout / 再試行回数 / 同時接続上限を解決する。
///
/// 既定値は 60 秒 / 3 回 / 4 接続。範囲外・数値でない値は fail-closed で
/// エラーにする。エラーメッセージには設定値と許容範囲だけを含め、接続情報や
/// 資格情報は決して含めない。
pub fn transport_policy() -> Result<S3TransportPolicy> {
    let timeout_seconds = policy_number(
        TIMEOUT_SECONDS_SETTING,
        TIMEOUT_SECONDS_ENV,
        crate::server_profile::DEFAULT_S3_TIMEOUT_SECONDS,
        1..=3600,
    )?;
    let max_retries = policy_number(
        MAX_RETRIES_SETTING,
        MAX_RETRIES_ENV,
        u64::from(crate::server_profile::DEFAULT_S3_MAX_RETRIES),
        0..=10,
    )? as u32;
    let max_connections = policy_number(
        MAX_CONNECTIONS_SETTING,
        MAX_CONNECTIONS_ENV,
        crate::server_profile::DEFAULT_S3_MAX_CONNECTIONS as u64,
        1..=64,
    )? as usize;
    Ok(S3TransportPolicy {
        timeout_seconds,
        max_retries,
        max_connections,
    })
}

struct ResolvedConfig {
    config: S3StoreConfig,
    sources: (&'static str, &'static str),
}

/// S3 の接続情報を解決する。`s3.asset-backend=s3` でなければ `None`。
///
/// 値が欠けていてもここでは失敗させない (何が足りないかは
/// S3Store::new の検証が示す)。呼び出し側は `None` を「ローカル保存」と
/// 読む。
pub fn store_config() -> Option<S3StoreConfig> {
    resolved_config_for(illustrations_in_s3())
        .ok()
        .flatten()
        .map(|resolved| resolved.config)
}

fn resolved_config_for(enabled: bool) -> Result<Option<ResolvedConfig>> {
    if !enabled {
        return Ok(None);
    }
    let endpoint = resolve("s3.endpoint", "S3_ENDPOINT").unwrap_or_default();
    let bucket = resolve("s3.bucket", "S3_BUCKET").unwrap_or_default();
    let region = resolve("s3.region", "S3_REGION").unwrap_or_default();
    let prefix = resolve("s3.prefix", "S3_PREFIX").unwrap_or_default();
    let illustration_dedup = crate::native::sqlite::state::illustration_dedup_enabled();
    let (access_key_id, access_source) = resolve_secret(
        "s3.access-key-id",
        "S3_ACCESS_KEY_ID",
        ACCESS_KEY_ID_FILE_ENV,
    )?;
    let (secret_access_key, secret_source) = resolve_secret(
        "s3.secret-access-key",
        "S3_SECRET_ACCESS_KEY",
        SECRET_ACCESS_KEY_FILE_ENV,
    )?;
    Ok(Some(ResolvedConfig {
        config: S3StoreConfig {
            endpoint,
            bucket,
            region,
            prefix,
            illustration_dedup,
            access_key_id: access_key_id.unwrap_or_default(),
            secret_access_key: secret_access_key.unwrap_or_default(),
        },
        sources: (access_source, secret_source),
    }))
}

/// 同じ S3 設定で作られた複数の S3Store (挿絵用・本文用・エクスポート用) が
/// 同時接続枠を共有するためのセマフォ。キーは設定のハッシュで、資格情報や
/// endpoint の生値を保持しない。
type SharedLimiters = OnceLock<parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>>;

fn shared_limiter(
    policy: S3TransportPolicy,
    endpoint: &str,
    bucket: &str,
    prefix: &str,
    region: &str,
) -> Arc<tokio::sync::Semaphore> {
    static LIMITERS: SharedLimiters = OnceLock::new();
    let mut hash = Sha256::new();
    for value in [endpoint, bucket, prefix, region] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hash.update(policy.max_connections.to_be_bytes());
    hash.update(policy.timeout_seconds.to_be_bytes());
    hash.update(policy.max_retries.to_be_bytes());
    let key = hex::encode(hash.finalize());
    let limiters = LIMITERS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
    let mut limiters = limiters.lock();
    limiters
        .entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(policy.max_connections)))
        .clone()
}

/// S3 リクエストに timeout・上限付きリトライ・同時接続セマフォを課す
/// HttpClient ラッパー。S3Store 自体は変更しない。
#[derive(Clone)]
struct PolicyHttpClient {
    inner: Arc<dyn HttpClient>,
    timeout: Duration,
    max_retries: u32,
    permits: Arc<tokio::sync::Semaphore>,
}

impl PolicyHttpClient {
    fn new(
        inner: Arc<dyn HttpClient>,
        policy: S3TransportPolicy,
        permits: Arc<tokio::sync::Semaphore>,
    ) -> Self {
        Self {
            inner,
            timeout: Duration::from_secs(policy.timeout_seconds.max(1)),
            max_retries: policy.max_retries,
            permits,
        }
    }

    async fn acquire(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| NarouError::Platform("S3 transport concurrency limiter is closed".into()))
    }

    async fn with_timeout<F, T>(&self, future: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            match tokio::time::timeout(self.timeout, future).await {
                Ok(result) => result,
                Err(_) => Err(NarouError::Platform(format!(
                    "S3 transport request timed out after {} seconds",
                    self.timeout.as_secs()
                ))),
            }
        } else {
            future.await
        }
    }

    fn retryable_method(method: HttpMethod) -> bool {
        // POST (multipart initiate/complete) is never retried automatically;
        // S3 GET/PUT/DELETE are idempotent for the signed object key or upload part.
        matches!(
            method,
            HttpMethod::Get | HttpMethod::Put | HttpMethod::Delete
        )
    }

    fn retryable_status(status: u16) -> bool {
        matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
    }

    async fn backoff(&self, attempt: u32) {
        let delay = Duration::from_millis(50u64.saturating_mul(1u64 << attempt.min(4)));
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::time::sleep(delay).await;
        }
    }

    async fn send_with_retries(&self, request: HttpRequest) -> Result<HttpResponse> {
        let mut attempt = 0u32;
        loop {
            let permit = self.acquire().await?;
            let result = self.with_timeout(self.inner.send(request.clone())).await;
            drop(permit);
            let retry = attempt < self.max_retries
                && Self::retryable_method(request.method)
                && match &result {
                    Ok(response) => Self::retryable_status(response.status),
                    Err(_) => true,
                };
            if !retry {
                return result;
            }
            attempt += 1;
            self.backoff(attempt).await;
        }
    }

    async fn open_stream(
        &self,
        request: &HttpRequest,
    ) -> Result<(HttpStreamResponse, tokio::sync::OwnedSemaphorePermit)> {
        let mut attempt = 0u32;
        loop {
            let permit = self.acquire().await?;
            let result = self
                .with_timeout(self.inner.send_stream(request.clone()))
                .await;
            let retry = attempt < self.max_retries
                && Self::retryable_method(request.method)
                && match &result {
                    Ok(response) => Self::retryable_status(response.status),
                    Err(_) => true,
                };
            if !retry {
                return result.map(|response| (response, permit));
            }
            drop(permit);
            attempt += 1;
            self.backoff(attempt).await;
        }
    }

    fn bounded_stream(
        &self,
        response: HttpStreamResponse,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> HttpStreamResponse {
        let timeout = self.timeout;
        let body = response.body;
        let wrapped = Box::pin(futures::stream::unfold(
            Some((body, permit)),
            move |state| async move {
                let (mut body, permit) = state?;
                let next = if tokio::runtime::Handle::try_current().is_ok() {
                    match tokio::time::timeout(timeout, body.next()).await {
                        Ok(item) => item,
                        Err(_) => {
                            let error = Err(NarouError::Platform(format!(
                                "S3 transport response stream timed out after {} seconds",
                                timeout.as_secs()
                            )));
                            return Some((error, None));
                        }
                    }
                } else {
                    body.next().await
                };
                next.map(|item| (item, Some((body, permit))))
            },
        ));
        HttpStreamResponse {
            status: response.status,
            url: response.url,
            headers: response.headers,
            body: wrapped,
        }
    }
}

impl HttpClient for PolicyHttpClient {
    fn send<'a>(&'a self, request: HttpRequest) -> PlatformFuture<'a, Result<HttpResponse>> {
        Box::pin(self.send_with_retries(request))
    }

    fn send_stream<'a>(
        &'a self,
        request: HttpRequest,
    ) -> PlatformFuture<'a, Result<HttpStreamResponse>> {
        Box::pin(async move {
            let mut attempt = 0u32;
            loop {
                let result = self.open_stream(&request).await;
                let retry = attempt < self.max_retries
                    && Self::retryable_method(request.method)
                    && match &result {
                        Ok((response, _)) => Self::retryable_status(response.status),
                        Err(_) => true,
                    };
                if !retry {
                    let (response, permit) = result?;
                    return Ok(self.bounded_stream(response, permit));
                }
                attempt += 1;
                self.backoff(attempt).await;
            }
        })
    }

    fn send_stream_paced<'a>(
        &'a self,
        request: HttpRequest,
        pacing: HttpPacing<'a>,
    ) -> PlatformFuture<'a, Result<HttpStreamResponse>> {
        Box::pin(async move {
            pacing.limiter.acquire(pacing.scope).await?;
            let result = self.send_stream(request).await;
            pacing.limiter.complete(pacing.scope).await?;
            result
        })
    }

    fn send_paced<'a>(
        &'a self,
        request: HttpRequest,
        pacing: HttpPacing<'a>,
    ) -> PlatformFuture<'a, Result<HttpResponse>> {
        Box::pin(async move {
            pacing.limiter.acquire(pacing.scope).await?;
            let result = self.send(request).await;
            pacing.limiter.complete(pacing.scope).await?;
            result
        })
    }

    fn validate_url<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Result<()>> {
        self.inner.validate_url(url)
    }
}

/// 指定した用途で S3 ストアを組み立てる。接続情報が欠けていれば
/// S3Store::new がエラーを返す (fail-closed)。
fn backend_store(illustrations: bool, content: bool) -> Result<Option<Arc<S3Store>>> {
    if !illustrations && !content {
        return Ok(None);
    }
    let resolved = resolved_config_for(true)?.ok_or_else(|| {
        NarouError::Platform("S3 storage is enabled but its configuration is unavailable".into())
    })?;
    let policy = transport_policy()?;
    let config = resolved.config;
    let permits = shared_limiter(
        policy,
        &config.endpoint,
        &config.bucket,
        &config.prefix,
        &config.region,
    );
    // 保存先は自分たちの設定値なので、サイト取得用のヘッダやティア
    // フォールバックは要らない (S3 は素の HTTPS API)。転送ポリシーは
    // NativeHttpClient の外側で timeout / retry / 同時接続を強制する。
    let inner: Arc<dyn HttpClient> =
        Arc::new(crate::native::http::NativeHttpClient::new("narou_rs")?);
    let http: Arc<dyn HttpClient> = Arc::new(PolicyHttpClient::new(inner, policy, permits));
    let store = S3Store::new(config, http, Arc::new(SystemClock))?
        .with_credential_sources(resolved.sources);
    Ok(Some(Arc::new(store)))
}

/// 挿絵用の S3 ストアを作る。`s3.asset-backend=s3` (または server profile
/// 既定) でなければ `None`。
pub fn illustration_store() -> Result<Option<Arc<S3Store>>> {
    let illustrations = illustrations_in_s3();
    if !illustrations {
        return Ok(None);
    }
    let content = content_backend_choice()? == ContentBackend::S3;
    backend_store(true, content)
}

/// 本文系コンテンツ用の S3 ストアを作る。`s3.content-backend=s3` でなければ
/// `None`。接続情報が欠けていればエラー (fail-closed)。
pub fn content_store() -> Result<Option<Arc<S3Store>>> {
    let content = content_backend_choice()? == ContentBackend::S3;
    if !content {
        return Ok(None);
    }
    let illustrations = illustrations_in_s3();
    backend_store(illustrations, true)
}

/// NativeStores::for_narou_root 用: 挿絵・本文のどちらかが S3 なら設定済み
/// ストアを 1 つ返す (両方使う構成でも同じストア・同じ接続枠を共有する)。
pub(crate) fn configured_store(illustrations: bool, content: bool) -> Result<Option<Arc<S3Store>>> {
    backend_store(illustrations, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 環境変数はテスト全体で共有されるため、触るテストは直列化する。
    static ENV_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    const ENV_KEYS: &[&str] = &[
        "NAROU_RS_PROFILE",
        "NAROU_RS_ASSET_BACKEND",
        "NAROU_RS_CONTENT_BACKEND",
        "NAROU_RS_S3_TIMEOUT_SECONDS",
        "NAROU_RS_S3_MAX_RETRIES",
        "NAROU_RS_S3_MAX_CONNECTIONS",
        "S3_ENDPOINT",
        "S3_BUCKET",
        "S3_REGION",
        "S3_PREFIX",
        "S3_ACCESS_KEY_ID",
        "S3_SECRET_ACCESS_KEY",
        "S3_ACCESS_KEY_ID_FILE",
        "S3_SECRET_ACCESS_KEY_FILE",
    ];

    fn clear_env() {
        for key in ENV_KEYS {
            unsafe { std::env::remove_var(key) };
        }
    }

    #[test]
    fn diagnostic_sources_preserve_resolution_and_lazy_fallback() {
        let resolved = choose_value(Some("  local-value  ".to_string()), || {
            panic!("a local value must not inspect the environment")
        });
        assert_eq!(resolved, (Some("local-value".to_string()), "local-setting"));
        assert_eq!(
            choose_value(Some(" ".to_string()), || Some(" env-value\n".to_string())),
            (Some("env-value".to_string()), "environment")
        );
        assert_eq!(
            choose_value(None, || Some(" ".to_string())),
            (None, "unset")
        );
        assert_eq!(choose_value(None, || None), (None, "unset"));
    }

    #[test]
    fn env_first_resolution_overrides_local_for_managed_container() {
        assert_eq!(
            choose_value_env_first(Some(" local-value ".to_string()), || {
                Some(" env-value\n".to_string())
            }),
            (Some("env-value".to_string()), "environment")
        );
        assert_eq!(
            choose_value_env_first(Some("local-value".to_string()), || None),
            (Some("local-value".to_string()), "local-setting")
        );
        assert_eq!(
            choose_value_env_first(None, || Some("  ".to_string())),
            (None, "unset")
        );
    }

    #[test]
    fn the_backend_defaults_to_local() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        assert!(!illustrations_in_s3());
        assert!(store_config().is_none());
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::Sqlite);
        assert!(!content_in_s3());
    }

    #[test]
    fn the_environment_selects_s3_and_supplies_the_connection() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        unsafe {
            std::env::set_var("NAROU_RS_ASSET_BACKEND", "s3");
            std::env::set_var("S3_ENDPOINT", "https://s3.example.com");
            std::env::set_var("S3_BUCKET", "bucket");
            std::env::set_var("S3_REGION", "ap-northeast-1");
            std::env::set_var("S3_PREFIX", "narou/test");
            std::env::set_var("S3_ACCESS_KEY_ID", "key");
            std::env::set_var("S3_SECRET_ACCESS_KEY", "secret");
        }
        assert!(illustrations_in_s3());
        let config = store_config().unwrap();
        assert_eq!(config.endpoint, "https://s3.example.com");
        assert_eq!(config.bucket, "bucket");
        assert_eq!(config.region, "ap-northeast-1");
        assert_eq!(config.prefix, "narou/test");
        clear_env();
    }

    #[test]
    fn credentials_can_come_from_bounded_files_with_fail_closed_errors() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        let temp = tempfile::tempdir().unwrap();
        let key_path = temp.path().join("access-key-id");
        let secret_path = temp.path().join("secret-access-key");
        let key_text = "file-key-id";
        let secret_text = "file-super-secret-value";
        std::fs::write(&key_path, format!("  {key_text}\n")).unwrap();
        std::fs::write(&secret_path, format!("{secret_text}\r\n")).unwrap();
        unsafe {
            std::env::set_var("NAROU_RS_ASSET_BACKEND", "s3");
            std::env::set_var("S3_ENDPOINT", "https://s3.example.com");
            std::env::set_var("S3_BUCKET", "bucket");
            std::env::set_var("S3_REGION", "us-east-1");
            std::env::set_var("S3_PREFIX", "narou");
            std::env::set_var(ACCESS_KEY_ID_FILE_ENV, &key_path);
            std::env::set_var(SECRET_ACCESS_KEY_FILE_ENV, &secret_path);
        }
        let resolved = resolved_config_for(true).unwrap().unwrap();
        assert_eq!(resolved.config.access_key_id, key_text);
        assert_eq!(resolved.config.secret_access_key, secret_text);
        assert_eq!(resolved.sources, ("file", "file"));
        assert!(resolved_config_for(true).unwrap().is_some());

        // A direct environment variable still takes precedence over *_FILE.
        unsafe { std::env::set_var("S3_ACCESS_KEY_ID", "environment-key") };
        let resolved = resolved_config_for(true).unwrap().unwrap();
        assert_eq!(resolved.config.access_key_id, "environment-key");
        assert_eq!(resolved.sources, ("environment", "file"));
        unsafe { std::env::remove_var("S3_ACCESS_KEY_ID") };

        // Empty, missing, and oversized files fail closed without leaking
        // their contents in the error message.
        std::fs::write(&secret_path, " \n").unwrap();
        let error = illustration_store()
            .err()
            .expect("empty secret file must fail")
            .to_string();
        assert!(error.contains(SECRET_ACCESS_KEY_FILE_ENV), "{error}");
        assert!(!error.contains(secret_text), "{error}");

        std::fs::remove_file(&key_path).unwrap();
        let error = illustration_store()
            .err()
            .expect("missing credential file must fail")
            .to_string();
        assert!(error.contains(ACCESS_KEY_ID_FILE_ENV), "{error}");
        assert!(!error.contains(key_text), "{error}");

        std::fs::write(&key_path, "x".repeat(16 * 1024 + 1)).unwrap();
        std::fs::write(&secret_path, "valid-secret\n").unwrap();
        let error = illustration_store()
            .err()
            .expect("oversized credential file must fail")
            .to_string();
        assert!(error.contains(ACCESS_KEY_ID_FILE_ENV), "{error}");
        assert!(error.contains("16 KiB"), "{error}");
        clear_env();
    }

    #[test]
    fn a_half_configured_backend_is_not_silently_ignored() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        unsafe { std::env::set_var("NAROU_RS_ASSET_BACKEND", "s3") };
        // backend だけあって接続情報が無い: config は作られるが検証で落ちる。
        let config = store_config().unwrap();
        assert!(
            S3Store::new(
                config,
                Arc::new(crate::platform::mocks::MockHttpClient::new()),
                Arc::new(SystemClock),
            )
            .is_err()
        );
        clear_env();
    }

    #[test]
    fn content_backend_env_selects_s3_and_rejects_unknown_values() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        unsafe { std::env::set_var(CONTENT_BACKEND_ENV, "s3") };
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::S3);
        assert!(content_in_s3());
        assert!(
            !illustrations_in_s3(),
            "content S3 alone must not switch illustrations"
        );
        unsafe { std::env::set_var(CONTENT_BACKEND_ENV, "gcs") };
        let error = content_backend_choice().unwrap_err().to_string();
        assert!(error.contains("s3.content-backend"), "{error}");
        assert!(!content_in_s3());
        clear_env();
        unsafe { std::env::set_var(CONTENT_BACKEND_ENV, "sqlite") };
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::Sqlite);
        clear_env();
    }

    #[test]
    fn server_profile_defaults_both_backends_to_s3_unless_overridden() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        unsafe { std::env::set_var("NAROU_RS_PROFILE", "server") };
        assert!(illustrations_in_s3());
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::S3);
        unsafe { std::env::set_var(ASSET_BACKEND_ENV, "local") };
        assert!(!illustrations_in_s3());
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::S3);
        unsafe { std::env::set_var(CONTENT_BACKEND_ENV, "sqlite") };
        assert_eq!(content_backend_choice().unwrap(), ContentBackend::Sqlite);
        clear_env();
    }

    #[test]
    fn content_s3_without_connection_settings_fails_closed() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        unsafe { std::env::set_var(CONTENT_BACKEND_ENV, "s3") };
        let error = content_store().err().unwrap().to_string();
        assert!(!error.contains("secret"), "{error}");
        assert!(error.to_lowercase().contains("s3"), "{error}");
        clear_env();
    }

    #[test]
    fn transport_policy_defaults_and_overrides_are_bounded() {
        let _guard = ENV_LOCK.lock();
        clear_env();
        assert_eq!(
            transport_policy().unwrap(),
            S3TransportPolicy {
                timeout_seconds: 60,
                max_retries: 3,
                max_connections: 4
            }
        );
        unsafe {
            std::env::set_var(TIMEOUT_SECONDS_ENV, "15");
            std::env::set_var(MAX_RETRIES_ENV, "0");
            std::env::set_var(MAX_CONNECTIONS_ENV, "8");
        }
        assert_eq!(
            transport_policy().unwrap(),
            S3TransportPolicy {
                timeout_seconds: 15,
                max_retries: 0,
                max_connections: 8
            }
        );
        for (key, value) in [
            (TIMEOUT_SECONDS_ENV, "0"),
            (TIMEOUT_SECONDS_ENV, "abc"),
            (MAX_RETRIES_ENV, "11"),
            (MAX_CONNECTIONS_ENV, "0"),
        ] {
            clear_env();
            unsafe { std::env::set_var(key, value) };
            let error = transport_policy().unwrap_err().to_string();
            assert!(error.contains(key), "{error}");
            assert!(!error.contains("secret"));
        }
        clear_env();
    }

    struct ScriptedHttp {
        statuses: parking_lot::Mutex<Vec<u16>>,
        attempts: std::sync::atomic::AtomicUsize,
        in_flight: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
        delay_ms: u64,
    }

    impl ScriptedHttp {
        fn new(statuses: Vec<u16>, delay_ms: u64) -> Self {
            Self {
                statuses: parking_lot::Mutex::new(statuses),
                attempts: std::sync::atomic::AtomicUsize::new(0),
                in_flight: std::sync::atomic::AtomicUsize::new(0),
                peak: std::sync::atomic::AtomicUsize::new(0),
                delay_ms,
            }
        }
    }

    impl HttpClient for ScriptedHttp {
        fn send<'a>(&'a self, _request: HttpRequest) -> PlatformFuture<'a, Result<HttpResponse>> {
            Box::pin(async move {
                self.attempts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let now = self
                    .in_flight
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                self.peak
                    .fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                if self.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
                }
                self.in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                let status = {
                    let mut statuses = self.statuses.lock();
                    if statuses.len() > 1 {
                        statuses.remove(0)
                    } else {
                        statuses.first().copied().unwrap_or(200)
                    }
                };
                Ok(HttpResponse {
                    status,
                    headers: Vec::new(),
                    body: Vec::new(),
                })
            })
        }

        fn send_stream<'a>(
            &'a self,
            request: HttpRequest,
        ) -> PlatformFuture<'a, Result<HttpStreamResponse>> {
            Box::pin(async move {
                let response = self.send(request).await?;
                Ok(HttpStreamResponse {
                    status: response.status,
                    url: String::new(),
                    headers: response.headers,
                    body: Box::pin(futures::stream::empty()),
                })
            })
        }
    }

    fn test_client(
        statuses: Vec<u16>,
        max_retries: u32,
        max_connections: usize,
        delay_ms: u64,
        timeout_ms: u64,
    ) -> (PolicyHttpClient, Arc<ScriptedHttp>) {
        let inner = Arc::new(ScriptedHttp::new(statuses, delay_ms));
        let client = PolicyHttpClient {
            inner: inner.clone(),
            timeout: Duration::from_millis(timeout_ms),
            max_retries,
            permits: Arc::new(tokio::sync::Semaphore::new(max_connections)),
        };
        (client, inner)
    }

    #[test]
    fn policy_retries_transient_statuses_a_bounded_number_of_times() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (client, inner) = test_client(vec![503, 503, 200], 2, 2, 0, 5_000);
            let response = client
                .send(HttpRequest::get("https://s3.example.com/b/k"))
                .await
                .unwrap();
            assert_eq!(response.status, 200);
            assert_eq!(inner.attempts.load(std::sync::atomic::Ordering::SeqCst), 3);

            let (client, inner) = test_client(vec![503, 503, 503, 503], 2, 2, 0, 5_000);
            let response = client
                .send(HttpRequest::get("https://s3.example.com/b/k"))
                .await
                .unwrap();
            assert_eq!(response.status, 503);
            assert_eq!(inner.attempts.load(std::sync::atomic::Ordering::SeqCst), 3);

            // POST (multipart initiate/complete) is never retried automatically.
            let (client, inner) = test_client(vec![503, 200], 3, 2, 0, 5_000);
            let response = client
                .send(HttpRequest::post("https://s3.example.com/b/k", Vec::new()))
                .await
                .unwrap();
            assert_eq!(response.status, 503);
            assert_eq!(inner.attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

            // Stream opening (Range GET / large body) has the same bounded
            // retry for transient statuses before headers are returned.
            let (client, inner) = test_client(vec![503, 200], 2, 2, 0, 5_000);
            let response = client
                .send_stream(HttpRequest::get("https://s3.example.com/b/k"))
                .await
                .unwrap();
            assert_eq!(response.status, 200);
            assert_eq!(inner.attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn policy_enforces_the_connection_limit_and_timeout() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (client, inner) = test_client(vec![200], 0, 2, 25, 5_000);
            let mut tasks = Vec::new();
            for _ in 0..6 {
                let client = client.clone();
                tasks.push(tokio::spawn(async move {
                    client
                        .send(HttpRequest::get("https://s3.example.com/b/k"))
                        .await
                        .unwrap();
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
            assert!(inner.peak.load(std::sync::atomic::Ordering::SeqCst) <= 2);
            assert_eq!(inner.attempts.load(std::sync::atomic::Ordering::SeqCst), 6);

            let (client, _inner) = test_client(vec![200], 3, 1, 200, 20);
            let error = client
                .send(HttpRequest::get("https://s3.example.com/b/k"))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("timed out"), "{error}");
        });
    }
}
