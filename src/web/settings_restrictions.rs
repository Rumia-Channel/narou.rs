//! Native Web UI の設定項目を、実際の実行構成から動的に無効化するためのルール。
//!
//! コンテナ / サーバープロファイル、S3 バックエンド、SQLite / YAML、
//! 組み込み EPUB エンジン、ブラウザ EPUB エンジン、環境変数での上書き、
//! 他設定による遮蔽を入力に取り、Web UI で変更しても効かない設定と理由を返す。
//!
//! 設定は実行時の依存関係で「系統 (`SettingFamily`)」に分ける。同じ系統は
//! 共通の環境変数・保存バックエンドから構成されるため、系統の代表的な環境変数が
//! 指定されると、個別の環境変数が未設定の兄弟設定も巻き込んで無効化する
//! (例: `S3_ENDPOINT` 指定時に `s3.timeout-seconds` も固定、
//! `NAROU_RS_CACHE_DIR` 指定時に `cache.max-bytes` も固定)。

/// 環境変数で値が固定されている場合の見出し。
pub const LABEL_ENV_FIXED: &str = "環境変数で固定";
/// 実行構成上、その設定が使われない場合の見出し。
pub const LABEL_UNAVAILABLE: &str = "この環境では無効";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeCapabilities {
    /// コンテナランタイム上で動いているか。
    pub container: bool,
    /// `server-profile=server` (または環境変数) で動いているか。
    pub server_profile: bool,
    /// 本文の実効バックエンドが S3 か。
    pub content_s3: bool,
    /// 挿絵の実効バックエンドが S3 か。
    pub asset_s3: bool,
    /// 管理 DB が SQLite か (YAML なら false)。
    pub sqlite_storage: bool,
    /// このバイナリに組み込み EPUB エンジン (lite) が含まれるか。
    pub embedded_epub_engine: bool,
    /// ブラウザ EPUB 用の WASM 成果物がこのバイナリに埋め込まれているか。
    pub browser_epub_engine: bool,
    /// 外部 AozoraEpub3 の jar / 実行環境が見つかっているか。
    pub external_aozora_available: bool,
}

impl RuntimeCapabilities {
    /// コンテナまたはヘッドレスなサーバープロファイルか。
    pub fn managed_deployment(&self) -> bool {
        self.container || self.server_profile
    }

    /// 本文・挿絵のどちらかで S3 バックエンドを使用しているか。
    pub fn s3_used(&self) -> bool {
        self.content_s3 || self.asset_s3
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRestriction {
    pub label: &'static str,
    pub note: String,
}

impl SettingRestriction {
    fn env_fixed(variable: &str) -> Self {
        Self {
            label: LABEL_ENV_FIXED,
            note: format!("環境変数 {variable} で固定されているため、Web UI からは変更できません"),
        }
    }

    fn unavailable(note: impl Into<String>) -> Self {
        Self {
            label: LABEL_UNAVAILABLE,
            note: note.into(),
        }
    }
}

/// 実行時の構成を共有し、まとめて無効化される設定の系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingFamily {
    /// 実行プロファイルと HTTP リスナー。
    ServerRuntime,
    /// コンテナ / サーバーの作業パスとキャッシュ容量。
    RuntimePaths,
    /// 取得並列度 (`download.parallel` が `update.max-parallel-domains` を遮蔽する)。
    DownloadParallel,
    /// 変換並列度。
    ConvertParallel,
    /// S3 ストレージのバックエンド選択・接続情報・転送ポリシー。
    S3Storage,
    /// EPUB 変換エンジンの選択と外部エンジン配置先。
    EpubEngine,
    /// Basic 認証の有効化と資格情報。
    BasicAuth,
    /// SQLite / YAML 管理方式。
    StorageMode,
}

/// 系統を環境変数で固定したと判定する条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvAnchor {
    /// 空でない値が入っているとき有効。
    Value(&'static str),
    /// 真と解釈できる値が入っているとき有効。
    BoolTrue(&'static str),
    /// `NAROU_RS_LEGACY_YAML` が有効なとき (0 / false 以外)。
    LegacyYaml,
    /// `NAROU_RS_EPUB_ENGINE` が既知のエンジン名のとき。
    EpubEngine,
}

impl EnvAnchor {
    fn var(self) -> &'static str {
        match self {
            Self::Value(var) | Self::BoolTrue(var) => var,
            Self::LegacyYaml => "NAROU_RS_LEGACY_YAML",
            Self::EpubEngine => "NAROU_RS_EPUB_ENGINE",
        }
    }

    fn active(self, env: &dyn Fn(&str) -> Option<String>) -> bool {
        match self {
            Self::Value(var) => env_nonempty(env, var),
            Self::BoolTrue(var) => env(var).as_deref().and_then(env_bool).is_some_and(|v| v),
            Self::LegacyYaml => env("NAROU_RS_LEGACY_YAML").as_deref().is_some_and(|v| {
                !v.trim().is_empty() && !matches!(v.trim(), "0" | "false" | "FALSE")
            }),
            Self::EpubEngine => env("NAROU_RS_EPUB_ENGINE")
                .as_deref()
                .is_some_and(valid_epub_engine),
        }
    }
}

/// 系統のメンバーと、系統全体を固定する環境変数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FamilySpec {
    id: SettingFamily,
    name: &'static str,
    members: &'static [&'static str],
    anchors: &'static [EnvAnchor],
    /// コンテナ / サーバープロファイルでのみ系統固定を適用する。
    managed_only: bool,
}

