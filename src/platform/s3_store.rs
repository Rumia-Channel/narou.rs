//! S3 互換ストレージ backed の [`ObjectStore`] / [`AssetStore`]。
//!
//! native (`NativeHttpClient`) と Worker (`WorkerHttpClient`) が同じ実装を
//! 使う。署名は [`super::s3_sigv4`]、URL の組み立てと一覧 XML の解釈は
//! [`super::s3_request`] にあり、ここには HTTP の実行と保存契約だけを置く。
//!
//! URL は path-style (`{endpoint}/{bucket}/{key}`)。バケット名の DNS 互換性に
//! 依存せず、MinIO のようなローカル実装でも同じ経路で動く。
//!
//! Large assets use 8 MiB multipart uploads and owned response streams.
//! Private staging reservations survive cancellation for scheduled reclamation.

use std::sync::Arc;

use super::clock::Clock;
use super::http::{HttpClient, HttpMethod, HttpRequest, RedirectMode};
use super::object_store::{
    AssetStore, AssetStream, ObjectKey, ObjectListPage, ObjectListRequest, ObjectMetadata,
    ObjectStore, content_type_for_key,
};
use super::s3_request::{S3Location, S3ObjectSummary, parse_list_objects_v2};
use super::s3_sigv4::{self, Credentials, RequestToSign};
use crate::error::{NarouError, Result};
use crate::platform::PlatformFuture;

#[path = "s3_stream.rs"]
mod streaming;
#[path = "s3_transfer.rs"]
mod transfer;

/// `read_small` / `write_small` の上限。
pub const SMALL_CAP: u64 = 16 * 1024 * 1024;
/// Buffered PUT bound; multipart assets do not inherit this control-object cap.
pub const MAX_OBJECT_BYTES: u64 = 64 * 1024 * 1024;

/// S3 への接続情報。値は呼び出し側 (設定 / 環境変数 / Secret) が解決する。
#[derive(Debug, Clone)]
pub struct S3StoreConfig {
    /// `https://s3.ap-northeast-1.wasabisys.com` のような endpoint
    /// (末尾スラッシュ無し)。path-style で使うのでバケット名は含めない。
    pub endpoint: String,
    pub bucket: String,
    /// 署名に使うリージョン。S3 互換サービスでも必須。
    pub region: String,
    /// バケット内の接頭辞 (`narou/develop` など)。空なら直下。
    pub prefix: String,
    /// SQLite+S3 モードで、挿絵を `illustrations/<base64url(sha256)>.<ext>`
    /// のグローバルプールへ寄せて重複を除去する。
    pub illustration_dedup: bool,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl S3StoreConfig {
    /// 必須値の欠けを早期に落とす。片肺の設定でローカル保存へ黙って
    /// フォールバックさせない (fail-closed)。
    pub fn validate(&self) -> Result<()> {
        if self.access_key_id.is_empty() || self.secret_access_key.is_empty() {
            return Err(NarouError::Platform(
                "S3 credentials are not configured (access key id / signing key)".to_string(),
            ));
        }
        if self.region.is_empty() {
            return Err(NarouError::Platform(
                "S3 region is not configured (signing requires it)".to_string(),
            ));
        }
        // endpoint と bucket の形式は S3Location が検証する。
        S3Location::new(
            self.endpoint.as_str(),
            self.bucket.as_str(),
            self.prefix.as_str(),
        )?;
        Ok(())
    }
}

struct CredentialsOwned {
    access_key_id: String,
    secret_access_key: String,
}

impl CredentialsOwned {
    fn borrowed(&self) -> Credentials<'_> {
        Credentials {
            access_key_id: &self.access_key_id,
            secret_access_key: &self.secret_access_key,
        }
    }
}

/// S3 バケットを [`ObjectStore`] / [`AssetStore`] として使う。
#[derive(Clone)]
pub struct S3Store {
    location: S3Location,
    region: String,
    host: String,
    scheme: String,
    credentials: Arc<CredentialsOwned>,
    http: Arc<dyn HttpClient>,
    clock: Arc<dyn Clock>,
    credential_sources: Option<(&'static str, &'static str)>,
    stage_leases: Arc<super::staging::StageLeaseCache>,
}

impl S3Store {
    pub fn new(
        config: S3StoreConfig,
        http: Arc<dyn HttpClient>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        config.validate()?;
        let scheme = config
            .endpoint
            .split_once("://")
            .map(|(scheme, _)| scheme.to_string())
            .unwrap_or_else(|| "https".to_string());
        let mut location = S3Location::new(config.endpoint, config.bucket, config.prefix)?;
        if config.illustration_dedup {
            location = location.with_illustration_dedup();
        }
        let host = location.host()?;
        Ok(Self {
            location,
            region: config.region,
            host,
            scheme,
            credentials: Arc::new(CredentialsOwned {
                access_key_id: config.access_key_id,
                secret_access_key: config.secret_access_key,
            }),
            http,
            clock,
            credential_sources: None,
            stage_leases: Arc::new(super::staging::StageLeaseCache::default()),
        })
    }

    #[cfg(feature = "native-runtime")]
    pub(crate) fn with_credential_sources(mut self, sources: (&'static str, &'static str)) -> Self {
        self.credential_sources = Some(sources);
        self
    }

    fn diagnostic_location(&self) -> String {
        // URL parsing drops userinfo/path/query. Never format the raw endpoint.
        let host = url::Url::parse(&format!("{}://{}", self.scheme, self.host))
            .ok()
            .and_then(|url| {
                let host = url.host_str()?;
                Some(match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_string(),
                })
            })
            .unwrap_or_else(|| "<redacted>".to_string());
        let region = diagnostic_region(&self.region);
        let (access, secret) = self
            .credential_sources
            .unwrap_or(("unspecified", "unspecified"));
        format!(
            " [narou-config: endpoint-host={host}; region={region}; \
             access-key-source={access}; secret-source={secret}]"
        )
    }

    /// 保存先 (バケット / prefix) と host を覗く。ログや presign 用。
    pub fn location(&self) -> &S3Location {
        &self.location
    }

    /// ダウンロード用の presigned URL を作る (クエリ認証)。
    ///
    /// 挿絵のような大きなオブジェクトを中継せず、クライアントに S3 から
    /// 直接取らせるために使う。署名が覆うのは host / path / query だけなので、
    /// scheme は設定された endpoint に合わせる (ローカル MinIO は http)。
    pub fn presign_get_url(&self, key: &ObjectKey, expires_secs: u64) -> String {
        self.presign_storage_url(&self.location.storage_key(key), expires_secs)
    }

    /// Sign an already-resolved physical storage key (as stored in a
    /// content/transfer reference row) without dedup mapping. Reference
    /// rows carry bucket-relative keys (`content/<nonce>.bin`,
    /// `illustrations/<b64>`), i.e. without the deployment prefix, so the
    /// prefix is prepended exactly like `storage_key_dedup` does for
    /// logical keys. Callers must never log the returned URL: it is a
    /// short-lived read grant.
    pub fn presign_storage_key(&self, storage_key: &str, expires_secs: u64) -> String {
        let prefix = self.location.prefix();
        let storage_key = if prefix.is_empty() {
            storage_key.to_string()
        } else {
            format!("{}/{}", prefix, storage_key.trim_start_matches('/'))
        };
        self.presign_storage_url(&storage_key, expires_secs)
    }

    /// dedup プールに実体があればプールの URL、無ければ旧 `挿絵/` 配置の URL を
    /// presign する。移行前の実オブジェクトを直接 S3 から配信するときに使う。
    ///
    /// `presign_get_url` と違い、pool の存在確認 (GET range) を 1 回行う。
    pub async fn presign_get_url_prefer_existing(
        &self,
        key: &ObjectKey,
        expires_secs: u64,
    ) -> Result<String> {
        if self.location.has_pool_alternate(key) && !self.pool_exists(key).await? {
            return Ok(self.presign_storage_url(
                &self.location.legacy_storage_key(key),
                expires_secs,
            ));
        }
        Ok(self.presign_get_url(key, expires_secs))
    }

    fn presign_storage_url(&self, storage_key: &str, expires_secs: u64) -> String {
        let credentials = Credentials {
            access_key_id: &self.credentials.access_key_id,
            secret_access_key: &self.credentials.secret_access_key,
        };
        // `presign_get` は生パスを期待して自分で percent-encode する。
        // encode 済みの `object_path()` を渡すと `%` が再エンコードされて
        // 非 ASCII キーの URL が壊れるため、ここでは生キーから組み立てる。
        // endpoint にパス成分がある構成では、そのパスも署名対象に含める。
        let path = format!(
            "{}/{}/{}",
            self.location.endpoint_path(),
            self.location.bucket(),
            storage_key
        );
        let url = s3_sigv4::presign_get(
            &self.host,
            &path,
            &credentials,
            &self.region,
            expires_secs,
            self.clock.now_utc(),
        );
        if self.scheme == "https" {
            url
        } else {
            url.replacen("https://", &format!("{}://", self.scheme), 1)
        }
    }

    /// 署名済みリクエストを送る。
    ///
    /// 署名対象の path/query は `url` そのものから切り出す。呼び出し側が
    /// 別途 canonical 値を渡す形だと、endpoint にパス成分が混ざる構成や
    /// エンコード差で「送ったもの」と「署名したもの」が乖離する余地が残るため、
    /// ここで wire bytes と署名対象を構造的に一致させる。
    ///
    /// 戻り値の [`SignedHeaders`] は署名に使った canonical request を持つ。
    /// SignatureDoesNotMatch を切り分けるとき、サーバーが返した
    /// `StringToSign` の digest と比較するのに使う。
    async fn send(
        &self,
        method: HttpMethod,
        url: &str,
        extra_headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
        response_limit: Option<usize>,
    ) -> Result<(super::http::HttpResponse, s3_sigv4::SignedHeaders)> {
        let (path, query) = url_target(url);
        let payload_sha256 = s3_sigv4::payload_sha256(body.as_deref().unwrap_or(&[]));
        let amz_date = s3_sigv4::amz_date(self.clock.now_utc());
        let signed = s3_sigv4::sign(
            &RequestToSign {
                method: method_name(method),
                host: &self.host,
                path: &path,
                query: &query,
                // A fetch cache can remove/change Range before contacting S3.
                // Sign only the required headers for GET; the optional Range
                // is still sent below and 200/206 size handling stays unchanged.
                headers: if method == HttpMethod::Get { &[] } else { extra_headers },
                payload_sha256: &payload_sha256,
                amz_date: &amz_date,
            },
            &self.credentials.borrowed(),
            &self.region,
            "s3",
        );

        let mut request = match (method, body) {
            (HttpMethod::Put, Some(body)) => HttpRequest::put(url, body),
            (HttpMethod::Put, None) => HttpRequest::put(url, Vec::new()),
            (HttpMethod::Delete, _) => HttpRequest::delete(url),
            (HttpMethod::Get, _) => HttpRequest::get(url),
            (HttpMethod::Post, Some(body)) => HttpRequest::post(url, body),
            (HttpMethod::Post, None) => HttpRequest::post(url, Vec::new()),
        }
        // 保存先は利用者自身の設定値なので、公開アドレス判定は掛けない
        // (ローカル MinIO を許す)。リダイレクトは署名が壊れるので追わない。
        .with_trusted_endpoint()
        .with_redirect(RedirectMode::Manual);
        for (name, value) in extra_headers {
            request = request.with_header(*name, *value);
        }
        if let Some(limit) = response_limit {
            request = request.with_trusted_response_body_limit(limit);
        }
        request = request
            .with_header("x-amz-date", &signed.x_amz_date)
            .with_header("x-amz-content-sha256", &signed.x_amz_content_sha256)
            .with_header("authorization", &signed.authorization);
        Ok((self.http.send(request).await?, signed))
    }

    /// dedup プール (`illustrations/<b64>`) にだけオブジェクトがあるか。
    /// legacy `挿絵/` fallback は付けない (移行判定に使う)。
    async fn pool_stat(&self, key: &ObjectKey) -> Result<Option<u64>> {
        if !self.location.has_pool_alternate(key) { return Ok(None); }
        let url = self.location.object_url(key);
        let response = self.stream_get(&url, &[("range", "bytes=0-0")]).await?;
        // dedup プールは存在性だけを問うため空のプールは不在と同じ扱いにする
        // (サイズを報告する stat_object が Some(0) を返すのと非対称なのは意図的)。
        // `bytes */0` や Content-Range なしの 416 は不在と 0 バイトを区別しない
        // ため、通常 GET で実在とサイズを確認してから同じ規則を適用する。
        if streaming::ambiguous_range_416(&response) {
            return Ok(self
                .probe_object_without_range(key, &url)
                .await?
                .and_then(|metadata| (metadata.size > 0).then_some(metadata.size)));
        }
        if response.status == 416 {
            return Ok(streaming::range_416_total(&response));
        }
        if response.status == 404 { return Ok(None); }
        streaming::metadata_size(&response).map(Some)

    }

    /// dedup プールにそのキーが存在するか (移行判定用)。
    pub async fn pool_exists(&self, key: &ObjectKey) -> Result<bool> {
        Ok(self.pool_stat(key).await?.is_some())
    }
    pub fn illustration_pool_enabled_for(&self,key:&ObjectKey)->bool{self.location.has_pool_alternate(key)}


    /// Stat an object and report whether the legacy `挿絵/` layout answered
    /// (only possible for a dedup-pool-eligible key).
    async fn stat_object_with_layout(&self, key: &ObjectKey) -> Result<Option<(ObjectMetadata, bool)>> {
        self.renew_stage_progress(key).await?;
        let mut layouts = vec![(self.location.object_url(key), false)];
        if self.location.has_pool_alternate(key) {
            layouts.push((self.location.legacy_object_url(key), true));
        }
        for (url, legacy) in layouts {
            let response = self.stream_get(&url, &[("range", "bytes=0-0")]).await?;
            if response.status == 404 { continue; }
            // Wasabi は 0 バイト実体への `bytes=0-0` に Content-Range 無しの
            // 416 を返す。不在と即断せず通常 GET で実在とサイズを確認し、
            // 0 バイトなら正常なメタデータとして返す。
            if streaming::ambiguous_range_416(&response) {
                match self.probe_object_without_range(key, &url).await? {
                    Some(metadata) => return Ok(Some((metadata, legacy))),
                    None => continue,
                }
            }
            // `bytes */N` (N>0) は存在するが範囲外。metadata_size がエラー化する。
            let metadata = streaming::metadata_from_response(key, &response)?;
            return Ok(Some((metadata, legacy)));
        }
        Ok(None)
    }

    async fn stat_object(&self, key: &ObjectKey) -> Result<Option<ObjectMetadata>> {
        Ok(self.stat_object_with_layout(key).await?.map(|(metadata, _)| metadata))
    }

    /// Resolve an existing dedup/legacy illustration, its size and a presigned
    /// GET URL in one metadata read. `presign_get_url_prefer_existing` repeats
    /// the pool probe after a separate stat, doubling S3 round trips when a
    /// browser EPUB plan resolves many legacy illustrations.
    pub async fn stat_with_presigned_get(
        &self,
        key: &ObjectKey,
        expires_secs: u64,
    ) -> Result<Option<(ObjectMetadata, String)>> {
        let Some((metadata, legacy)) = self.stat_object_with_layout(key).await? else {
            return Ok(None);
        };
        let storage_key = if legacy {
            self.location.legacy_storage_key(key)
        } else {
            self.location.storage_key(key)
        };
        Ok(Some((metadata, self.presign_storage_url(&storage_key, expires_secs))))
    }

    async fn read_object(&self, key: &ObjectKey, limit: Option<usize>) -> Result<Option<Vec<u8>>> {
        // Read the whole object without Range: intermediaries may rewrite that
        // optional header. The transport enforces the small-read bound before buffering.
        let (response, _) = self.send(HttpMethod::Get, &self.location.object_url(key), &[], None, limit).await?;
        let response = if response.status == 404 && self.location.has_pool_alternate(key) {
            self.send(HttpMethod::Get, &self.location.legacy_object_url(key), &[], None, limit).await?.0
        } else { response };
        let status = response.status;
        if status == 404 {
            return Ok(None);
        }
        if status != 200 {
            return Err(NarouError::Platform(format!("S3 GET {} failed with status {status}", key.as_ref())));
        }
        let (_, body) = status_and_body(response)?;
        Ok(Some(body))
    }

    async fn write_object(&self, key: &ObjectKey, data: Vec<u8>) -> Result<()> {
        if let Some(sha)=super::transfer_stage::hash_named_digest(key){
            return Box::pin(self.conditional_small_write(key,data,&sha)).await;
        }
        if data.len() as u64 > MAX_OBJECT_BYTES {
            return Err(NarouError::Platform(format!(
                "S3 PUT {} exceeds the {} byte limit",
                key.as_ref(),
                MAX_OBJECT_BYTES
            )));
        }
        let content_type = content_type_for_key(key).unwrap_or("application/octet-stream");
        let (response, _) = self
            .send(
                HttpMethod::Put,
                &self.location.object_url(key),
                &[("content-type", content_type)],
                Some(data),
                None,
            )
            .await?;
        let status = response.status;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(NarouError::Platform(format!(
                "S3 PUT {} failed with status {status}",
                key.as_ref()
            )))
        }
    }

    async fn delete_object_raw(&self, key: &ObjectKey) -> Result<()> {
        let (response, _) = self
            .send(
                HttpMethod::Delete,
                // dedup プールは共有なので小説削除では消さない。
                // 消すのは移行前の旧 `挿絵/` 位置の物理オブジェクトだけ。
                &self.location.legacy_object_url(key),
                &[],
                None,
                None,
            )
            .await?;
        let status = response.status;
        // S3 の DELETE は存在しなくても 204 を返す。404 も成功として扱う。
        if (200..300).contains(&status) || status == 404 {
            Ok(())
        } else {
            Err(NarouError::Platform(format!(
                "S3 DELETE {} failed with status {status}",
                key.as_ref()
            )))
        }
    }

    async fn delete_object(&self, key: &ObjectKey) -> Result<()> {
        self.delete_object_raw(key).await?;
        self.delete_stage_record(key).await
    }

    async fn list_objects(&self,request:&ObjectListRequest)->Result<ObjectListPage>{let url=self.location.list_url(request.prefix.as_ref(),request.limit.get(),request.cursor.as_deref());self.list_objects_url(request,&url,false).await}
    #[cfg(feature = "native-runtime")]
    /// Internal keyset view for merging immutable refs with legacy raw keys.
    pub(crate) async fn list_page_keyset(&self,request:&ObjectListRequest)->Result<ObjectListPage>{let url=self.location.list_keyset_url(request.prefix.as_ref(),request.limit.get().min(1000),request.cursor.as_deref());self.list_objects_url(request,&url,true).await}
    async fn list_objects_url(&self,request:&ObjectListRequest,url:&str,keyset:bool)->Result<ObjectListPage>{
        let(response,signed)=self.send(HttpMethod::Get,url,&[],None,None).await?;
        let (status, body) = status_and_body(response)?;
        if status != 200 {
            // Response XML can contain credential identifiers and signatures.
            // Keep only allowlisted codes and categorical comparisons.
            let detail = String::from_utf8_lossy(&body);
            let code = super::s3_diagnostics::error_code(&detail);
            let hint = signature_mismatch_hint(&detail, &signed);
            let evidence = super::s3_diagnostics::signature_context(&detail, &signed);
            let location = self.diagnostic_location();
            return Err(NarouError::Platform(format!(
                "S3 LIST {} failed with status {status}: {code}{hint}{evidence}{location}",
                request.prefix.as_ref()
            )));
        }
        let page = parse_list_objects_v2(&String::from_utf8_lossy(&body))?;
        let next_cursor=if keyset{
            let mut last=None;for summary in &page.objects{let rest=if self.location.prefix().is_empty(){summary.key.as_str()}else{summary.key.strip_prefix(self.location.prefix()).and_then(|key|key.strip_prefix('/')).ok_or_else(||NarouError::Platform("S3 keyset response left its storage prefix".into()))?};
                if !rest.starts_with(request.prefix.as_ref())||request.cursor.as_deref().is_some_and(|cursor|rest<=cursor){return Err(NarouError::Platform("S3 keyset response did not advance within its LIST scope".into()));}
                if !rest.ends_with('/')&&!rest.starts_with("illustrations/"){ObjectKey::try_new(rest)?;}last=Some(rest.to_owned());
            }
            if page.next_token.is_some(){Some(last.ok_or_else(||NarouError::Platform("truncated S3 keyset response has no progress key".into()))?)}else{None}
        }else{page.next_token};

        let mut objects = Vec::new();
        for summary in page.objects {
            let Some(key) = self.logical_key(&summary) else {
                continue;
            };
            if !request.prefix.matches(&key) {
                continue;
            }
            objects.push(ObjectMetadata {
                key: key.clone(),
                size: summary.size,
                etag: summary.etag.clone(),
                content_type: content_type_for_key(&key).map(str::to_string),
                last_modified: summary.last_modified,
            });
        }
        Ok(ObjectListPage {
            objects,
            next_cursor,
        })
    }

    /// S3 のキーを論理キーへ戻す (prefix 不一致・フォルダ風キーは `None`)。
    fn logical_key(&self, summary: &S3ObjectSummary) -> Option<ObjectKey> {
        let storage_prefix = self.location.prefix();
        let rest = if storage_prefix.is_empty() {
            summary.key.as_str()
        } else {
            summary
                .key
                .strip_prefix(storage_prefix)?
                .strip_prefix('/')?
        };
        if rest.is_empty() || rest.ends_with('/') {
            return None;
        }
        // dedup プール (`illustrations/<b64>`) は論理キーではなく S3 内部の
        // 物理名。論理キーとして出すと読み戻しが `挿絵` 判定に合わず
        // primary へ回るため、一覧では隠す。
        if rest.starts_with("illustrations/") {
            return None;
        }
        ObjectKey::try_new(rest).ok()
    }

    async fn copy_object(&self, source: &ObjectKey, destination: &ObjectKey) -> Result<()> {
        if source == destination { return Ok(()); }
        if let Some(sha)=super::transfer_stage::hash_named_digest(destination){
            let source=self.stream_read(source).await?.ok_or_else(||NarouError::NotFound(source.to_string()))?;
            return Box::pin(self.conditional_stream_write(destination,source,u64::MAX,&sha)).await.map(|_|());
        }
        // staging ソースは直前に同一ストアへ PUT した一時オブジェクト。PUT 直後の
        // Range stat は一部の S3 互換 (Wasabi) で「実在するのに 404 /
        // Content-Range 不明の 416」を返し得るため、存在確認を stat に頼らず
        // COPY 自体に任せる。失敗した COPY は 4xx で明示される。
        let staged_source = super::staging::is_staging_key(source);
        let metadata: Option<ObjectMetadata> = if staged_source {
            None
        } else {
            Some(self.stat_object(source).await?
                .ok_or_else(|| NarouError::NotFound(source.to_string()))?)
        };
        let copy_source = if self.location.has_pool_alternate(source) && !self.pool_exists(source).await? {
            format!("/{}/{}", self.location.bucket(),
                s3_sigv4::canonical_path(&self.location.legacy_storage_key(source)).trim_start_matches('/'))
        } else { self.location.copy_source(source) };
        let content_type = content_type_for_key(destination).unwrap_or("application/octet-stream");
        let etag = metadata.as_ref().and_then(|metadata| metadata.etag.as_ref()).map(|value| format!("\"{value}\""));
        let mut copy_headers = vec![("x-amz-copy-source", copy_source.as_str()),
            ("x-amz-metadata-directive", "REPLACE"), ("content-type", content_type)];
        if let Some(etag) = etag.as_deref() { copy_headers.push(("x-amz-copy-source-if-match", etag)); }
        let (response, _) = self
            .send(
                HttpMethod::Put,
                &self.location.object_url(destination),
                &copy_headers,
                Some(Vec::new()),
                Some(1024 * 1024),
            )
            .await?;
        let status = response.status;
        if !(200..300).contains(&status) {
            return Err(NarouError::Platform(format!(
                "S3 COPY {} -> {} failed with status {status}",
                source.as_ref(),
                destination.as_ref()
            )));
        }
        if !std::str::from_utf8(&response.body)
            .is_ok_and(super::s3_request::copy_object_result_is_complete)
        {
            return Err(NarouError::Platform(format!(
                "S3 COPY {} -> {} did not confirm a completed copy",
                source.as_ref(),
                destination.as_ref()
            )));
        }
        // コピー結果の存在確認。staging ではソース/コピー結果とも PUT・COPY 直後の
        // stat が不安定なため、COPY 完了文書を存在証明として stat を行わない。
        // 非 staging ソースのときだけコピー結果を stat して長さを突き合わせる。
        if let Some(metadata) = &metadata {
            let copied = self.stat_object(destination).await?
                .ok_or_else(|| NarouError::Platform("S3 copied object is missing".into()))?;
            if copied.size != metadata.size {
                return Err(NarouError::Platform("S3 copied object length mismatch".into()));
            }
        }
        Ok(())
    }
}