const SERVER_RUNTIME: FamilySpec = FamilySpec {
    id: SettingFamily::ServerRuntime,
    name: "サーバー実行",
    members: &[
        "server-profile",
        "server-bind",
        "server-port",
        "server-ws-port",
    ],
    anchors: &[
        EnvAnchor::Value(crate::server_profile::PROFILE_ENV),
        EnvAnchor::Value(crate::server_profile::BIND_ENV),
        EnvAnchor::Value(crate::server_profile::PORT_ENV),
        EnvAnchor::Value(crate::server_profile::WS_PORT_ENV),
    ],
    managed_only: true,
};

const RUNTIME_PATHS: FamilySpec = FamilySpec {
    id: SettingFamily::RuntimePaths,
    name: "パス・キャッシュ",
    members: &["cache.dir", "cache.max-bytes", "tmp.dir"],
    anchors: &[
        EnvAnchor::Value(crate::server_profile::CACHE_DIR_ENV),
        EnvAnchor::Value(crate::server_profile::CACHE_MAX_BYTES_ENV),
        EnvAnchor::Value(crate::server_profile::TMP_DIR_ENV),
    ],
    managed_only: true,
};

const DOWNLOAD_PARALLEL: FamilySpec = FamilySpec {
    id: SettingFamily::DownloadParallel,
    name: "取得並列",
    members: &["download.parallel", "update.max-parallel-domains"],
    anchors: &[EnvAnchor::Value(
        crate::server_profile::DOWNLOAD_PARALLEL_ENV,
    )],
    managed_only: false,
};

const CONVERT_PARALLEL: FamilySpec = FamilySpec {
    id: SettingFamily::ConvertParallel,
    name: "変換並列",
    members: &["convert.parallel"],
    anchors: &[EnvAnchor::Value(
        crate::server_profile::CONVERT_PARALLEL_ENV,
    )],
    managed_only: false,
};

const S3_STORAGE: FamilySpec = FamilySpec {
    id: SettingFamily::S3Storage,
    name: "S3 バックエンド",
    members: &[
        "s3.content-backend",
        "s3.asset-backend",
        "s3.endpoint",
        "s3.bucket",
        "s3.region",
        "s3.prefix",
        "s3.access-key-id",
        "s3.secret-access-key",
        "s3.timeout-seconds",
        "s3.max-retries",
        "s3.max-connections",
    ],
    anchors: &[
        EnvAnchor::Value(crate::native::s3::CONTENT_BACKEND_ENV),
        EnvAnchor::Value(crate::native::s3::ASSET_BACKEND_ENV),
        EnvAnchor::Value("S3_ENDPOINT"),
        EnvAnchor::Value("S3_BUCKET"),
        EnvAnchor::Value("S3_REGION"),
        EnvAnchor::Value("S3_PREFIX"),
        EnvAnchor::Value("S3_ACCESS_KEY_ID"),
        EnvAnchor::Value("S3_ACCESS_KEY_ID_FILE"),
        EnvAnchor::Value("S3_SECRET_ACCESS_KEY"),
        EnvAnchor::Value("S3_SECRET_ACCESS_KEY_FILE"),
        EnvAnchor::Value(crate::native::s3::TIMEOUT_SECONDS_ENV),
        EnvAnchor::Value(crate::native::s3::MAX_RETRIES_ENV),
        EnvAnchor::Value(crate::native::s3::MAX_CONNECTIONS_ENV),
    ],
    managed_only: true,
};

const EPUB_ENGINE: FamilySpec = FamilySpec {
    id: SettingFamily::EpubEngine,
    name: "EPUB エンジン",
    members: &["convert.epub-engine", "aozoraepub3dir"],
    anchors: &[EnvAnchor::EpubEngine],
    managed_only: false,
};

const BASIC_AUTH: FamilySpec = FamilySpec {
    id: SettingFamily::BasicAuth,
    name: "Basic 認証",
    members: &[
        "server-basic-auth.enable",
        "server-basic-auth.user",
        "server-basic-auth.password",
        "server-basic-auth.require-for-external-bind",
    ],
    anchors: &[
        EnvAnchor::Value("NAROU_WEB_PASSWORD"),
        EnvAnchor::Value("NAROU_WEB_PASSWORD_FILE"),
        EnvAnchor::BoolTrue("NAROU_ALLOW_NO_PASSWORD"),
    ],
    managed_only: false,
};

const STORAGE_MODE: FamilySpec = FamilySpec {
    id: SettingFamily::StorageMode,
    name: "管理方式",
    members: &["sqlite.mirror-files", "narou-compat"],
    anchors: &[EnvAnchor::LegacyYaml],
    managed_only: false,
};

/// 全系統の一覧。設定名から所属系統を引くための唯一の定義。
const FAMILIES: &[&FamilySpec] = &[
    &SERVER_RUNTIME,
    &RUNTIME_PATHS,
    &DOWNLOAD_PARALLEL,
    &CONVERT_PARALLEL,
    &S3_STORAGE,
    &EPUB_ENGINE,
    &BASIC_AUTH,
    &STORAGE_MODE,
];

fn family_of(name: &str) -> Option<SettingFamily> {
    FAMILIES
        .iter()
        .copied()
        .find(|family| family.members.contains(&name))
        .map(|family| family.id)
}

fn family_spec(id: SettingFamily) -> &'static FamilySpec {
    FAMILIES
        .iter()
        .copied()
        .find(|family| family.id == id)
        .expect("every SettingFamily must have a FamilySpec")
}

/// 系統の代表環境変数が 1 つでも有効なら、系統全体を環境変数固定として返す。
fn family_env_restriction(
    name: &str,
    caps: &RuntimeCapabilities,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<SettingRestriction> {
    let family = family_spec(family_of(name)?);
    if family.managed_only && !caps.managed_deployment() {
        return None;
    }
    // `auto` / 未指定時に外部 AozoraEpub3 の配置先が効くため、
    // 外部エンジンを明示的に除外する構成のときだけ `aozoraepub3dir` も巻き込む。
    if family == &EPUB_ENGINE && name == "aozoraepub3dir" {
        let pinned_builtin = env("NAROU_RS_EPUB_ENGINE")
            .as_deref()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "lite" | "builtin"
                )
            })
            .unwrap_or(false);
        if !pinned_builtin {
            return None;
        }
    }
    let active: Vec<&str> = family
        .anchors
        .iter()
        .copied()
        .filter(|anchor| anchor.active(env))
        .map(EnvAnchor::var)
        .collect();
    if active.is_empty() {
        return None;
    }
    Some(SettingRestriction {
        label: LABEL_ENV_FIXED,
        note: format!(
            "{}系統は環境変数 {} で固定されているため、この設定も Web UI からは変更できません",
            family.name,
            active.join(" / "),
        ),
    })
}

fn valid_epub_engine(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "auto" | "lite" | "builtin" | "external" | "java"
    )
}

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

fn first_env_nonempty(
    env: &dyn Fn(&str) -> Option<String>,
    names: &[&'static str],
) -> Option<&'static str> {
    names.iter().copied().find(|name| env_nonempty(env, name))
}

/// 値を与えると常に設定より優先される環境変数。
const DIRECT_ENV_LOCKS: &[(&str, &str)] = &[
    ("server-profile", crate::server_profile::PROFILE_ENV),
    ("server-bind", crate::server_profile::BIND_ENV),
    ("server-port", crate::server_profile::PORT_ENV),
    ("server-ws-port", crate::server_profile::WS_PORT_ENV),
    ("cache.dir", crate::server_profile::CACHE_DIR_ENV),
    (
        "cache.max-bytes",
        crate::server_profile::CACHE_MAX_BYTES_ENV,
    ),
    ("tmp.dir", crate::server_profile::TMP_DIR_ENV),
    ("logging.level", crate::server_profile::LOG_LEVEL_ENV),
    (
        "download.parallel",
        crate::server_profile::DOWNLOAD_PARALLEL_ENV,
    ),
    (
        "update.max-parallel-domains",
        crate::server_profile::DOWNLOAD_PARALLEL_ENV,
    ),
    (
        "convert.parallel",
        crate::server_profile::CONVERT_PARALLEL_ENV,
    ),
];

/// 存在だけで設定より優先される環境変数。
const PRESENCE_ENV_LOCKS: &[(&str, &str)] = &[
    ("convert.keep-txt", "NAROU_RS_KEEP_TXT"),
    ("convert.section-cache", "NAROU_RS_SECTION_CACHE"),
    ("sqlite.mirror-files", "NAROU_RS_MIRROR_FILES"),
];

/// S3 設定。コンテナ / サーバープロファイルでは環境変数が設定値より優先される。
const S3_ENV_LOCKS: &[(&str, &str)] = &[
    ("s3.content-backend", "NAROU_RS_CONTENT_BACKEND"),
    ("s3.asset-backend", "NAROU_RS_ASSET_BACKEND"),
    ("s3.endpoint", "S3_ENDPOINT"),
    ("s3.bucket", "S3_BUCKET"),
    ("s3.region", "S3_REGION"),
    ("s3.prefix", "S3_PREFIX"),
    ("s3.timeout-seconds", crate::native::s3::TIMEOUT_SECONDS_ENV),
    ("s3.max-retries", crate::native::s3::MAX_RETRIES_ENV),
    ("s3.max-connections", crate::native::s3::MAX_CONNECTIONS_ENV),
];

/// 環境変数で固定されている設定の制限。
fn env_fixed_restriction(
    name: &str,
    caps: &RuntimeCapabilities,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<SettingRestriction> {
    if let Some((_, variable)) = DIRECT_ENV_LOCKS
        .iter()
        .find(|(setting, _)| *setting == name)
        && env_nonempty(env, variable)
    {
        return Some(SettingRestriction::env_fixed(variable));
    }
    if let Some((_, variable)) = PRESENCE_ENV_LOCKS
        .iter()
        .find(|(setting, _)| *setting == name)
        && env(variable).is_some()
    {
        return Some(SettingRestriction::env_fixed(variable));
    }
    if caps.managed_deployment() {
        if let Some((_, variable)) = S3_ENV_LOCKS.iter().find(|(setting, _)| *setting == name)
            && env_nonempty(env, variable)
        {
            return Some(SettingRestriction::env_fixed(variable));
        }
        match name {
            "s3.access-key-id" | "s3.secret-access-key" => {
                let variables: &[&str] = if name == "s3.access-key-id" {
                    &["S3_ACCESS_KEY_ID", "S3_ACCESS_KEY_ID_FILE"]
                } else {
                    &["S3_SECRET_ACCESS_KEY", "S3_SECRET_ACCESS_KEY_FILE"]
                };
                if let Some(variable) = first_env_nonempty(env, variables) {
                    return Some(SettingRestriction::env_fixed(variable));
                }
            }
            _ => {}
        }
    }
    // 個別の環境変数による直接固定を優先し、未設定の兄弟設定は系統で巻き込む。
    if let Some(restriction) = family_env_restriction(name, caps, env) {
        return Some(restriction);
    }
    match name {
        "convert.epub-engine" => env("NAROU_RS_EPUB_ENGINE")
            .filter(|value| valid_epub_engine(value))
            .map(|_| SettingRestriction::env_fixed("NAROU_RS_EPUB_ENGINE")),
        "server-basic-auth.enable" | "server-basic-auth.user" | "server-basic-auth.password" => {
            if let Some(variable) =
                first_env_nonempty(env, &["NAROU_WEB_PASSWORD", "NAROU_WEB_PASSWORD_FILE"])
            {
                return Some(SettingRestriction::env_fixed(variable));
            }
            None
        }
        "download.browser-token" => env("NAROU_RS_BROWSER_TOKEN")
            .as_deref()
            .and_then(env_bool)
            .is_some()
            .then(|| SettingRestriction::env_fixed("NAROU_RS_BROWSER_TOKEN")),
        "self-update.variant" => env_nonempty(env, "NAROU_RS_DISABLE_SELF_UPDATE").then(|| {
            SettingRestriction {
                label: LABEL_ENV_FIXED,
                note: "環境変数 NAROU_RS_DISABLE_SELF_UPDATE で自動アップデートが無効化されているため、この設定は変更できません"
                    .to_string(),
            }
        }),
        _ => None,
    }
}

/// どの Native 環境でも実装された読み出し経路が無い設定。
fn always_unavailable(name: &str) -> Option<&'static str> {
    match name {
        "concurrency.format-queue-text" | "concurrency.format-queue-style" => {
            Some("キュー表示の書式設定は現在使用されていません")
        }
        "color-parser" => {
            Some("ANSI カラーの表示方式は自動で処理されるため、この設定は使用されません")
        }
        "download.relay-sites" => {
            Some("Cloudflare Workers 版専用の設定のため、ネイティブ版では使用されません")
        }
        "server-digest-auth.enable"
        | "server-digest-auth.user"
        | "server-digest-auth.password"
        | "server-digest-auth.hashed-password" => {
            Some("Digest 認証には対応していません。Basic 認証を使用してください")
        }
        _ => None,
    }
}