// Keep an explicit diagnostic allowlist rather than reflecting an arbitrary
// configuration string. Other/custom regions still sign exactly as configured.
fn diagnostic_region(region: &str) -> &str {
    match region {
        "auto" | "default" | "us-east-1" | "us-east-2" | "us-west-1" | "us-west-2"
        | "us-gov-east-1" | "us-gov-west-1" | "ca-central-1" | "ca-west-1" | "sa-east-1"
        | "eu-central-1" | "eu-central-2" | "eu-west-1" | "eu-west-2" | "eu-west-3"
        | "eu-north-1" | "eu-south-1" | "eu-south-2" | "ap-east-1" | "ap-south-1"
        | "ap-south-2" | "ap-northeast-1" | "ap-northeast-2" | "ap-northeast-3"
        | "ap-southeast-1" | "ap-southeast-2" | "ap-southeast-3" | "ap-southeast-4"
        | "af-south-1" | "me-south-1" | "me-central-1" | "il-central-1" | "cn-north-1"
        | "cn-northwest-1" => region,
        _ => "<redacted>",
    }
}

/// URL 文字列から署名対象の `path` と `query` を切り出す。
///
/// 返す `query` は SigV4 canonical form (decode → sort → re-encode) に
/// 正規化する。サーバーは署名検証時にこの形で canonical request を再構成
/// するため、wire 上の並びと違う値で署名すると SignatureDoesNotMatch
/// (403) になる。multipart の手組みクエリで実際に発生した。
/// `url` クレートで再パースすると percent-encoding が正規化されて署名対象と
/// wire のバイト列がずれる余地があるため、切り出しは単純な文字列分割で済ませる。
/// `endpoint` 構築時に `?`/`#` を拒否しているので、ここで出る `?` は常に
/// クエリの開始。
fn url_target(url: &str) -> (String, String) {
    let after_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let target = match after_scheme.find('/') {
        Some(index) => &after_scheme[index..],
        None => "/",
    };
    match target.split_once('?') {
        Some((path, query)) => (path.to_string(), s3_sigv4::canonical_wire_query(query)),
        None => (target.to_string(), String::new()),
    }
}

/// SigV4 に渡すメソッド名。
fn method_name(method: HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
        HttpMethod::Delete => "DELETE",
    }
}

/// 応答のステータスとボディ。エラー応答でもボディは残す
/// (S3 の XML エラーが AccessDenied か SignatureDoesNotMatch かで原因が変わる)。
fn status_and_body(response: super::http::HttpResponse) -> Result<(u16, Vec<u8>)> {
    let status = response.status;
    if status != 200 {
        return Ok((status, response.body));
    }
    if response.body.len() as u64 > MAX_OBJECT_BYTES {
        return Err(NarouError::Platform(format!(
            "S3 object exceeds the {} byte limit",
            MAX_OBJECT_BYTES
        )));
    }
    Ok((status, response.body))
}

/// `SignatureDoesNotMatch` の切り分けヒント。
///
/// S3 のエラー応答に含まれる `<StringToSign>` の末尾行は、サーバー側が
/// 再構成した canonical request の SHA-256 digest。これと自分側の digest を
/// 比較して、canonical request 自体が違うのか (エンコード/ヘッダ差異)、
/// digest と StringToSign 全体の一致を分ける。資格情報の誤りとは断定しない。
fn signature_mismatch_hint(body: &str, signed: &s3_sigv4::SignedHeaders) -> String {
    if super::s3_diagnostics::error_code(body) != "SignatureDoesNotMatch" {
        return String::new();
    }
    let Some(server_to_sign) = super::s3_diagnostics::unique_text(body, "StringToSign") else {
        return String::new();
    };
    // Some S3-compatible services use literal \n / \r\n in the XML value.
    // Normalize delimiters before comparing, never echo an unparsed value as a digest.
    let server_to_sign = server_to_sign
        .replace("\\r\\n", "\n")
        .replace("\\n", "\n")
        .replace("&#13;", "\r")
        .replace("&#xD;", "\r")
        .replace("&#xd;", "\r")
        .replace("&#10;", "\n")
        .replace("&#xA;", "\n")
        .replace("&#xa;", "\n");
    let server_lines: Vec<&str> = server_to_sign.trim().lines().collect();
    let our_lines: Vec<&str> = signed.string_to_sign.trim().lines().collect();
    if server_lines.len() != 4 || our_lines.len() != 4 {
        return String::new();
    }
    let server_digest = server_lines[3];
    let our_digest = our_lines[3];
    let is_digest =
        |value: &str| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !is_digest(server_digest) || !is_digest(our_digest) {
        return String::new();
    }
    if !server_digest.eq_ignore_ascii_case(our_digest) {
        " [narou: canonical-request digest differs; compare canonical URI, query, and signed headers]".to_string()
    } else if server_lines != our_lines {
        " [narou: canonical-request digest matches, but string-to-sign differs; \
         check algorithm, timestamp, region/service scope, and digest representation]"
            .to_string()
    } else {
        " [narou: canonical-request digest matches and normalized string-to-sign matches; \
         use the server echo and runtime self-test results to distinguish the remaining causes]"
            .to_string()
    }
}

impl ObjectStore for S3Store {
    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        Box::pin(self.stat_object(key))
    }

    fn read_small<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let Some(data) = self.read_object(key, Some(SMALL_CAP as usize)).await? else {
                return Ok(None);
            };
            if data.len() as u64 > SMALL_CAP {
                return Err(NarouError::Platform(format!(
                    "Object {} exceeds small-read cap ({} bytes)",
                    key.as_ref(),
                    SMALL_CAP
                )));
            }
            Ok(Some(data))
        })
    }

    fn write_small<'a>(
        &'a self,
        key: &'a ObjectKey,
        data: Vec<u8>,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if data.len() as u64 > SMALL_CAP {
                return Err(NarouError::Platform(format!(
                    "Object {} exceeds small-write cap ({} bytes)",
                    key.as_ref(),
                    SMALL_CAP
                )));
            }
            if let Some(sha)=super::transfer_stage::hash_named_digest(key){let size=data.len() as u64;self.conditional_stream_write(key,Box::pin(futures::stream::once(async move{Ok(data)})),size,&sha).await.map(|_|())}else{self.write_object(key,data).await}
        })
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        Box::pin(self.delete_object(key))
    }

    fn list_page<'a>(
        &'a self,
        request: &'a ObjectListRequest,
    ) -> PlatformFuture<'a, Result<ObjectListPage>> {
        Box::pin(self.list_objects(request))
    }
}