/// コンテナ / サーバー運用では実行経路が無い設定。
fn deployment_unavailable(name: &str, caps: &RuntimeCapabilities) -> Option<&'static str> {
    match name {
        "convert.copy-to" | "convert.copy-zip-to" => {
            Some("コンテナ・サーバー環境ではローカルフォルダへのコピー機能は使用できません")
        }
        "convert.copy-to-grouping" => Some(
            "コンテナ・サーバー環境ではローカルフォルダへのコピーを行わないため、この設定は使用されません",
        ),
        "convert.copy_to" => Some(
            "非推奨の旧設定名です。コンテナ・サーバー環境ではローカルフォルダへのコピー機能も使用できません",
        ),
        "device" => Some(
            "コンテナ・サーバー環境では端末別のファイル出力を行いません。EPUB はダウンロード時に生成されます",
        ),
        "convert.multi-device" => {
            Some("コンテナ・サーバー環境では複数端末向けの同時変換は行いません")
        }
        "convert.no-epub" | "convert.no-mobi" | "convert.no-strip" | "convert.no-zip"
        | "convert.make-zip" => Some(
            "コンテナ・サーバー環境では端末別のファイル出力を行わないため、この設定は使用されません",
        ),
        "convert.add-dc-subject-to-epub" | "convert.dc-subject-exclude-tags" => Some(
            "コンテナ・サーバー環境では変換時の EPUB ファイル出力を行わないため、この設定は使用されません",
        ),
        "convert.no-open" => Some(
            "コンテナ・サーバー環境では変換後に保存フォルダを開かないため、この設定は使用されません",
        ),
        "send.without-freeze" | "send.backup-bookmark" => {
            Some("コンテナ・サーバー環境では端末への送信機能は使用できません")
        }
        "hotentry" | "hotentry.auto-mail" => Some(
            "コンテナ・サーバー環境では新着まとめ (hotentry) の送信・メール連携は使用できません",
        ),
        "difftool" | "difftool.arg" => {
            Some("コンテナ・サーバー環境では外部の差分ツールを起動できません")
        }
        "download.browser-token" => Some(
            "コンテナ・サーバー環境ではブラウザを起動する認証トークンの自動取得は利用できません",
        ),
        "aozoraepub3dir" if caps.embedded_epub_engine && !caps.external_aozora_available => Some(
            "外部 AozoraEpub3 が配置されておらず組み込み EPUB エンジンを使用するため、変更できません",
        ),
        "convert.epub-engine" if caps.embedded_epub_engine && !caps.external_aozora_available => {
            Some(
                "外部 AozoraEpub3 が配置されていないため、組み込み EPUB エンジンに固定されています",
            )
        }
        _ => None,
    }
}