impl AssetStore for S3Store {
    fn legacy_etag<'a>(&'a self,logical:&'a ObjectKey)->PlatformFuture<'a,Result<Option<String>>>{Box::pin(async move{
        super::transfer_stage::illustration_pool_key(logical)?;
        let url=self.location.legacy_object_url(logical);
        let response=self.stream_get(&url,&[("range","bytes=0-0")]).await?;
        if response.status==404{return Ok(None);}
        if streaming::ambiguous_range_416(&response){
            let probe=self.stream_get(&url,&[]).await?;
            if probe.status==404{return Ok(None);}
            if probe.status!=200{return Err(NarouError::Platform(format!("S3 object probe failed with status {}",probe.status)));}
            return probe.header("etag").filter(|etag|!etag.is_empty()).map(|etag|Some(etag.to_owned())).ok_or_else(||NarouError::Platform("legacy object omitted ETag; conditional GC unavailable".into()));
        }
        if response.status==416{return Err(NarouError::Platform(format!("legacy ETag lookup failed with status {}",response.status)));}
        response.header("etag").filter(|etag|!etag.is_empty()).map(|etag|Some(etag.to_owned())).ok_or_else(||NarouError::Platform("legacy object omitted ETag; conditional GC unavailable".into()))
    })}
    fn delete_legacy_if_match<'a>(&'a self,logical:&'a ObjectKey,pool:&'a ObjectKey,etag:&'a str)->PlatformFuture<'a,Result<()>>{Box::pin(async move{
        if super::transfer_stage::illustration_pool_key(logical)?!=*pool||logical==pool||etag.is_empty(){return Err(NarouError::Platform("invalid legacy GC identity".into()));}
        let(response,_)=self.send(HttpMethod::Delete,&self.location.legacy_object_url(logical),&[("if-match",etag)],None,Some(64*1024)).await?;
        if response.status==404{return Ok(());}streaming::require_status(&response,&[200,204],"conditional legacy physical delete")
    })}
    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        Box::pin(self.stat_object(key))
    }

    fn read_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        Box::pin(self.stream_read(key))
    }

    fn read_range<'a>(
        &'a self, key: &'a ObjectKey, range: std::ops::Range<u64>,
    ) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(self.range_read(key, range))
    }

    fn read_stream_range<'a>(&'a self, key: &'a ObjectKey, range: std::ops::Range<u64>) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        Box::pin(self.stream_range(key, range))
    }

    fn write_stream_once<'a>(&'a self, key: &'a ObjectKey, stream: AssetStream, expected_size: u64, expected_sha256: &'a str) -> PlatformFuture<'a, Result<super::WriteOnce>> {
        Box::pin(self.conditional_stream_write(key, stream, expected_size, expected_sha256))
    }

    fn write_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        stream: AssetStream,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move{
            if let Some(sha)=super::transfer_stage::hash_named_digest(key){
                self.conditional_stream_write(key,stream,u64::MAX,&sha).await.map(|_|())
            }else{self.multipart_write(key,stream).await}
        })
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        Box::pin(self.delete_object(key))
    }

    fn copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(self.copy_object(source, destination))
    }

    /// S3 に rename は無いので server-side copy + delete で移動する。
    fn move_or_copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            if source == destination { return Ok(()); }
            self.copy_object(source, destination).await?;
            self.delete_object(source).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::http::HttpResponse;
    use crate::platform::mocks::MockHttpClient;
    use crate::platform::{ObjectPrefix, SystemClock};

    const ENDPOINT: &str = "https://s3.example.com";

    fn store(http: Arc<dyn HttpClient>) -> S3Store {
        S3Store::new(
            S3StoreConfig {
                endpoint: ENDPOINT.to_string(),
                bucket: "bucket".to_string(),
                region: "ap-northeast-1".to_string(),
                prefix: "narou/test".to_string(),
                illustration_dedup: false,
                access_key_id: "AKIAEXAMPLE".to_string(),
                secret_access_key: "secret".to_string(),
            },
            http,
            Arc::new(SystemClock),
        )
        .unwrap()
    }

    fn key(name: &str) -> ObjectKey {
        ObjectKey::try_new(name).unwrap()
    }

    fn ok(body: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "application/yaml".to_string())],
            body: body.as_bytes().to_vec(),
        }
    }

    fn range_metadata(size: u64) -> HttpResponse {
        HttpResponse { status: 206, headers: vec![
            ("content-range".into(), format!("bytes 0-0/{size}")),
            ("etag".into(), "\"source-etag\"".into()),
        ], body: vec![0] }
    }

    /// Serves a different response for a Range GET and a plain GET so tests
    /// can reproduce Wasabi's ambiguous 416 followed by the existence probe.
    struct RangeAwareHttp {
        ranged: HttpResponse,
        plain: HttpResponse,
        requests: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }

    impl RangeAwareHttp {
        fn new(ranged: HttpResponse, plain: HttpResponse) -> Arc<Self> {
            Arc::new(Self {
                ranged,
                plain,
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn request_headers(&self) -> Vec<(String, Option<String>)> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl HttpClient for RangeAwareHttp {
        fn send<'a>(&'a self, request: HttpRequest) -> PlatformFuture<'a, Result<HttpResponse>> {
            Box::pin(async move {
                let range = request.header("range").map(str::to_owned);
                self.requests
                    .lock()
                    .unwrap()
                    .push((request.url.clone(), range.clone()));
                Ok(if range.is_some() {
                    self.ranged.clone()
                } else {
                    self.plain.clone()
                })
            })
        }

        fn send_stream<'a>(
            &'a self,
            request: HttpRequest,
        ) -> PlatformFuture<'a, Result<crate::platform::http::HttpStreamResponse>> {
            Box::pin(async move {
                let url = request.url.clone();
                let response = self.send(request).await?;
                Ok(crate::platform::http::HttpStreamResponse {
                    status: response.status,
                    url,
                    headers: response.headers,
                    body: crate::platform::staging::owned_bytes_stream(response.body),
                })
            })
        }
    }

    fn response(status: u16, headers: &[(&str, &str)], body: &[u8]) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn move_preserves_source_when_copy_success_cannot_be_confirmed() {
        for body in [
            b"<Error><Code>InternalError</Code><Message>PRIVATE_BODY_SENTINEL</Message></Error>".as_slice(),
            b"",
            b"<CopyObjectResult><ETag>etag</ETag>",
            b"<CopyObjectResult><ETag>etag</ETag></CopyObjectResult>",
            b"<CopyObjectResult><ETag></ETag><LastModified>2026-10-14T00:00:00Z</LastModified></CopyObjectResult>",
            b"<CopyObjectResult><ETag>etag</ETag><LastModified>invalid</LastModified></CopyObjectResult>",
            b"<CopyObjectResult><!--<ETag>etag</ETag><LastModified>2026-10-14T00:00:00Z</LastModified>--></CopyObjectResult>",
            b"<CopyObjectResult><![CDATA[<ETag>etag</ETag><LastModified>2026-10-14T00:00:00Z</LastModified>]]></CopyObjectResult>",
            b"<CopyObjectResult><ETag>etag</ETag><LastModified>2026-10-14T00:00:00Z</LastModified><Error/></CopyObjectResult>",
            b"<CopyObjectResult><ETag>etag</ETag><LastModified>2026-10-14T00:00:00Z</LastModified></CopyObjectResult><Error/>",
            b"\xff",
        ] {
            let http = Arc::new(MockHttpClient::new());
            let store = store(http.clone());
            let source = key("novels/site/title/挿絵/old.png");
            let destination = key("novels/site/title/挿絵/new.png");
            http.add_method_response(HttpMethod::Get, store.location.object_url(&source), range_metadata(3));
            http.add_response(store.location.object_url(&destination), HttpResponse {
                status: 200, headers: Vec::new(), body: body.to_vec(),
            });

            let error = futures::executor::block_on(AssetStore::move_or_copy(&store, &source, &destination))
                .expect_err("an uncertain copy must not remove its source");
            assert!(!error.to_string().contains("PRIVATE_BODY_SENTINEL"));
            assert!(!http.requested_urls().iter().any(|request| request.starts_with("DELETE ")));
        }
    }

    #[test]
    fn move_deletes_source_after_a_complete_copy_result() {
        let http = Arc::new(MockHttpClient::new());
        let store = store(http.clone());
        let source = key("novels/site/title/挿絵/old.png");
        let destination = key("novels/site/title/挿絵/new.png");
        let source_url = store.location.object_url(&source);
        let destination_url = store.location.object_url(&destination);
        http.add_text(&destination_url, 200,
            "<?xml version=\"1.0\"?><s3:CopyObjectResult xmlns:s3=\"http://s3.amazonaws.com/doc/2006-03-01/\"><s3:LastModified>2026-10-14T00:00:00.000Z</s3:LastModified><s3:ETag>\"opaque-etag\"</s3:ETag></s3:CopyObjectResult>");
        http.add_response(&source_url, HttpResponse { status: 204, headers: Vec::new(), body: Vec::new() });
        http.add_method_response(HttpMethod::Get, &source_url, range_metadata(3));
        http.add_method_response(HttpMethod::Get, &destination_url, range_metadata(3));

        futures::executor::block_on(AssetStore::move_or_copy(&store, &source, &destination)).unwrap();
        assert_eq!(http.requested_urls(), vec![format!("GET {source_url}"), format!("PUT {destination_url}"),
            format!("GET {destination_url}"), format!("DELETE {source_url}")]);
    }

    // PUT 直後の staging オブジェクトへの Range stat は一部の S3 互換で
    // 「実在するのに 404 / Content-Range 不明の 416」を返し得る。staging
    // ソースの copy は stat に頼らず COPY 自体で存在を確認するため、
    // GET を一切 mock しなくても完了しなければならない (pre-fix は
    // ソース stat の GET が "no canned response" で失敗する)。
    #[test]
    fn staging_copy_never_stats_source_or_destination() {
        let http = Arc::new(MockHttpClient::new());
        let store = store(http.clone());
        let source = key(".narou-staging/1700000000-0-0123456789abcdef0123456789abcdef");
        let destination = key("novels/site/title/toc.yaml");
        let destination_url = store.location.object_url(&destination);
        http.add_text(&destination_url, 200,
            "<?xml version=\"1.0\"?><CopyObjectResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LastModified>2026-11-22T00:00:00.000Z</LastModified><ETag>\"opaque-etag\"</ETag></CopyObjectResult>");

        futures::executor::block_on(AssetStore::copy(&store, &source, &destination)).unwrap();
        assert_eq!(http.requested_urls(), vec![format!("PUT {destination_url}")]);
    }

    #[test]
    fn staging_move_never_stats_and_deletes_source() {
        let http = Arc::new(MockHttpClient::new());
        let store = store(http.clone());
        let source = key(".narou-staging/1700000000-1-fedcba9876543210fedcba9876543210");
        let destination = key("novels/site/title/本文/1.yaml");
        let source_url = store.location.object_url(&source);
        let destination_url = store.location.object_url(&destination);
        http.add_text(&destination_url, 200,
            "<?xml version=\"1.0\"?><CopyObjectResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LastModified>2026-11-22T00:00:00.000Z</LastModified><ETag>\"opaque-etag\"</ETag></CopyObjectResult>");
        // staging キーの delete は journal も消すため、オブジェクトと
        // journal の両方を mock する (どちらも GET ではなく DELETE)。
        let journal_url = store.location.object_url(&key(".narou-stage-journal/1700000000-1-fedcba9876543210fedcba9876543210"));
        http.add_response(&source_url, HttpResponse { status: 204, headers: Vec::new(), body: Vec::new() });
        http.add_response(&journal_url, HttpResponse { status: 204, headers: Vec::new(), body: Vec::new() });

        futures::executor::block_on(AssetStore::move_or_copy(&store, &source, &destination)).unwrap();
        assert_eq!(http.requested_urls(), vec![format!("PUT {destination_url}"), format!("DELETE {source_url}"), format!("DELETE {journal_url}")]);
    }

    /// 実 S3 互換ストアで `write_small` → `AssetStore::copy` の staging 経路を
    /// 通す実測テスト。PUT 直後の stat が不安定な環境 (Wasabi 等) でも、
    /// staging ソースは stat に頼らず COPY 自体で存在を確認するため成功する
    /// ことを確認する。ローカル MinIO / Wasabi 等に向けて
    /// `NAROU_TEST_S3_ENDPOINT` / `NAROU_TEST_S3_BUCKET` / `NAROU_TEST_S3_REGION` /
    /// `NAROU_TEST_S3_PREFIX` / `NAROU_TEST_S3_ACCESS_KEY` / `NAROU_TEST_S3_SECRET`
    /// を設定して `--ignored` で実行する。
    #[tokio::test]
    #[ignore = "requires a reachable S3-compatible store and credentials"]
    async fn live_staging_copy_survives_immediate_copy() {
        use crate::platform::ObjectStore;
        let get = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let (Some(endpoint), Some(bucket), Some(region), Some(prefix), Some(access), Some(secret)) = (
            get("NAROU_TEST_S3_ENDPOINT"), get("NAROU_TEST_S3_BUCKET"), get("NAROU_TEST_S3_REGION"),
            get("NAROU_TEST_S3_PREFIX"), get("NAROU_TEST_S3_ACCESS_KEY"), get("NAROU_TEST_S3_SECRET"),
        ) else {
            eprintln!("skipping: NAROU_TEST_S3_* env vars not all set");
            return;
        };
        let http: Arc<dyn crate::platform::HttpClient> = Arc::new(
            crate::native::http::NativeHttpClient::new("narou_rs-s3-live-test").unwrap());
        let store = S3Store::new(S3StoreConfig {
            endpoint, bucket, region, prefix,
            illustration_dedup: false, access_key_id: access, secret_access_key: secret,
        }, http, Arc::new(SystemClock)).unwrap();

        let stamp = format!("live-copy-{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis());
        let stage = key(&format!(".narou-staging/{stamp}-0-{}", "a".repeat(32)));
        let dest = key(&format!("{stamp}/copied.bin"));
        let payload = b"staging copy live test payload".to_vec();

        store.write_small(&stage, payload.clone()).await.expect("stage write");
        // PUT 直後の stat が不安定でも copy は COPY 自体で存在を確認する。
        AssetStore::copy(&store, &stage, &dest).await.expect("stage->dest copy");
        let copied = store.read_small(&dest).await.expect("read dest").expect("dest exists");
        assert_eq!(copied, payload);
        ObjectStore::delete(&store, &stage).await.ok();
        ObjectStore::delete(&store, &dest).await.ok();
    }

    #[test]
    fn write_small_signs_a_put_with_the_content_type() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/toc.yaml",
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            },
        );
        let store = store(http.clone());
        futures::executor::block_on(ObjectStore::write_small(
            &store,
            &key("novels/site/title/toc.yaml"),
            b"body".to_vec(),
        ))
        .unwrap();

        assert_eq!(
            http.requested_urls(),
            vec!["PUT https://s3.example.com/bucket/narou/test/novels/site/title/toc.yaml"]
        );
        let (_, headers) = http.sent_requests().into_iter().next().unwrap();
        let header = |name: &str| {
            headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        assert_eq!(header("content-type").as_deref(), Some("application/yaml"));
        assert!(
            header("authorization")
                .unwrap()
                .starts_with("AWS4-HMAC-SHA256 ")
        );
        assert!(
            header("authorization")
                .unwrap()
                .contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date")
        );
        assert_eq!(http.sent_bodies(), vec![Some(b"body".to_vec())]);
    }

    #[test]
    fn read_small_returns_none_for_missing_objects() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/toc.yaml",
            HttpResponse {
                status: 404,
                headers: Vec::new(),
                body: b"<Error/>".to_vec(),
            },
        );
        let store = store(http.clone());
        let data = futures::executor::block_on(ObjectStore::read_small(
            &store,
            &key("novels/site/title/toc.yaml"),
        ))
        .unwrap();
        assert!(data.is_none());
    }

    #[test]
    fn read_small_returns_the_stored_bytes() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/toc.yaml",
            ok("toc: 1"),
        );
        let store = store(http);
        let data = futures::executor::block_on(ObjectStore::read_small(
            &store,
            &key("novels/site/title/toc.yaml"),
        ))
        .unwrap();
        assert_eq!(data.as_deref(), Some(&b"toc: 1"[..]));
    }

    #[test]
    fn stat_reads_the_size_from_a_range_response() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/illustration_cache.yaml",
            HttpResponse {
                status: 206,
                headers: vec![
                    ("content-range".to_string(), "bytes 0-0/4096".to_string()),
                    ("etag".to_string(), "\"abc123\"".to_string()),
                    (
                        "last-modified".to_string(),
                        "Mon, 01 Sep 2025 10:00:00 GMT".to_string(),
                    ),
                ],
                body: b"x".to_vec(),
            },
        );
        let store = store(http.clone());
        let metadata = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/illustration_cache.yaml"),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(metadata.size, 4096);
        assert_eq!(metadata.etag.as_deref(), Some("abc123"));
        assert!(metadata.last_modified.is_some());
        let (_, headers) = http.sent_requests().into_iter().next().unwrap();
        assert!(
            headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("range") && value == "bytes=0-0")
        );
    }

    #[test]
    fn stat_reports_zero_length_object_for_416_empty_range() {
        // `bytes */0` is ambiguous between a missing key and a zero-byte
        // object. The plain-GET probe confirms the empty object is real.
        let http = RangeAwareHttp::new(
            response(416, &[("content-range", "bytes */0")], b""),
            response(
                200,
                &[("content-length", "0"), ("etag", "\"empty-etag\"")],
                b"",
            ),
        );
        let store = store(http.clone());
        let metadata = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/novel.txt"),
        ))
        .unwrap()
        .expect("a 416 with bytes */0 must report a zero-length object, not a missing one");
        assert_eq!(metadata.size, 0);
        assert_eq!(metadata.etag.as_deref(), Some("empty-etag"));
        let requests = http.request_headers();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1.as_deref(), Some("bytes=0-0"));
        assert_eq!(requests[1].1, None, "existence probe must not send Range");
    }

    #[test]
    fn stat_keeps_nonempty_416_as_out_of_range_error() {
        // 存在するオブジェクトへの範囲超過は `bytes */N` (N>0) で返る。
        // これは欠落ではないため、metadata_size が範囲外エラーとして返す。
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/novel.txt",
            HttpResponse {
                status: 416,
                headers: vec![("content-range".to_string(), "bytes */10".to_string())],
                body: Vec::new(),
            },
        );
        let store = store(http);
        let error = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/novel.txt"),
        ))
        .expect_err("a 416 with bytes */N is an out-of-range error, not a missing object");
        assert!(error.to_string().contains("S3 metadata GET failed with status 416"));
    }

    #[test]
    fn stat_probes_headerless_416_and_reports_missing_key() {
        // Wasabi returns a header-less 416 for a missing key. Only the plain
        // GET's 404 may turn that into absence.
        let http = RangeAwareHttp::new(response(416, &[], b""), response(404, &[], b""));
        let store = store(http.clone());
        let metadata = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/novel.txt"),
        ))
        .unwrap();
        assert!(metadata.is_none());
        let requests = http.request_headers();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1.as_deref(), Some("bytes=0-0"));
        assert_eq!(requests[1].1, None);
    }

    #[test]
    fn stat_reports_zero_byte_object_after_wasabi_headerless_416() {
        // Reproduces Wasabi: Range bytes=0-0 on a real 0-byte object returns
        // 416 without Content-Range, while a normal GET returns 200 with
        // Content-Length: 0. This must not be reported as missing.
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(
                200,
                &[
                    ("content-length", "0"),
                    ("etag", "\"wasabi-empty\""),
                    ("content-type", "application/octet-stream"),
                ],
                b"",
            ),
        );
        let store = store(http.clone());
        let metadata = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/本文/.version"),
        ))
        .unwrap()
        .expect("a confirmed zero-byte object must be returned as metadata");
        assert_eq!(metadata.size, 0);
        assert_eq!(metadata.etag.as_deref(), Some("wasabi-empty"));
        assert_eq!(metadata.content_type.as_deref(), Some("application/octet-stream"));
        let requests = http.request_headers();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1.as_deref(), Some("bytes=0-0"));
        assert_eq!(requests[1].1, None);
    }

    #[test]
    fn stat_reports_confirmed_nonempty_object_after_headerless_416() {
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "4")], b"abcd"),
        );
        let store = store(http);
        let metadata = futures::executor::block_on(ObjectStore::stat(
            &store,
            &key("novels/site/title/novel.txt"),
        ))
        .unwrap()
        .expect("the plain GET confirmed the object exists");
        assert_eq!(metadata.size, 4);
    }

    #[test]
    fn stat_rejects_failed_or_malformed_existence_probe() {
        for (plain, expected) in [
            (response(403, &[], b""), "probe failed with status 403"),
            (response(416, &[], b""), "probe failed with status 416"),
            (
                response(200, &[], b""),
                "metadata omitted a valid Content-Length",
            ),
        ] {
            let http = RangeAwareHttp::new(response(416, &[], b""), plain);
            let store = store(http);
            let error = futures::executor::block_on(ObjectStore::stat(
                &store,
                &key("novels/site/title/novel.txt"),
            ))
            .expect_err("a failed or malformed probe must not be treated as absent")
            .to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn range_read_probes_ambiguous_416_and_reports_missing_key() {
        for headers in [
            &[][..],
            &[("content-range", "bytes */0")][..],
        ] {
            let http = RangeAwareHttp::new(response(416, headers, b""), response(404, &[], b""));
            let store = store(http.clone());
            let data = futures::executor::block_on(AssetStore::read_range(
                &store,
                &key("novels/site/title/novel.txt"),
                0..4,
            ))
            .unwrap();
            assert!(data.is_none());
            assert_eq!(http.request_headers().len(), 2);
        }
    }

    #[test]
    fn range_read_treats_confirmed_zero_byte_object_as_existing() {
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "0")], b""),
        );
        let store = store(http);
        let empty = futures::executor::block_on(AssetStore::read_range(
            &store,
            &key("novels/site/title/novel.txt"),
            0..0,
        ))
        .unwrap();
        assert_eq!(empty, Some(Vec::new()));
        let error = futures::executor::block_on(AssetStore::read_range(
            &store,
            &key("novels/site/title/novel.txt"),
            0..4,
        ))
        .expect_err("a non-empty range on a zero-byte object is out of range");
        assert!(error.to_string().contains("asset range exceeds object"), "{error}");
    }

    #[test]
    fn range_read_rejects_headerless_416_for_range_inside_existing_object() {
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "4")], b"abcd"),
        );
        let store = store(http);
        let data = futures::executor::block_on(AssetStore::read_range(
            &store,
            &key("novels/site/title/novel.txt"),
            0..4,
        ));
        let error = data.expect_err("an existing object must not be reported missing").to_string();
        assert!(error.contains("unsatisfiable for an existing object"), "{error}");
    }

    #[test]
    fn range_read_rejects_nonempty_416_at_zero_offset() {
        let http = Arc::new(MockHttpClient::new());
        let url = "https://s3.example.com/bucket/narou/test/novels/site/title/novel.txt";
        http.add_response(url, response(416, &[("content-range", "bytes */10")], b""));
        let store = store(http);
        let error = futures::executor::block_on(AssetStore::read_range(
            &store,
            &key("novels/site/title/novel.txt"),
            0..4,
        ))
        .expect_err("a known non-empty object is never absent");
        assert!(error.to_string().contains("asset range exceeds object"), "{error}");
    }

    #[test]
    fn stream_range_reads_zero_byte_object_after_wasabi_headerless_416() {
        for range in [0..0, 0..u64::MAX] {
            let http = RangeAwareHttp::new(
                response(416, &[], b""),
                response(
                    200,
                    &[("content-length", "0"), ("etag", "\"empty-etag\"")],
                    b"",
                ),
            );
            let store = store(http.clone());
            let stream = futures::executor::block_on(AssetStore::read_stream_range(
                &store,
                &key("novels/site/title/本文/.version"),
                range.clone(),
            ))
            .unwrap()
            .expect("a zero-byte object must yield an empty stream");
            let bytes = futures::executor::block_on(async {
                use futures::StreamExt;
                let mut stream = stream;
                let mut bytes = Vec::new();
                while let Some(chunk) = stream.next().await {
                    bytes.extend_from_slice(&chunk.unwrap());
                }
                bytes
            });
            assert!(bytes.is_empty());
            let requests = http.request_headers();
            assert_eq!(requests.len(), 2, "range={range:?}");
            assert_eq!(requests[1].1, None, "probe must use plain GET");
        }
    }

    #[test]
    fn stream_range_probes_ambiguous_416_and_keeps_anomalies_as_errors() {
        // Missing key: the plain GET returns 404.
        let http = RangeAwareHttp::new(response(416, &[], b""), response(404, &[], b""));
        let s3 = store(http);
        assert!(futures::executor::block_on(AssetStore::read_stream_range(
            &s3,
            &key("novels/site/title/novel.txt"),
            0..u64::MAX,
        ))
        .unwrap()
        .is_none());

        // Existing non-empty object that still answers a satisfiable range with 416.
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "4")], b"abcd"),
        );
        let s3 = store(http);
        let error = match futures::executor::block_on(AssetStore::read_stream_range(
            &s3,
            &key("novels/site/title/novel.txt"),
            0..u64::MAX,
        )) {
            Ok(_) => panic!("an existing object must not be reported missing"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("unsatisfiable for an existing object"), "{error}");

        // Zero-byte object with a finite range extending past its end.
        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "0")], b""),
        );
        let s3 = store(http);
        let error = match futures::executor::block_on(AssetStore::read_stream_range(
            &s3,
            &key("novels/site/title/novel.txt"),
            0..4,
        )) {
            Ok(_) => panic!("a non-empty range on a zero-byte object must fail"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("asset range exceeds object"), "{error}");
    }

    #[test]
    fn stream_range_if_match_checks_etag_after_probe() {
        let make = || {
            RangeAwareHttp::new(
                response(416, &[], b""),
                response(
                    200,
                    &[("content-length", "0"), ("etag", "\"fresh-etag\"")],
                    b"",
                ),
            )
        };
        let http = make();
        let s3 = store(http);
        let key = key("novels/site/title/本文/.version");
        let error = match futures::executor::block_on(s3.read_stream_range_if_match(
            &key,
            0..u64::MAX,
            "stale-etag",
        )) {
            Ok(_) => panic!("a changed ETag must be rejected"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("S3 target generation changed"), "{error}");

        let http = make();
        let s3 = store(http);
        assert!(futures::executor::block_on(s3.read_stream_range_if_match(
            &key,
            0..u64::MAX,
            "fresh-etag",
        ))
        .unwrap()
        .is_some());
    }

    #[test]
    fn pool_stat_and_legacy_etag_probe_wasabi_headerless_416() {
        let hex = "1187327c6d0f0b0b19b33ab211a549023aa9a41f359c6d0a827d7bd99f8d5994";
        let pool_key = key(&format!("novels/site/title/挿絵/{hex}.png"));

        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "0")], b""),
        );
        let store = dedup_store(http);
        assert_eq!(
            futures::executor::block_on(store.pool_stat(&pool_key)).unwrap(),
            None,
            "an empty dedup pool object is treated as absent"
        );

        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(200, &[("content-length", "7")], b"1234567"),
        );
        let store = dedup_store(http);
        assert_eq!(
            futures::executor::block_on(store.pool_stat(&pool_key)).unwrap(),
            Some(7)
        );

        let http = RangeAwareHttp::new(
            response(416, &[], b""),
            response(
                200,
                &[("content-length", "0"), ("etag", "\"legacy-etag\"")],
                b"",
            ),
        );
        let store = dedup_store(http);
        assert_eq!(
            futures::executor::block_on(AssetStore::legacy_etag(&store, &pool_key)).unwrap(),
            Some("\"legacy-etag\"".to_string()),
            "legacy_etag preserves the wire ETag used by If-Match"
        );

        let http = RangeAwareHttp::new(response(416, &[], b""), response(404, &[], b""));
        let store = dedup_store(http);
        assert_eq!(
            futures::executor::block_on(AssetStore::legacy_etag(&store, &pool_key)).unwrap(),
            None
        );
    }

    #[test]
    fn range_read_keeps_mid_offset_416_as_out_of_range() {
        // 先頭からの欠落とは区別し、既存オブジェクトより長い範囲の 416 は
        // 「範囲超過」エラーを維持する (切り詰め検出を潰さない)。
        let http = Arc::new(MockHttpClient::new());
        let url = "https://s3.example.com/bucket/narou/test/novels/site/title/novel.txt";
        http.add_response(
            url,
            HttpResponse {
                status: 416,
                headers: vec![("content-range".to_string(), "bytes */10".to_string())],
                body: Vec::new(),
            },
        );
        let store = store(http);
        let error = futures::executor::block_on(AssetStore::read_range(
            &store,
            &key("novels/site/title/novel.txt"),
            8..12,
        ))
        .expect_err("a mid-offset 416 must remain an out-of-range error");
        assert!(error.to_string().contains("asset range exceeds object"));
    }

    #[test]
    fn list_page_maps_storage_keys_back_to_logical_keys() {
        let http = Arc::new(MockHttpClient::new());
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>next-token</NextContinuationToken>
  <Contents>
    <Key>narou/test/novels/site/title/挿絵/0001.jpg</Key>
    <Size>2048</Size><ETag>&quot;e1&quot;</ETag>
  </Contents>
  <Contents>
    <Key>narou/test/novels/site/</Key>
    <Size>0</Size>
  </Contents>
</ListBucketResult>"#;
        http.add_response(
            "https://s3.example.com/bucket?encoding-type=url&list-type=2&max-keys=10&prefix=narou%2Ftest%2Fnovels%2Fsite%2Ftitle%2F%E6%8C%BF%E7%B5%B5",
            HttpResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "application/xml".to_string())],
                body: body.as_bytes().to_vec(),
            },
        );
        let store = store(http);
        let request = ObjectListRequest::new(
            ObjectPrefix::new("novels/site/title/挿絵").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let page = futures::executor::block_on(ObjectStore::list_page(&store, &request)).unwrap();
        assert_eq!(page.objects.len(), 1);
        assert_eq!(
            page.objects[0].key.as_ref(),
            "novels/site/title/挿絵/0001.jpg"
        );
        assert_eq!(page.objects[0].size, 2048);
        assert_eq!(page.next_cursor.as_deref(), Some("next-token"));
    }

    #[test]
    fn list_page_matches_namespace_containing_spaces() {
        let http = Arc::new(MockHttpClient::new());
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <EncodingType>url</EncodingType>
  <IsTruncated>false</IsTruncated>
  <Contents>
    <Key>narou/test/novels/a104027632+%E3%83%81%E3%83%AA%E3%82%A2%E3%82%AA/toc.yaml</Key>
    <Size>321</Size>
  </Contents>
  <Contents>
    <Key>narou/test/novels/another+title/toc.yaml</Key>
    <Size>654</Size>
  </Contents>
</ListBucketResult>"#;
        let store = store(http.clone());
        let request = ObjectListRequest::new(
            ObjectPrefix::new("novels/a104027632 チリアオ").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let url = store.location.list_url(request.prefix.as_ref(), 10, None);
        http.add_text(&url, 200, body);

        let page = futures::executor::block_on(ObjectStore::list_page(&store, &request)).unwrap();
        assert_eq!(page.objects.len(), 1);
        assert_eq!(
            page.objects[0].key.as_ref(),
            "novels/a104027632 チリアオ/toc.yaml"
        );
        assert_eq!(page.objects[0].size, 321);
    }

    #[test]
    fn list_page_rejects_non_listing_success_bodies() {
        for body in [
            "",
            " \r\n\t ",
            "<html><body>PRIVATE_BODY_SENTINEL</body></html>",
            "<Error><Code>AccessDenied</Code><Message>PRIVATE_BODY_SENTINEL</Message></Error>",
            "<ListBucketResult><IsTruncated>false</IsTruncated>",
            "<ListBucketResult></OtherResult>",
            "<s3:ListBucketResult xmlns:s3=\"urn:s3\"></other:ListBucketResult>",
            "<:ListBucketResult></:ListBucketResult>",
            "<a:b:ListBucketResult></a:b:ListBucketResult>",
            "<html><ListBucketResult></ListBucketResult></html>",
            "<!-- <ListBucketResult></ListBucketResult> -->",
            "<![CDATA[<ListBucketResult></ListBucketResult>]]>",
            "<ListBucketResult><!-- </ListBucketResult>",
            "<ListBucketResult><![CDATA[</ListBucketResult>",
            "<ListBucketResult></ListBucketResult>PRIVATE_BODY_SENTINEL",
            "<ListBucketResult></ListBucketResult><ListBucketResult></ListBucketResult>",
        ] {
            let error = match list_page_from_response(body) {
                Ok(_) => panic!("a non-listing HTTP 200 response must fail"),
                Err(error) => error,
            };
            assert!(matches!(error, NarouError::Platform(ref message)
                if message == "ListObjectsV2 response has an invalid ListBucketResult envelope"));
        }
    }

    #[test]
    fn list_page_accepts_empty_listing_envelope_variants() {
        for body in [
            "<ListBucketResult></ListBucketResult>",
            "<ListBucketResult/>",
            "<ListBucketResult><!-- </ListBucketResult> --></ListBucketResult>",
            "<ListBucketResult><![CDATA[</ListBucketResult>]]></ListBucketResult>",
            "<ListBucketResult note=\"a > b\"><IsTruncated>false</IsTruncated></ListBucketResult>",
            "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><IsTruncated>false</IsTruncated></ListBucketResult>\n",
            "<s3:ListBucketResult xmlns:s3=\"http://s3.amazonaws.com/doc/2006-03-01/\"><s3:IsTruncated>false</s3:IsTruncated></s3:ListBucketResult>",
            "<s3:ListBucketResult xmlns:s3=\"http://s3.amazonaws.com/doc/2006-03-01/\" />",
        ] {
            let page = list_page_from_response(body).unwrap();
            assert!(page.objects.is_empty());
            assert!(page.next_cursor.is_none());
        }
    }

    #[test]
    fn list_page_accepts_populated_namespace_variants() {
        for (prefix, second) in [("", ""), ("s3:", "s3:"), ("s3:", "")] {
            let namespace = if prefix.is_empty() { "xmlns" } else { "xmlns:s3" };
            let body = format!(
                "<?xml version=\"1.0\"?><{prefix}ListBucketResult {namespace}=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                 <{prefix}IsTruncated>true</{prefix}IsTruncated>\
                 <{prefix}NextContinuationToken>next%2Ftoken</{prefix}NextContinuationToken>\
                 <{prefix}Contents><{prefix}Key>narou/test/novels/a%20%26%20b.yaml</{prefix}Key>\
                 <{prefix}Size>12</{prefix}Size><{prefix}ETag>&quot;etag&quot;</{prefix}ETag></{prefix}Contents>\
                 <{second}Contents><{second}Key>narou/test/novels/c.yaml</{second}Key>\
                 <{second}Size>34</{second}Size></{second}Contents>\
                 </{prefix}ListBucketResult>"
            );
            let page = list_page_from_response(&body).unwrap();
            assert_eq!(page.objects.len(), 2);
            assert_eq!(page.objects[0].key.as_ref(), "novels/a & b.yaml");
            assert_eq!(page.objects[0].size, 12);
            assert_eq!(page.objects[0].etag.as_deref(), Some("etag"));
            assert_eq!(page.objects[1].key.as_ref(), "novels/c.yaml");
            assert_eq!(page.objects[1].size, 34);
            assert_eq!(page.next_cursor.as_deref(), Some("next/token"));
        }
    }

    fn list_page_from_response(body: &str) -> Result<ObjectListPage> {
        let http = Arc::new(MockHttpClient::new());
        let store = store(http.clone());
        let request = ObjectListRequest::new(
            ObjectPrefix::new("novels/").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let url = store.location.list_url(request.prefix.as_ref(), 10, None);
        http.add_text(&url, 200, body);
        let result = futures::executor::block_on(ObjectStore::list_page(&store, &request));
        assert_eq!(http.requested_urls(), vec![format!("GET {url}")]);
        result
    }

    #[test]
    fn list_page_redacts_s3_error_body() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket?encoding-type=url&list-type=2&max-keys=10&prefix=narou%2Ftest%2Fnovels%2Fsite%2Ftitle%2F%E6%8C%BF%E7%B5%B5",
            HttpResponse {
                status: 403,
                headers: vec![("content-type".to_string(), "application/xml".to_string())],
                body: br#"<?xml version="1.0"?><Error><Code>AccessDenied</Code><Message>PRIVATE_BODY_SENTINEL</Message><AWSAccessKeyId>PRIVATE_KEY_IDENTIFIER</AWSAccessKeyId><SignatureProvided>PRIVATE_SIGNATURE_SENTINEL</SignatureProvided></Error>"#
                    .to_vec(),
            },
        );
        let store = store(http);
        let request = ObjectListRequest::new(
            ObjectPrefix::new("novels/site/title/挿絵").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let error = match futures::executor::block_on(ObjectStore::list_page(&store, &request)) {
            Ok(_) => panic!("a 403 LIST response must fail"),
            Err(error) => error,
        };
        let message = error.to_string();
        assert!(message.contains("403"), "{message}");
        assert!(message.contains("AccessDenied"), "{message}");
        assert!(!message.contains("PRIVATE_"), "{message}");
        assert!(!message.contains("<Error>"), "{message}");
        assert!(
            message.contains("endpoint-host=s3.example.com"),
            "{message}"
        );
    }

    #[test]
    fn logical_key_hides_the_dedup_illustration_pool() {
        let http = Arc::new(MockHttpClient::new());
        let body = r#"<?xml version="1.0"?><ListBucketResult>
  <Contents><Key>narou/test/illustrations/EYcyfG0PCwsZszqyEaVJAjqppB81nG0Kgn172Z-NWZQ.png</Key><Size>10</Size></Contents>
  <Contents><Key>narou/test/novels/site/title/挿絵/0001.jpg</Key><Size>20</Size></Contents>
</ListBucketResult>"#;
        http.add_response(
            "https://s3.example.com/bucket?encoding-type=url&list-type=2&max-keys=10&prefix=narou%2Ftest%2F",
            HttpResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "application/xml".to_string())],
                body: body.as_bytes().to_vec(),
            },
        );
        let store = store(http);
        let request = ObjectListRequest::new(
            ObjectPrefix::new("").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let page = futures::executor::block_on(ObjectStore::list_page(&store, &request)).unwrap();
        let keys: Vec<&str> = page.objects.iter().map(|m| m.key.as_ref()).collect();
        // プール (`illustrations/`) は論理キーに現れず、通常キーだけが残る。
        assert!(!keys.iter().any(|k| k.starts_with("illustrations/")), "{keys:?}");
        assert!(keys.contains(&"novels/site/title/挿絵/0001.jpg"), "{keys:?}");
    }

    #[test]
    fn delete_accepts_a_missing_object() {
        let http = Arc::new(MockHttpClient::new());
        http.add_response(
            "https://s3.example.com/bucket/narou/test/novels/site/title/%E6%8C%BF%E7%B5%B5/0001.jpg",
            HttpResponse {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            },
        );
        let store = store(http.clone());
        futures::executor::block_on(ObjectStore::delete(
            &store,
            &key("novels/site/title/挿絵/0001.jpg"),
        ))
        .unwrap();
        assert_eq!(
            http.requested_urls(),
            vec![
                "DELETE https://s3.example.com/bucket/narou/test/novels/site/title/%E6%8C%BF%E7%B5%B5/0001.jpg"
            ]
        );
    }

    #[test]
    fn presign_storage_key_prepends_the_deployment_prefix() {
        // `store()` is configured with prefix `narou/test`; reference rows
        // hold bucket-relative blob keys without it.
        let store = store(Arc::new(MockHttpClient::new()));
        let url = store.presign_storage_key("content/abc123.bin", 300);
        assert!(
            url.starts_with("https://s3.example.com/bucket/narou/test/content/abc123.bin"),
            "{url}"
        );
        assert!(url.contains("X-Amz-Signature="), "{url}");
        assert!(url.contains("X-Amz-Expires=300"), "{url}");
        // A leading slash on the blob key must not produce a double slash
        // or a path outside the prefix.
        let url = store.presign_storage_key("/illustrations/poolkey.png", 300);
        assert!(
            url.starts_with("https://s3.example.com/bucket/narou/test/illustrations/poolkey.png"),
            "{url}"
        );
        // Without a configured prefix the bucket-relative key is signed as-is.
        let local = S3Store::new(
            S3StoreConfig {
                endpoint: "http://127.0.0.1:9000".to_string(),
                bucket: "bucket".to_string(),
                region: "us-east-1".to_string(),
                prefix: String::new(),
                illustration_dedup: true,
                access_key_id: "minio".to_string(),
                secret_access_key: "minio123".to_string(),
            },
            Arc::new(MockHttpClient::new()),
            Arc::new(SystemClock),
        )
        .unwrap();
        let url = local.presign_storage_key("content/abc123.bin", 60);
        assert!(url.starts_with("http://127.0.0.1:9000/bucket/content/abc123.bin"), "{url}");
    }

    #[test]
    fn presign_get_url_carries_the_signature_and_keeps_the_endpoint_scheme() {
        let http = Arc::new(MockHttpClient::new());
        let store = store(http);
        let url = store.presign_get_url(&key("novels/site/title/挿絵/0001.jpg"), 3600);
        assert!(
            url.starts_with("https://s3.example.com/bucket/narou/test/"),
            "{url}"
        );
        assert!(url.contains("X-Amz-Signature="), "{url}");
        assert!(url.contains("X-Amz-Expires=3600"), "{url}");

        let local = S3Store::new(
            S3StoreConfig {
                endpoint: "http://127.0.0.1:9000".to_string(),
                bucket: "bucket".to_string(),
                region: "us-east-1".to_string(),
                prefix: String::new(),
                illustration_dedup: false,
                access_key_id: "minio".to_string(),
                secret_access_key: "minio123".to_string(),
            },
            Arc::new(MockHttpClient::new()),
            Arc::new(SystemClock),
        )
        .unwrap();
        let url = local.presign_get_url(&key("novels/site/title/挿絵/0001.jpg"), 60);
        assert!(url.starts_with("http://127.0.0.1:9000/bucket/"), "{url}");
        // 非 ASCII キーは一度だけ encode される (`%25E3` は二重エンコードの兆候)。
        assert!(url.contains("%E6%8C%BF%E7%B5%B5"), "{url}");
        assert!(!url.contains("%25"), "{url}");
    }

    #[test]
    fn a_half_configured_store_fails_loudly() {
        let http = Arc::new(MockHttpClient::new());
        let error = match S3Store::new(
            S3StoreConfig {
                endpoint: ENDPOINT.to_string(),
                bucket: "bucket".to_string(),
                region: "ap-northeast-1".to_string(),
                prefix: String::new(),
                illustration_dedup: false,
                access_key_id: String::new(),
                secret_access_key: "secret".to_string(),
            },
            http.clone(),
            Arc::new(SystemClock),
        ) {
            Ok(_) => panic!("a store without credentials must not build"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("credentials"), "{error}");
        assert_eq!(http.request_count(), 0);
    }

    #[test]
    fn list_failure_compares_real_signed_request_without_echoing_it() {
        struct FixedClock;
        impl Clock for FixedClock {
            fn now_utc(&self) -> chrono::DateTime<chrono::Utc> {
                chrono::DateTime::from_timestamp(1_770_000_000, 0).unwrap()
            }
        }
        let http = Arc::new(MockHttpClient::new());
        let mut store = store(http.clone());
        store.clock = Arc::new(FixedClock);
        let request = ObjectListRequest::new(
            ObjectPrefix::new("novels/site/title/挿絵").unwrap(),
            std::num::NonZeroUsize::new(10).unwrap(),
        );
        let url = store.location.list_url(request.prefix.as_ref(), 10, None);
        http.add_text(&url, 403, "<Error><Code>AccessDenied</Code></Error>");
        let (_, signed) =
            futures::executor::block_on(store.send(HttpMethod::Get, &url, &[], None, None)).unwrap();
        let signature = signed.authorization.rsplit_once("Signature=").unwrap().1;
        let bytes = signed
            .string_to_sign
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        http.add_text(&url, 403, format!(
            "<Error><Code>SignatureDoesNotMatch</Code><Message>PRIVATE_BODY_SENTINEL</Message>\
             <AWSAccessKeyId>AKIAEXAMPLE</AWSAccessKeyId><SignatureProvided>{signature}</SignatureProvided>\
             <StringToSign>{}</StringToSign><StringToSignBytes>{bytes}</StringToSignBytes></Error>",
            signed.string_to_sign.replace('\n', "\\n"),
        ));
        let error = match futures::executor::block_on(store.list_objects(&request)) {
            Ok(_) => panic!("a 403 LIST response must fail"),
            Err(error) => error.to_string(),
        };
        for expected in [
            "normalized string-to-sign matches",
            "SignatureProvided=match",
            "AWSAccessKeyId=match",
            "StringToSignBytes=match",
            "self-test=pass",
        ] {
            assert!(error.contains(expected), "{error}");
        }
        for private in [
            "PRIVATE_BODY_SENTINEL",
            "AKIAEXAMPLE",
            signature,
            &signed.authorization,
            &bytes,
        ] {
            assert!(!error.contains(private));
        }
        assert!(!error.contains(signed.string_to_sign.rsplit_once('\n').unwrap().1));
    }

    #[test]
    fn diagnostic_location_redacts_userinfo_paths_and_nonstandard_regions() {
        let mut store = store(Arc::new(MockHttpClient::new()));
        store.host =
            "private-user:PRIVATE_PASSWORD@example.invalid:9443/private/path?token=PRIVATE_QUERY"
                .to_string();
        store.region = "PRIVATE_REGION_SENTINEL".to_string();
        store.credential_sources = Some(("environment", "local-setting"));
        let diagnostic = store.diagnostic_location();
        assert!(diagnostic.contains("endpoint-host=example.invalid:9443"));
        assert!(diagnostic.contains("region=<redacted>"));
        assert!(diagnostic.contains("access-key-source=environment; secret-source=local-setting"));
        assert!(!diagnostic.contains("PRIVATE"));
        assert!(!diagnostic.contains("private"));
        for region in ["ap-northeast-2", "us-east-1", "us-gov-west-1", "auto"] {
            assert_eq!(diagnostic_region(region), region);
        }
        for region in [
            "",
            "secret",
            "ap-PRIVATE-2",
            "ap-northeast-2\nSECRET",
            "us-secret-123",
            "us-secret-1",
        ] {
            assert_eq!(diagnostic_region(region), "<redacted>");
        }
    }

    #[test]
    fn signature_hint_reports_matching_digests() {
        let signed = s3_sigv4::sign(
            &s3_sigv4::RequestToSign {
                method: "GET",
                host: "s3.example.com",
                path: "/bucket",
                query: "list-type=2",
                headers: &[],
                payload_sha256: &s3_sigv4::payload_sha256(&[]),
                amz_date: "20261001T000000Z",
            },
            &s3_sigv4::Credentials {
                access_key_id: "AK",
                secret_access_key: "SK",
            },
            "us-east-1",
            "s3",
        );
        for server_value in [
            signed.string_to_sign.replace('\n', "\\n"),
            signed.string_to_sign.clone(),
            signed.string_to_sign.replace('\n', "\\r\\n"),
            signed.string_to_sign.replace('\n', "\r\n"),
            signed.string_to_sign.replace('\n', "&#10;"),
            signed.string_to_sign.replace('\n', "&#xA;"),
            signed.string_to_sign.replace('\n', "&#13;&#10;"),
        ] {
            let body = format!(
                "<Error><Code>SignatureDoesNotMatch</Code>\
                 <StringToSign>{server_value}</StringToSign></Error>",
            );
            let hint = signature_mismatch_hint(&body, &signed);
            assert!(hint.contains("digest matches"), "{hint}");
            assert!(hint.contains("string-to-sign matches"), "{hint}");
            assert!(!hint.contains("digest differs"), "{hint}");
        }
        let different_scope = signed
            .string_to_sign
            .replace("/us-east-1/", "/ap-northeast-2/");
        let body = format!(
            "<Error><Code>SignatureDoesNotMatch</Code>\
             <StringToSign>{different_scope}</StringToSign></Error>",
        );
        let hint = signature_mismatch_hint(&body, &signed);
        assert!(hint.contains("string-to-sign differs"), "{hint}");
        assert!(!hint.contains("string-to-sign matches"), "{hint}");

        let (prefix, digest) = signed.string_to_sign.rsplit_once('\n').unwrap();
        let uppercase_digest = format!("{prefix}\n{}", digest.to_ascii_uppercase());
        let body = format!(
            "<Error><Code>SignatureDoesNotMatch</Code>\
             <StringToSign>{uppercase_digest}</StringToSign></Error>",
        );
        let hint = signature_mismatch_hint(&body, &signed);
        assert!(hint.contains("digest matches"), "{hint}");
        assert!(hint.contains("string-to-sign differs"), "{hint}");

        for malformed in [
            "unparsed response",
            "AWS4-HMAC-SHA256\\nshort\\nscope\\nnot-a-digest",
        ] {
            let body = format!(
                "<Error><Code>SignatureDoesNotMatch</Code>\
                 <StringToSign>{malformed}</StringToSign></Error>",
            );
            assert!(signature_mismatch_hint(&body, &signed).is_empty());
        }
    }

    #[test]
    fn signature_hint_reports_different_digests() {
        let signed = s3_sigv4::sign(
            &s3_sigv4::RequestToSign {
                method: "GET",
                host: "s3.example.com",
                path: "/bucket",
                query: "list-type=2",
                headers: &[],
                payload_sha256: &s3_sigv4::payload_sha256(&[]),
                amz_date: "20261001T000000Z",
            },
            &s3_sigv4::Credentials {
                access_key_id: "AK",
                secret_access_key: "SK",
            },
            "us-east-1",
            "s3",
        );
        let body = "<Error><Code>SignatureDoesNotMatch</Code>\
            <StringToSign>AWS4-HMAC-SHA256\n20261001T000000Z\nscope\n\
            0000000000000000000000000000000000000000000000000000000000000000\
            </StringToSign></Error>";
        let hint = signature_mismatch_hint(body, &signed);
        assert!(hint.contains("digest differs"), "{hint}");
    }

    #[test]
    fn signature_hint_is_silent_for_other_errors() {
        let signed = s3_sigv4::sign(
            &s3_sigv4::RequestToSign {
                method: "GET",
                host: "s3.example.com",
                path: "/bucket",
                query: "",
                headers: &[],
                payload_sha256: &s3_sigv4::payload_sha256(&[]),
                amz_date: "20261001T000000Z",
            },
            &s3_sigv4::Credentials {
                access_key_id: "AK",
                secret_access_key: "SK",
            },
            "us-east-1",
            "s3",
        );
        let body = "<Error><Code>AccessDenied</Code></Error>";
        assert!(signature_mismatch_hint(body, &signed).is_empty());
    }

    fn dedup_store(http: Arc<dyn HttpClient>) -> S3Store {
        S3Store::new(
            S3StoreConfig {
                endpoint: ENDPOINT.to_string(),
                bucket: "bucket".to_string(),
                region: "ap-northeast-1".to_string(),
                prefix: "narou/test".to_string(),
                illustration_dedup: true,
                access_key_id: "AKIAEXAMPLE".to_string(),
                secret_access_key: "secret".to_string(),
            },
            http,
            Arc::new(SystemClock),
        )
        .unwrap()
    }

    #[test]
    fn illustration_dedup_plan_counts_only_hex_named_legacy_objects() {
        use crate::platform::store_migration::{
            IllustrationDedupState, deduplicate_illustrations_page_with_source,
        };

        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        let hex = "1187327c6d0f0b0b19b33ab211a549023aa9a41f359c6d0a827d7bd99f8d5994";
        let list_url = store.location.list_url("novels", 500, None);
        http.add_response(
            list_url,
            HttpResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "application/xml".to_string())],
                body: format!(
                    "<ListBucketResult><IsTruncated>false</IsTruncated>\
                     <Contents><Key>narou/test/novels/site/title/挿絵/{hex}.png</Key><Size>10</Size></Contents>\
                     <Contents><Key>narou/test/novels/site/title/挿絵/i422674.png</Key><Size>10</Size></Contents>\
                     <Contents><Key>narou/test/novels/site/title/toc.yaml</Key><Size>10</Size></Contents>\
                     </ListBucketResult>"
                )
                .into_bytes(),
            },
        );

        let mut state = IllustrationDedupState::default();
        futures::executor::block_on(deduplicate_illustrations_page_with_source(
            &store, &store, &store, "plan", 500, &mut state,
        ))
        .unwrap();

        assert_eq!(state.planned, 1, "hex 名の挿絵だけを数える");
        assert_eq!(state.skipped_non_hex, 1, "mitemin の iNNN は対象外");
        assert!(state.done);
        assert!(state.failed.is_empty());
    }

    #[test]
    fn presign_get_url_prefer_existing_falls_back_to_legacy_layout() {
        let hex = "1187327c6d0f0b0b19b33ab211a549023aa9a41f359c6d0a827d7bd99f8d5994";
        let key = key(&format!("novels/site/title/挿絵/{hex}.png"));

        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        http.add_response(
            store.location.object_url(&key),
            HttpResponse {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            },
        );
        let url = futures::executor::block_on(
            store.presign_get_url_prefer_existing(&key, 60),
        )
        .unwrap();
        assert!(url.contains("%E6%8C%BF%E7%B5%B5"), "legacy URL: {url}");
        assert!(!url.contains("illustrations"), "legacy URL: {url}");

        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        http.add_response(
            store.location.object_url(&key),
            HttpResponse {
                status: 206,
                headers: vec![
                    ("content-range".to_string(), "bytes 0-0/10".to_string()),
                    ("content-length".to_string(), "1".to_string()),
                ],
                body: b"x".to_vec(),
            },
        );
        let url = futures::executor::block_on(
            store.presign_get_url_prefer_existing(&key, 60),
        )
        .unwrap();
        assert!(url.contains("illustrations"), "pool URL: {url}");
    }

    #[test]
    fn stat_with_presigned_get_probes_each_layout_at_most_once() {
        let hex = "1187327c6d0f0b0b19b33ab211a549023aa9a41f359c6d0a827d7bd99f8d5994";
        let key = key(&format!("novels/site/title/挿絵/{hex}.png"));
        let ranged = || HttpResponse {
            status: 206,
            headers: vec![
                ("content-range".to_string(), "bytes 0-0/10".to_string()),
                ("content-length".to_string(), "1".to_string()),
            ],
            body: b"x".to_vec(),
        };

        // Pool hit: one GET, signed directly against the pool layout.
        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        let pool_url = store.location.object_url(&key);
        http.add_response(&pool_url, ranged());
        let (metadata, url) = futures::executor::block_on(
            store.stat_with_presigned_get(&key, 60),
        ).unwrap().expect("pool object");
        assert_eq!(metadata.size, 10);
        assert!(url.contains("illustrations"), "pool URL: {url}");
        assert_eq!(http.requested_urls(), vec![format!("GET {pool_url}")]);

        // Legacy fallback: pool 404 then legacy metadata, with no third probe.
        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        let pool_url = store.location.object_url(&key);
        let legacy_url = store.location.legacy_object_url(&key);
        http.add_response(&pool_url, HttpResponse { status: 404, headers: Vec::new(), body: Vec::new() });
        http.add_response(&legacy_url, ranged());
        let (metadata, url) = futures::executor::block_on(
            store.stat_with_presigned_get(&key, 60),
        ).unwrap().expect("legacy object");
        assert_eq!(metadata.size, 10);
        assert!(url.contains("%E6%8C%BF%E7%B5%B5"), "legacy URL: {url}");
        assert!(!url.contains("illustrations"), "legacy URL: {url}");
        assert_eq!(http.requested_urls(), vec![format!("GET {pool_url}"), format!("GET {legacy_url}")]);

        // Missing in both layouts: no metadata and no presigned URL.
        let http = Arc::new(MockHttpClient::new());
        let store = dedup_store(http.clone());
        let pool_url = store.location.object_url(&key);
        let legacy_url = store.location.legacy_object_url(&key);
        http.add_response(&pool_url, HttpResponse { status: 404, headers: Vec::new(), body: Vec::new() });
        http.add_response(&legacy_url, HttpResponse { status: 404, headers: Vec::new(), body: Vec::new() });
        assert!(futures::executor::block_on(store.stat_with_presigned_get(&key, 60)).unwrap().is_none());
        assert_eq!(http.requested_urls(), vec![format!("GET {pool_url}"), format!("GET {legacy_url}")]);
    }

    #[test]
    fn send_signs_the_canonical_query_regardless_of_wire_order() {
        // multipart の ListParts / copy part / ListMultipartUploads は手組みの
        // クエリを wire に乗せる。署名は canonical 順に対して行われないと
        // 厳格な S3 で SignatureDoesNotMatch (403) になる。
        for query in [
            "uploadId=abc&max-parts=1000&part-number-marker=0",
            "max-parts=1000&part-number-marker=0&uploadId=abc",
        ] {
            let http = Arc::new(MockHttpClient::new());
            let store = store(http.clone());
            let url = format!("{}?{query}", store.location.object_url(&key("novels/site/title/本文/s.yaml")));
            http.add_response(
                url.clone(),
                HttpResponse { status: 200, headers: Vec::new(), body: Vec::new() },
            );
            let (_, signed) = futures::executor::block_on(store.send(
                HttpMethod::Get,
                &url,
                &[],
                None,
                None,
            ))
            .unwrap();
            assert_eq!(
                signed.canonical_request.lines().nth(2),
                Some("max-parts=1000&part-number-marker=0&uploadId=abc"),
                "wire query: {query}"
            );
            // wire の URL (送信先) は書き換えない。
            assert_eq!(
                http.requested_urls(),
                vec![format!("GET {url}")],
                "wire query: {query}"
            );
        }
    }
}