/// 1 つの設定に適用される制限を返す。
pub fn restriction_for(
    name: &str,
    caps: &RuntimeCapabilities,
    download_parallel_configured: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<SettingRestriction> {
    if let Some(restriction) = env_fixed_restriction(name, caps, env) {
        return Some(restriction);
    }
    if let Some(note) = always_unavailable(name) {
        return Some(SettingRestriction::unavailable(note));
    }
    if name == "self-update.variant" && caps.container {
        return Some(SettingRestriction::unavailable(
            "コンテナ環境では自動アップデートを利用できないため、この設定は使用されません",
        ));
    }
    if name == "convert.browser-epub" {
        if !caps.s3_used() {
            return Some(SettingRestriction::unavailable(
                "S3 バックエンドを使用していないため、ブラウザでの EPUB 変換は利用できません",
            ));
        }
        if !caps.browser_epub_engine {
            return Some(SettingRestriction::unavailable(
                "このビルドにはブラウザ EPUB 変換エンジン (epub_wasm) が同梱されていません",
            ));
        }
    }
    if !caps.sqlite_storage {
        if name == "sqlite.mirror-files" {
            return Some(SettingRestriction::unavailable(
                "YAML 管理モードでは SQLite 用のファイルミラー設定は使用されません",
            ));
        }
        if name == "narou-compat" {
            return Some(SettingRestriction::unavailable(
                "YAML 管理モードでは SQLite 用の互換出力設定 (narou-compat) は使用されません",
            ));
        }
    }
    if name == "update.max-parallel-domains" && download_parallel_configured {
        return Some(SettingRestriction::unavailable(
            "download.parallel が設定されている場合はそちらが優先されるため、この設定は使用されません",
        ));
    }
    if caps.managed_deployment()
        && let Some(note) = deployment_unavailable(name, caps)
    {
        return Some(SettingRestriction::unavailable(note));
    }
    None
}

/// JSON の設定値が正の整数として解釈できるか (`download.parallel` の遮蔽判定)。
pub fn positive_integer_json_setting(value: &serde_json::Value) -> bool {
    let parsed = match value {
        serde_json::Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().and_then(|v| u64::try_from(v).ok())),
        serde_json::Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    };
    parsed.is_some_and(|value| value > 0)
}

/// YAML の設定値が正の整数として解釈できるか (`download.parallel` の遮蔽判定)。
pub fn positive_integer_yaml_setting(value: &serde_yaml::Value) -> bool {
    let parsed = match value {
        serde_yaml::Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().and_then(|v| u64::try_from(v).ok())),
        serde_yaml::Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    };
    parsed.is_some_and(|value| value > 0)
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

    fn local_caps() -> RuntimeCapabilities {
        RuntimeCapabilities {
            container: false,
            server_profile: false,
            content_s3: false,
            asset_s3: false,
            sqlite_storage: true,
            embedded_epub_engine: true,
            browser_epub_engine: true,
            external_aozora_available: false,
        }
    }

    fn s3_container_caps() -> RuntimeCapabilities {
        RuntimeCapabilities {
            container: true,
            server_profile: true,
            content_s3: true,
            asset_s3: true,
            sqlite_storage: true,
            embedded_epub_engine: true,
            browser_epub_engine: true,
            external_aozora_available: false,
        }
    }

    #[test]
    fn environment_overrides_fix_settings_for_managed_container() {
        let caps = s3_container_caps();
        let env = env_map(&[
            ("NAROU_RS_PROFILE", "server"),
            ("NAROU_RS_BIND", "0.0.0.0"),
            ("NAROU_RS_PORT", "8080"),
            ("NAROU_RS_WS_PORT", "0"),
            ("NAROU_RS_CACHE_DIR", "/cache"),
            ("NAROU_RS_CACHE_MAX_BYTES", "128MiB"),
            ("NAROU_RS_TMP_DIR", "/tmp"),
            ("NAROU_RS_LOG_LEVEL", "debug"),
            ("NAROU_RS_DOWNLOAD_PARALLEL", "2"),
            ("NAROU_RS_CONVERT_PARALLEL", "1"),
            ("NAROU_RS_KEEP_TXT", "0"),
            ("NAROU_RS_SECTION_CACHE", "0"),
            ("NAROU_RS_MIRROR_FILES", "0"),
            ("NAROU_RS_EPUB_ENGINE", "auto"),
            ("NAROU_WEB_PASSWORD", "secret"),
            ("NAROU_ALLOW_NO_PASSWORD", "1"),
            ("NAROU_RS_BROWSER_TOKEN", "false"),
            ("NAROU_RS_CONTENT_BACKEND", "s3"),
            ("NAROU_RS_ASSET_BACKEND", "s3"),
            ("S3_ENDPOINT", "https://s3.example.com"),
            ("S3_BUCKET", "bucket"),
            ("S3_REGION", "us-east-1"),
            ("S3_PREFIX", "narou"),
            ("S3_ACCESS_KEY_ID_FILE", "/run/secrets/key"),
            ("S3_SECRET_ACCESS_KEY_FILE", "/run/secrets/secret"),
            ("NAROU_RS_S3_TIMEOUT_SECONDS", "30"),
            ("NAROU_RS_S3_MAX_RETRIES", "2"),
            ("NAROU_RS_S3_MAX_CONNECTIONS", "3"),
        ]);
        for (name, variable) in [
            ("server-profile", "NAROU_RS_PROFILE"),
            ("server-bind", "NAROU_RS_BIND"),
            ("server-port", "NAROU_RS_PORT"),
            ("server-ws-port", "NAROU_RS_WS_PORT"),
            ("cache.dir", "NAROU_RS_CACHE_DIR"),
            ("cache.max-bytes", "NAROU_RS_CACHE_MAX_BYTES"),
            ("tmp.dir", "NAROU_RS_TMP_DIR"),
            ("logging.level", "NAROU_RS_LOG_LEVEL"),
            ("download.parallel", "NAROU_RS_DOWNLOAD_PARALLEL"),
            ("update.max-parallel-domains", "NAROU_RS_DOWNLOAD_PARALLEL"),
            ("convert.parallel", "NAROU_RS_CONVERT_PARALLEL"),
            ("convert.keep-txt", "NAROU_RS_KEEP_TXT"),
            ("convert.section-cache", "NAROU_RS_SECTION_CACHE"),
            ("sqlite.mirror-files", "NAROU_RS_MIRROR_FILES"),
            ("convert.epub-engine", "NAROU_RS_EPUB_ENGINE"),
            ("server-basic-auth.enable", "NAROU_WEB_PASSWORD"),
            ("server-basic-auth.user", "NAROU_WEB_PASSWORD"),
            ("server-basic-auth.password", "NAROU_WEB_PASSWORD"),
            (
                "server-basic-auth.require-for-external-bind",
                "NAROU_ALLOW_NO_PASSWORD",
            ),
            ("download.browser-token", "NAROU_RS_BROWSER_TOKEN"),
            ("s3.content-backend", "NAROU_RS_CONTENT_BACKEND"),
            ("s3.asset-backend", "NAROU_RS_ASSET_BACKEND"),
            ("s3.endpoint", "S3_ENDPOINT"),
            ("s3.bucket", "S3_BUCKET"),
            ("s3.region", "S3_REGION"),
            ("s3.prefix", "S3_PREFIX"),
            ("s3.access-key-id", "S3_ACCESS_KEY_ID_FILE"),
            ("s3.secret-access-key", "S3_SECRET_ACCESS_KEY_FILE"),
            ("s3.timeout-seconds", "NAROU_RS_S3_TIMEOUT_SECONDS"),
            ("s3.max-retries", "NAROU_RS_S3_MAX_RETRIES"),
            ("s3.max-connections", "NAROU_RS_S3_MAX_CONNECTIONS"),
        ] {
            let restriction = restriction_for(name, &caps, true, &env)
                .unwrap_or_else(|| panic!("{name} must be fixed by {variable}"));
            assert_eq!(restriction.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                restriction.note.contains(variable),
                "{name}: {}",
                restriction.note
            );
        }
    }

    #[test]
    fn s3_container_disables_local_output_and_unused_settings() {
        let caps = s3_container_caps();
        let env = env_map(&[]);
        let disabled = [
            "self-update.variant",
            "convert.copy-to",
            "convert.copy-zip-to",
            "convert.copy-to-grouping",
            "convert.copy_to",
            "device",
            "convert.multi-device",
            "convert.no-epub",
            "convert.no-mobi",
            "convert.no-strip",
            "convert.no-zip",
            "convert.make-zip",
            "convert.add-dc-subject-to-epub",
            "convert.dc-subject-exclude-tags",
            "convert.no-open",
            "send.without-freeze",
            "send.backup-bookmark",
            "hotentry",
            "hotentry.auto-mail",
            "difftool",
            "difftool.arg",
            "download.browser-token",
            "aozoraepub3dir",
            "convert.epub-engine",
            "download.relay-sites",
            "color-parser",
            "server-digest-auth.enable",
            "concurrency.format-queue-style",
        ];
        for name in disabled {
            let restriction = restriction_for(name, &caps, false, &env)
                .unwrap_or_else(|| panic!("{name} must be disabled in an S3 container"));
            assert_eq!(restriction.label, LABEL_UNAVAILABLE, "{name}");
            assert!(!restriction.note.is_empty(), "{name}");
        }
        for name in [
            "update.interval",
            "download.interval",
            "webui.theme",
            "convert.keep-txt",
            "convert.section-cache",
            "convert.rotate-image",
            "convert.image-compress",
            "convert.epub-font",
            "convert.filename-to-ncode",
            "convert.browser-epub",
            "line-height",
            "mail.attachment-filename-pattern",
            "server-reverse-proxy.enable",
            "external-api.allowed-origins",
            "over18",
            "logging",
            "s3.content-backend",
            "s3.asset-backend",
        ] {
            assert!(
                restriction_for(name, &caps, false, &env).is_none(),
                "{name} must remain editable in an S3 container"
            );
        }
    }

    #[test]
    fn local_sqlite_container_changes_s3_and_browser_epub_rules() {
        let caps = RuntimeCapabilities {
            content_s3: false,
            asset_s3: false,
            ..s3_container_caps()
        };
        let env = env_map(&[
            ("NAROU_RS_CONTENT_BACKEND", "sqlite"),
            ("NAROU_RS_ASSET_BACKEND", "local"),
        ]);
        for name in ["s3.content-backend", "s3.asset-backend"] {
            let r = restriction_for(name, &caps, false, &env).unwrap();
            assert_eq!(r.label, LABEL_ENV_FIXED, "{name}");
        }
        for name in [
            "s3.endpoint",
            "s3.bucket",
            "s3.region",
            "s3.prefix",
            "s3.access-key-id",
        ] {
            assert!(
                restriction_for(name, &caps, false, &env).is_some(),
                "{name} must be disabled while S3 is unused"
            );
        }
        let browser = restriction_for("convert.browser-epub", &caps, false, &env).unwrap();
        assert!(browser.note.contains("S3 バックエンド"), "{}", browser.note);
        // ローカル保存でも、コンテナの端末・コピー系は無効のまま。
        assert!(restriction_for("convert.copy-to", &caps, false, &env).is_some());
        assert!(restriction_for("device", &caps, false, &env).is_some());
        // S3 を使わないため s3.* 接続設定は設定不可だが、切替 selector は env 固定。
        assert!(restriction_for("s3.content-backend", &caps, false, &env).is_some());
        // バックエンドが env 固定でなければ、切替前に接続情報を設定できる。
        let no_env = env_map(&[]);
        for name in [
            "s3.content-backend",
            "s3.asset-backend",
            "s3.endpoint",
            "s3.bucket",
            "s3.access-key-id",
            "s3.secret-access-key",
        ] {
            assert!(
                restriction_for(name, &caps, false, &no_env).is_none(),
                "{name} must be editable while the S3 backend can still be selected"
            );
        }
    }

    #[test]
    fn allow_no_password_opt_out_locks_basic_auth_settings() {
        let caps = s3_container_caps();
        let env = env_map(&[("NAROU_ALLOW_NO_PASSWORD", "1")]);
        for name in [
            "server-basic-auth.enable",
            "server-basic-auth.user",
            "server-basic-auth.password",
            "server-basic-auth.require-for-external-bind",
        ] {
            let restriction = restriction_for(name, &caps, false, &env).unwrap();
            assert_eq!(restriction.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                restriction.note.contains("NAROU_ALLOW_NO_PASSWORD"),
                "{name}: {}",
                restriction.note
            );
        }
    }

    #[test]
    fn standard_s3_container_reports_missing_browser_epub_engine() {
        let caps = RuntimeCapabilities {
            embedded_epub_engine: false,
            browser_epub_engine: false,
            ..s3_container_caps()
        };
        let env = env_map(&[]);
        let browser = restriction_for("convert.browser-epub", &caps, false, &env).unwrap();
        assert!(browser.note.contains("epub_wasm"), "{}", browser.note);
        // 標準ビルドは外部 AozoraEpub3 を設定できるよう有効のまま。
        assert!(restriction_for("aozoraepub3dir", &caps, false, &env).is_none());
        assert!(restriction_for("convert.epub-engine", &caps, false, &env).is_none());
    }

    #[test]
    fn external_aozora_available_keeps_engine_settings_editable() {
        let caps = RuntimeCapabilities {
            external_aozora_available: true,
            ..s3_container_caps()
        };
        let env = env_map(&[]);
        assert!(restriction_for("aozoraepub3dir", &caps, false, &env).is_none());
        assert!(restriction_for("convert.epub-engine", &caps, false, &env).is_none());
    }

    #[test]
    fn server_profile_uses_deployment_rules_without_container_only_self_update() {
        let caps = RuntimeCapabilities {
            container: false,
            server_profile: true,
            content_s3: true,
            asset_s3: true,
            ..local_caps()
        };
        let env = env_map(&[("S3_ENDPOINT", "https://s3.example.com")]);
        assert!(restriction_for("convert.copy-to", &caps, false, &env).is_some());
        assert!(restriction_for("s3.endpoint", &caps, false, &env).is_some());
        assert!(restriction_for("self-update.variant", &caps, false, &env).is_none());
    }

    #[test]
    fn local_native_keeps_local_settings_and_marks_unimplemented_only() {
        let caps = local_caps();
        let env = env_map(&[]);
        for name in [
            "device",
            "convert.copy-to",
            "convert.multi-device",
            "send.without-freeze",
            "hotentry",
            "difftool",
            "download.browser-token",
            "aozoraepub3dir",
            "convert.epub-engine",
            "s3.endpoint",
            "sqlite.mirror-files",
            "narou-compat",
            "update.max-parallel-domains",
        ] {
            assert!(
                restriction_for(name, &caps, false, &env).is_none(),
                "{name} must stay editable on a local native server"
            );
        }
        for name in [
            "concurrency.format-queue-style",
            "color-parser",
            "download.relay-sites",
            "server-digest-auth.enable",
            "convert.browser-epub",
        ] {
            assert!(
                restriction_for(name, &caps, false, &env).is_some(),
                "{name} has no execution path on local Native either"
            );
        }
        // SQLite を選べばミラー設定と compat は有効。
        let yaml_caps = RuntimeCapabilities {
            sqlite_storage: false,
            ..caps
        };
        for name in ["sqlite.mirror-files", "narou-compat"] {
            assert!(restriction_for(name, &yaml_caps, false, &env).is_some());
        }
    }

    #[test]
    fn stored_download_parallel_shadows_update_max_parallel_domains() {
        let caps = local_caps();
        let env = env_map(&[]);
        assert!(restriction_for("update.max-parallel-domains", &caps, false, &env).is_none());
        let note = restriction_for("update.max-parallel-domains", &caps, true, &env).unwrap();
        assert!(note.note.contains("download.parallel"), "{}", note.note);
        assert!(restriction_for("download.parallel", &caps, true, &env).is_none());
    }

    #[test]
    fn positive_integer_setting_parses_json_and_yaml() {
        assert!(positive_integer_json_setting(&serde_json::json!(2)));
        assert!(positive_integer_json_setting(&serde_json::json!("3")));
        assert!(!positive_integer_json_setting(&serde_json::json!(0)));
        assert!(!positive_integer_json_setting(&serde_json::json!(null)));
        assert!(positive_integer_yaml_setting(&serde_yaml::Value::Number(
            4.into()
        )));
        assert!(!positive_integer_yaml_setting(&serde_yaml::Value::String(
            "x".into()
        )));
    }

    #[test]
    fn s3_family_anchor_sweeps_transport_policy_settings() {
        // S3 接続情報だけを環境変数で指定し、転送ポリシー環境変数は未設定の例。
        let caps = s3_container_caps();
        let env = env_map(&[
            ("NAROU_RS_CONTENT_BACKEND", "s3"),
            ("NAROU_RS_ASSET_BACKEND", "s3"),
            ("S3_ENDPOINT", "https://s3.example.com"),
            ("S3_BUCKET", "bucket"),
            ("S3_ACCESS_KEY_ID_FILE", "/run/secrets/key"),
        ]);
        for name in S3_STORAGE.members {
            let restriction = restriction_for(name, &caps, false, &env)
                .unwrap_or_else(|| panic!("{name} must be fixed by the S3 family"));
            assert_eq!(restriction.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                restriction.note.contains("NAROU_RS_CONTENT_BACKEND")
                    || restriction.note.contains("NAROU_RS_ASSET_BACKEND")
                    || restriction.note.contains("S3_ENDPOINT")
                    || restriction.note.contains("S3_BUCKET")
                    || restriction.note.contains("S3_ACCESS_KEY_ID_FILE"),
                "{name}: {}",
                restriction.note
            );
        }
        for name in [
            "s3.timeout-seconds",
            "s3.max-retries",
            "s3.max-connections",
            "s3.region",
            "s3.prefix",
            "s3.secret-access-key",
        ] {
            let note = restriction_for(name, &caps, false, &env).unwrap().note;
            assert!(note.contains("S3 バックエンド"), "{name}: {note}");
            assert!(note.contains("S3_ENDPOINT"), "{name}: {note}");
        }
        // 系統の代表 env が無ければ、S3 を使える構成では編集できる。
        let no_env = env_map(&[]);
        for name in ["s3.timeout-seconds", "s3.max-retries", "s3.max-connections"] {
            assert!(
                restriction_for(name, &caps, false, &no_env).is_none(),
                "{name}"
            );
        }
    }

    #[test]
    fn cache_dir_anchor_sweeps_cache_max_bytes_and_tmp_dir() {
        let caps = RuntimeCapabilities {
            container: true,
            server_profile: true,
            ..local_caps()
        };
        let env = env_map(&[("NAROU_RS_CACHE_DIR", "/cache")]);
        for name in RUNTIME_PATHS.members {
            let restriction = restriction_for(name, &caps, false, &env)
                .unwrap_or_else(|| panic!("{name} must be fixed by the runtime paths family"));
            assert_eq!(restriction.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                restriction.note.contains("NAROU_RS_CACHE_DIR"),
                "{name}: {}",
                restriction.note
            );
        }
        // ローカル実行では cache.max-bytes は環境変数で上書きされないため編集可。
        assert_eq!(
            restriction_for("cache.max-bytes", &local_caps(), false, &env),
            None
        );
        assert_eq!(
            restriction_for("cache.dir", &local_caps(), false, &env)
                .unwrap()
                .label,
            LABEL_ENV_FIXED
        );
    }

    #[test]
    fn server_runtime_family_anchor_sweeps_listener_settings() {
        let caps = RuntimeCapabilities {
            container: true,
            ..local_caps()
        };
        let env = env_map(&[("NAROU_RS_PORT", "8080")]);
        for name in SERVER_RUNTIME.members {
            let restriction = restriction_for(name, &caps, false, &env)
                .unwrap_or_else(|| panic!("{name} must be fixed by the server runtime family"));
            assert_eq!(restriction.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                restriction.note.contains("NAROU_RS_PORT"),
                "{name}: {}",
                restriction.note
            );
        }
        // コンテナ / サーバー運用でなければ系統固定は及ばない。
        assert!(restriction_for("server-port", &local_caps(), false, &env).is_some());
        assert!(restriction_for("server-bind", &local_caps(), false, &env).is_none());
    }

    #[test]
    fn parallel_and_storage_mode_families_sweep_siblings() {
        let caps = local_caps();
        let env = env_map(&[
            ("NAROU_RS_DOWNLOAD_PARALLEL", "2"),
            ("NAROU_RS_LEGACY_YAML", "1"),
            ("NAROU_RS_DISABLE_SELF_UPDATE", "1"),
        ]);
        for name in ["download.parallel", "update.max-parallel-domains"] {
            let r = restriction_for(name, &caps, false, &env).unwrap();
            assert!(
                r.note.contains("NAROU_RS_DOWNLOAD_PARALLEL"),
                "{name}: {}",
                r.note
            );
        }
        for name in STORAGE_MODE.members {
            let r = restriction_for(name, &caps, false, &env).unwrap();
            assert_eq!(r.label, LABEL_ENV_FIXED, "{name}");
            assert!(
                r.note.contains("NAROU_RS_LEGACY_YAML"),
                "{name}: {}",
                r.note
            );
        }
        let update = restriction_for("self-update.variant", &caps, false, &env).unwrap();
        assert!(
            update.note.contains("NAROU_RS_DISABLE_SELF_UPDATE"),
            "{}",
            update.note
        );
    }

    #[test]
    fn epub_engine_family_only_sweeps_external_dir_when_builtin_pinned() {
        let caps = RuntimeCapabilities {
            embedded_epub_engine: false,
            external_aozora_available: true,
            ..s3_container_caps()
        };
        let builtin = env_map(&[("NAROU_RS_EPUB_ENGINE", "lite")]);
        let external_dir = restriction_for("aozoraepub3dir", &caps, false, &builtin).unwrap();
        assert_eq!(external_dir.label, LABEL_ENV_FIXED);
        assert!(external_dir.note.contains("NAROU_RS_EPUB_ENGINE"));
        let auto = env_map(&[("NAROU_RS_EPUB_ENGINE", "auto")]);
        assert!(restriction_for("convert.epub-engine", &caps, false, &auto).is_some());
        assert!(restriction_for("aozoraepub3dir", &caps, false, &auto).is_none());
    }

    #[test]
    fn every_family_member_and_anchor_is_consistent() {
        let vars = crate::setting_info::setting_variables();
        let known: std::collections::HashSet<&str> = vars
            .local
            .iter()
            .chain(vars.global.iter())
            .map(|(name, _)| *name)
            .collect();
        let mut seen = std::collections::HashSet::new();
        for family in FAMILIES {
            assert!(!family.members.is_empty(), "{} has no members", family.name);
            assert!(!family.anchors.is_empty(), "{} has no anchors", family.name);
            for member in family.members {
                assert!(known.contains(member), "{member} is not a defined setting");
                assert_eq!(
                    family_of(member),
                    Some(family.id),
                    "{member} family mismatch"
                );
                assert!(
                    seen.insert(*member),
                    "{member} belongs to multiple families"
                );
            }
        }
    }
}
