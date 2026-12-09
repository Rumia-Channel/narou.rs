//! Login credential actions shared by the native Web UI and the Worker.
//!
//! Both runtimes expose the same `/api/login*` surface (native
//! `src/web/login.rs`, Worker `worker_entry/src/webui/login_actions.rs`):
//! import an export envelope, rename a login, reorder a site's logins, and
//! clear a site, one login, or everything. The decisions and messages live
//! here; each runtime only supplies its cookie store and wraps the outcome in
//! its own response envelope.
//!
//! The CLI (`src/commands/login.rs`) keeps its 1-based positions and its own
//! messages, and uses the pure rules below.

use std::collections::BTreeMap;

use crate::downloader::site_setting::SiteSetting;
use crate::error::{NarouError, Result};
use crate::login::{apply_import_name, parse_export};
use crate::platform::cookie_store::{
    CONCURRENT_EDIT_MESSAGE, cookie_host_for_url, format_cookie_header, replace_site_groups,
    site_for_host_with,
};
use crate::platform::{CookieStore, HostCookie, LoginGroup, normalize_cookie_host};

/// Message for an envelope that carries no logins.
pub const IMPORT_EMPTY_MESSAGE: &str = "書き出しファイルにログイン情報が含まれていません";

/// What an export envelope brought in, with the counts the Web API reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    /// Logins per site, ready to merge or replace.
    pub sites: BTreeMap<String, Vec<LoginGroup>>,
    /// Number of logins.
    pub logins: usize,
    /// Number of sites.
    pub sites_count: usize,
}

impl ImportPlan {
    /// Message for an import that stored `stored` sites.
    pub fn success_message(&self, stored: usize) -> String {
        format!(
            "{} 件を取り込みました ({} サイト / 保存済み {stored} サイト)",
            self.logins, self.sites_count
        )
    }
}

/// Parse an export envelope and name what it brought in.
pub fn plan_import(
    envelope: &str,
    passphrase: Option<&str>,
    name: Option<&str>,
) -> Result<ImportPlan> {
    let mut sites = parse_export(envelope, passphrase)?;
    if let Some(name) = name {
        apply_import_name(&mut sites, name);
    }
    let logins = sites.values().map(Vec::len).sum();
    let sites_count = sites.len();
    Ok(ImportPlan {
        sites,
        logins,
        sites_count,
    })
}

/// Apply a user-visible label to one login (trimmed; empty clears it).
///
/// Returns the name the login shows afterwards.
pub fn apply_login_label<'a>(group: &'a mut LoginGroup, label: &str) -> &'a str {
    let label = label.trim();
    group.label = (!label.is_empty()).then(|| label.to_string());
    group.display_name()
}

/// Why a requested trial order could not be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReorderLoginsError {
    /// The request did not name as many positions as there are stored logins.
    CountMismatch,
    /// A position is outside the stored range.
    OutOfRange,
    /// A position is named more than once.
    Duplicate,
}

impl ReorderLoginsError {
    /// Message the Web API shows for this rejection.
    pub fn message(self) -> String {
        match self {
            ReorderLoginsError::CountMismatch => {
                "並び順の指定が保存済みの件数と一致しません".to_string()
            }
            ReorderLoginsError::OutOfRange | ReorderLoginsError::Duplicate => {
                "並び順の指定が不正です".to_string()
            }
        }
    }
}

/// Apply a new trial order — current 0-based positions — to a site's logins.
pub fn apply_login_order(
    stored: &[LoginGroup],
    order: &[usize],
) -> std::result::Result<Vec<LoginGroup>, ReorderLoginsError> {
    if order.len() != stored.len() {
        return Err(ReorderLoginsError::CountMismatch);
    }
    let mut seen = vec![false; stored.len()];
    let mut reordered = Vec::with_capacity(stored.len());
    for index in order {
        if *index >= stored.len() {
            return Err(ReorderLoginsError::OutOfRange);
        }
        if seen[*index] {
            return Err(ReorderLoginsError::Duplicate);
        }
        seen[*index] = true;
        reordered.push(stored[*index].clone());
    }
    Ok(reordered)
}

/// Store an import: merge it into the stored sites, or replace them.
///
/// A replace import never reads the stored map (the old entries are dropped),
/// so an unreadable stored value does not block it; a merge reads it because
/// the existing logins stay.
pub async fn import_logins(
    store: &dyn CookieStore,
    plan: &ImportPlan,
    replace: bool,
) -> std::result::Result<String, String> {
    let stored = if replace {
        let map = replace_site_groups(&plan.sites);
        store
            .save_all_groups(&map)
            .await
            .map_err(|error| error.to_string())?;
        map.len()
    } else {
        store
            .merge_all_groups(&plan.sites)
            .await
            .map_err(|error| error.to_string())?
    };
    Ok(plan.success_message(stored))
}

/// Name one stored login (`POST /api/login/rename`).
pub async fn rename_login(
    store: &dyn CookieStore,
    site: &str,
    index: usize,
    label: &str,
) -> std::result::Result<String, String> {
    let site = normalize_cookie_host(site);
    let expected = store
        .load_groups(&site)
        .await
        .map_err(|error| error.to_string())?;
    let mut groups = expected.clone();
    if index >= groups.len() {
        return Err(missing_login_message(&site, index));
    }
    let name = apply_login_label(&mut groups[index], label).to_string();
    if !store
        .compare_save_groups(&site, &expected, &groups)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(CONCURRENT_EDIT_MESSAGE.to_string());
    }
    Ok(format!("{site} の {} 番目を「{name}」にしました", index + 1))
}

/// Reorder one site's logins (`POST /api/login/order`).
pub async fn reorder_logins(
    store: &dyn CookieStore,
    site: &str,
    order: &[usize],
) -> std::result::Result<String, String> {
    let site = normalize_cookie_host(site);
    let stored = store
        .load_groups(&site)
        .await
        .map_err(|error| error.to_string())?;
    let reordered = apply_login_order(&stored, order).map_err(|error| error.message())?;
    if !store
        .compare_save_groups(&site, &stored, &reordered)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(CONCURRENT_EDIT_MESSAGE.to_string());
    }
    Ok(format!("{site} の試行順を変更しました"))
}

/// Drop one site (`DELETE /api/login/{site}`).
pub async fn clear_site_logins(
    store: &dyn CookieStore,
    site: &str,
) -> std::result::Result<String, String> {
    let site = normalize_cookie_host(site);
    if !store
        .clear(&site)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(format!("{site} のログイン情報は保存されていません"));
    }
    Ok(format!("{site} のログイン情報を削除しました"))
}

/// Drop one login of a site (`DELETE /api/login/{site}/{index}`).
pub async fn clear_login(
    store: &dyn CookieStore,
    site: &str,
    index: usize,
) -> std::result::Result<String, String> {
    let site = normalize_cookie_host(site);
    let expected = store
        .load_groups(&site)
        .await
        .map_err(|error| error.to_string())?;
    let mut groups = expected.clone();
    if index >= groups.len() {
        return Err(missing_login_message(&site, index));
    }
    let removed = groups.remove(index);
    if !store
        .compare_save_groups(&site, &expected, &groups)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err(CONCURRENT_EDIT_MESSAGE.to_string());
    }
    Ok(format!("{site} の「{}」を削除しました", removed.display_name()))
}

/// Drop every stored site (`DELETE /api/login`).
pub async fn clear_all_logins(store: &dyn CookieStore) -> std::result::Result<String, String> {
    let count = store
        .list_groups()
        .await
        .map(|sites| sites.len())
        .unwrap_or(0);
    let empty = BTreeMap::new();
    store
        .save_all_groups(&empty)
        .await
        .map_err(|error| error.to_string())?;
    Ok(format!("ログイン情報をすべて削除しました ({count} サイト)"))
}

/// Plan for storing a Cookie header pasted directly from browser DevTools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookiePastePlan {
    /// Canonical site key (the matched site definition's domain).
    pub site: String,
    /// Request host the pasted cookies are stored under.
    pub host: String,
    /// Number of `name=value` cookie pairs accepted.
    pub cookie_count: usize,
    /// Ready-to-merge login group.
    pub group: LoginGroup,
}

impl CookiePastePlan {
    /// Message for a cookie paste that left `stored` sites in the store.
    pub fn success_message(&self, stored: usize) -> String {
        format!(
            "{} の Cookie ({} 件) を登録しました (保存済み {stored} サイト)",
            self.site, self.cookie_count
        )
    }
}

/// Resolve a user-entered site target (URL, domain, or site name) and sanitize
/// a raw `Cookie:` header copied from browser DevTools.
///
/// The raw cookie value is never embedded in error messages.
pub fn plan_cookie_paste(
    settings: &[SiteSetting],
    target: &str,
    raw_cookie: &str,
    name: Option<&str>,
    added_at: Option<String>,
) -> Result<CookiePastePlan> {
    let target = target.trim();
    if target.is_empty() {
        return Err(NarouError::Login(
            "サイト (ドメイン・URL・サイト名) を指定してください".to_string(),
        ));
    }
    let setting = resolve_site_setting(settings, target)?;
    let pairs = parse_pasted_cookie_header(raw_cookie)?;
    let site = setting.domain.to_ascii_lowercase();
    let host = cookie_host_for_url(target)
        .filter(|candidate| site_for_host_with(settings, candidate) == site)
        .unwrap_or_else(|| site.clone());
    let normalized = format_cookie_header(&pairs);
    let label = name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let group = LoginGroup::new(
        site.clone(),
        vec![HostCookie {
            host: host.clone(),
            cookie: normalized,
        }],
    )
    .with_label(label)
    .with_added_at(added_at);
    Ok(CookiePastePlan {
        site,
        host,
        cookie_count: pairs.len(),
        group,
    })
}

/// Persist a pasted Cookie header by merging it into the cookie store.
pub async fn save_pasted_cookie(
    store: &dyn CookieStore,
    plan: &CookiePastePlan,
) -> std::result::Result<String, String> {
    let mut map = BTreeMap::new();
    map.insert(plan.site.clone(), vec![plan.group.clone()]);
    let stored = store
        .merge_all_groups(&map)
        .await
        .map_err(|error| error.to_string())?;
    Ok(plan.success_message(stored))
}

/// Site suggestions for the Web UI Cookie paste form (sites with login or
/// browser-token support listed first, then alphabetically by domain).
pub fn available_login_sites(settings: &[SiteSetting]) -> Vec<serde_json::Value> {
    let mut by_domain: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for setting in settings {
        let domain = setting.domain.to_ascii_lowercase();
        let has_login = setting.login_url().is_some()
            || setting.login_pattern.is_some()
            || setting.browser_token.is_some();
        by_domain
            .entry(domain)
            .and_modify(|entry| entry.1 |= has_login)
            .or_insert((setting.sitename.as_str(), has_login));
    }
    let mut rows: Vec<(String, &str, bool)> = by_domain
        .into_iter()
        .map(|(domain, (name, has_login))| (domain, name, has_login))
        .collect();
    rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    rows.into_iter()
        .map(|(site, name, has_login)| {
            serde_json::json!({
                "site": site,
                "name": name,
                "has_login": has_login,
            })
        })
        .collect()
}

/// Match a URL, domain, host, or site name against the effective site definitions.
fn resolve_site_setting<'a>(
    settings: &'a [SiteSetting],
    target: &str,
) -> Result<&'a SiteSetting> {
    if settings.is_empty() {
        return Err(NarouError::Login(
            "サイト定義 (webnovel/*.yaml) が見つかりません".to_string(),
        ));
    }
    let lower = target.to_ascii_lowercase();
    settings
        .iter()
        .find(|setting| setting.matches_url(target) || setting.matches_author_url(target))
        .or_else(|| {
            settings
                .iter()
                .find(|setting| setting.domain.eq_ignore_ascii_case(&lower))
        })
        .or_else(|| {
            settings
                .iter()
                .find(|setting| setting.sitename.eq_ignore_ascii_case(target))
        })
        .or_else(|| {
            let host = cookie_host_for_url(target);
            let key = site_for_host_with(settings, host.as_deref().unwrap_or(&lower));
            settings
                .iter()
                .find(|setting| setting.domain.eq_ignore_ascii_case(&key))
        })
        .ok_or_else(|| {
            NarouError::Login(format!("{target} に対応するサイト定義が見つかりません"))
        })
}

/// Parse and validate a `Cookie:` request header value copied from DevTools.
fn parse_pasted_cookie_header(raw: &str) -> Result<Vec<(String, String)>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NarouError::Login("Cookie ヘッダーを入力してください".to_string()));
    }
    // `get` は文字境界上でない範囲で `None` を返す。マルチバイト入力を
    // 固定バイト位置で切ると panic するため、境界チェックは `get` に任せる。
    if trimmed
        .get(.."set-cookie:".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("set-cookie:"))
    {
        return Err(NarouError::Login(
            "Set-Cookie ではなく、要求ヘッダー (Request Headers) の Cookie ヘッダーを貼り付けてください"
                .to_string(),
        ));
    }
    let body = if trimmed
        .get(.."cookie:".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
    {
        trimmed["cookie:".len()..].trim()
    } else {
        trimmed
    };
    if body.is_empty() {
        return Err(NarouError::Login("Cookie ヘッダーを入力してください".to_string()));
    }
    if body.chars().any(char::is_control) {
        return Err(NarouError::Login(
            "Cookie ヘッダーに改行や制御文字は含められません".to_string(),
        ));
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for segment in body.split(';') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let Some((name, value)) = segment.split_once('=') else {
            return Err(NarouError::Login(
                "Cookie の形式が不正です (名前=値; 名前2=値2 の形式で入力してください)".to_string(),
            ));
        };
        let name = name.trim();
        let value = value.trim();
        if !is_valid_cookie_name(name) {
            return Err(NarouError::Login("Cookie 名の形式が不正です".to_string()));
        }
        match pairs.iter_mut().find(|(existing, _)| existing == name) {
            Some(existing) => existing.1 = value.to_string(),
            None => pairs.push((name.to_string(), value.to_string())),
        }
    }
    if pairs.is_empty() {
        return Err(NarouError::Login(
            "有効な Cookie (名前=値) が見つかりませんでした".to_string(),
        ));
    }
    Ok(pairs)
}

/// RFC 7230 HTTP token characters permitted in a cookie name.
fn is_valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_graphic()
                && !matches!(
                    byte,
                    b'(' | b')'
                        | b'<'
                        | b'>'
                        | b'@'
                        | b','
                        | b';'
                        | b':'
                        | b'\\'
                        | b'"'
                        | b'/'
                        | b'['
                        | b']'
                        | b'?'
                        | b'='
                        | b'{'
                        | b'}'
                )
        })
}

/// `{site} の {index} 番目のログイン情報はありません` (position shown 1-based).
fn missing_login_message(site: &str, index: usize) -> String {
    format!("{site} の {} 番目のログイン情報はありません", index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::HostCookie;

    fn login(cookie: &str) -> LoginGroup {
        LoginGroup::new(
            "example.com",
            vec![HostCookie {
                host: "example.com".to_string(),
                cookie: cookie.to_string(),
            }],
        )
    }

    #[test]
    fn apply_login_order_moves_each_position_once() {
        let stored = vec![login("a=1"), login("b=2")];
        let reordered = apply_login_order(&stored, &[1, 0]).unwrap();
        assert_eq!(reordered[0].cookies[0].cookie, "b=2");
        assert_eq!(reordered[1].cookies[0].cookie, "a=1");
        assert_eq!(
            apply_login_order(&stored, &[0]).unwrap_err(),
            ReorderLoginsError::CountMismatch
        );
        assert_eq!(
            apply_login_order(&stored, &[1, 1]).unwrap_err(),
            ReorderLoginsError::Duplicate
        );
        assert_eq!(
            apply_login_order(&stored, &[0, 2]).unwrap_err(),
            ReorderLoginsError::OutOfRange
        );
    }

    #[test]
    fn labels_are_trimmed_and_empty_clears() {
        let mut group = login("a=1");
        assert_eq!(apply_login_label(&mut group, " メイン "), "メイン");
        assert_eq!(group.label.as_deref(), Some("メイン"));
        assert_eq!(apply_login_label(&mut group, "  "), "example.com");
        assert!(group.label.is_none());
    }

    #[test]
    fn plan_import_names_and_counts() {
        let envelope = concat!(
            "version: 3\n",
            "exported_at: 2026-01-01T00:00:00+09:00\n",
            "encrypted: false\n",
            "sites:\n",
            "  example.com:\n",
            "  - site: example.com\n",
            "    cookies:\n",
            "    - host: example.com\n",
            "      cookie: sid=1\n",
        );
        let plan = plan_import(envelope, None, Some("本垢")).unwrap();
        assert_eq!(plan.logins, 1);
        assert_eq!(plan.sites_count, 1);
        assert_eq!(plan.sites["example.com"][0].display_name(), "本垢");
        assert_eq!(
            plan.success_message(1),
            "1 件を取り込みました (1 サイト / 保存済み 1 サイト)"
        );
    }

    /// Deterministically interleave a real second store mutation after an
    /// action captures its snapshot, without relying on scheduler timing.
    struct InterleavingStore {
        inner: crate::platform::mocks::MemoryCookieStore,
        replacement: parking_lot::Mutex<Option<Vec<LoginGroup>>>,
    }

    impl CookieStore for InterleavingStore {
        fn load_groups<'a>(
            &'a self, site: &'a str,
        ) -> crate::platform::PlatformFuture<'a, Result<Vec<LoginGroup>>> {
            Box::pin(async move {
                let expected = self.inner.load_groups(site).await?;
                let replacement = self.replacement.lock().take();
                if let Some(replacement) = replacement {
                    self.inner.save_groups(site, &replacement).await?;
                }
                Ok(expected)
            })
        }

        fn save_groups<'a>(
            &'a self, site: &'a str, groups: &'a [LoginGroup],
        ) -> crate::platform::PlatformFuture<'a, Result<()>> {
            self.inner.save_groups(site, groups)
        }

        fn compare_save_groups<'a>(
            &'a self, site: &'a str, expected: &'a [LoginGroup], replacement: &'a [LoginGroup],
        ) -> crate::platform::PlatformFuture<'a, Result<bool>> {
            self.inner.compare_save_groups(site, expected, replacement)
        }

        fn clear<'a>(
            &'a self, site: &'a str,
        ) -> crate::platform::PlatformFuture<'a, Result<bool>> {
            self.inner.clear(site)
        }

        fn list_groups(
            &self,
        ) -> crate::platform::PlatformFuture<'_, Result<BTreeMap<String, Vec<LoginGroup>>>> {
            self.inner.list_groups()
        }

        fn save_all_groups<'a>(
            &'a self, groups: &'a BTreeMap<String, Vec<LoginGroup>>,
        ) -> crate::platform::PlatformFuture<'a, Result<()>> {
            self.inner.save_all_groups(groups)
        }

        fn merge_all_groups<'a>(
            &'a self, groups: &'a BTreeMap<String, Vec<LoginGroup>>,
        ) -> crate::platform::PlatformFuture<'a, Result<usize>> {
            self.inner.merge_all_groups(groups)
        }

        fn renew_response_cookies<'a>(
            &'a self, sent_cookie: &'a str, set_cookie: &'a [String],
        ) -> crate::platform::PlatformFuture<'a, Result<bool>> {
            self.inner.renew_response_cookies(sent_cookie, set_cookie)
        }
    }

    #[test]
    fn positional_web_actions_reject_same_length_replacement_accounts() {
        futures::executor::block_on(async {
            for action in 0..3 {
                let inner = crate::platform::mocks::MemoryCookieStore::new();
                inner.save_groups("example.com", &[
                    login("sid=main").with_id("main"),
                    login("sid=other").with_id("other"),
                ]).await.unwrap();
                let replacement = vec![
                    login("sid=replacement").with_id("replacement"),
                    login("sid=other").with_id("other"),
                ];
                let store = InterleavingStore {
                    inner,
                    replacement: parking_lot::Mutex::new(Some(replacement.clone())),
                };
                let error = match action {
                    0 => rename_login(&store, "example.com", 0, "stale name").await,
                    1 => reorder_logins(&store, "example.com", &[1, 0]).await,
                    _ => clear_login(&store, "example.com", 0).await,
                }.unwrap_err();
                assert_eq!(error, CONCURRENT_EDIT_MESSAGE);
                assert_eq!(store.inner.load_groups("example.com").await.unwrap(), replacement);
            }
        });
    }

    #[test]
    fn web_import_merge_replace_and_clear_keep_explicit_semantics() {
        futures::executor::block_on(async {
            let store = crate::platform::mocks::MemoryCookieStore::new();
            store.save_groups("other.example", &[
                LoginGroup::new("other.example", vec![HostCookie {
                    host: "other.example".to_string(), cookie: "sid=other".to_string(),
                }]).with_id("other"),
            ]).await.unwrap();
            let plan = ImportPlan {
                sites: BTreeMap::from([(
                    "example.com".to_string(), vec![login("sid=imported").with_id("imported")],
                )]),
                logins: 1,
                sites_count: 1,
            };
            assert_eq!(import_logins(&store, &plan, false).await.unwrap(), plan.success_message(2));
            let merged = store.list_groups().await.unwrap();
            assert_eq!(merged.len(), 2);
            assert_eq!(merged["example.com"][0].id, "imported");
            assert_eq!(import_logins(&store, &plan, true).await.unwrap(), plan.success_message(1));
            let replaced = store.list_groups().await.unwrap();
            assert_eq!(replaced.len(), 1);
            assert!(!replaced.contains_key("other.example"));
            clear_all_logins(&store).await.unwrap();
            assert!(store.list_groups().await.unwrap().is_empty());
        });
    }

    fn sample_sites() -> Vec<SiteSetting> {
        let yaml = concat!(
            "name: アルファポリス\n",
            "sitename: アルファポリス\n",
            "domain: www.alphapolis.co.jp\n",
            "top_url: https://www.alphapolis.co.jp\n",
            "toc_url: https://www.alphapolis.co.jp/novel/\\k<ncode>\n",
            "url: https://www\\.alphapolis\\.co\\.jp/novel/(?<ncode>\\d+/\\d+)\n",
            "title: (?<title>.+)\n",
            "author: (?<author>.+)\n",
            "subtitles: (?<href>.+)\n",
            "body: (?<body>.+)\n",
            "login_url: https://www.alphapolis.co.jp/login\n",
        );
        let plain = concat!(
            "name: テストサイト\n",
            "sitename: テストサイト\n",
            "domain: plain.example.test\n",
            "top_url: https://plain.example.test\n",
            "toc_url: https://plain.example.test/\\k<ncode>\n",
            "url: https://plain\\.example\\.test/(?<ncode>\\d+)\n",
            "title: (?<title>.+)\n",
            "author: (?<author>.+)\n",
            "subtitles: (?<href>.+)\n",
            "body: (?<body>.+)\n",
        );
        SiteSetting::load_bundled(&[yaml, plain]).unwrap()
    }

    #[test]
    fn plan_cookie_paste_resolves_site_strips_prefix_and_sanitizes() {
        let sites = sample_sites();
        for target in [
            "www.alphapolis.co.jp",
            "alphapolis.co.jp",
            "アルファポリス",
            "https://www.alphapolis.co.jp/novel/123/456",
        ] {
            let plan = plan_cookie_paste(
                &sites,
                target,
                "  Cookie: aws-waf-token=tok123==; sid=first; sid=second;  \n",
                Some(" Firefox "),
                Some("2026-12-08T00:00:00Z".to_string()),
            )
            .unwrap();
            assert_eq!(plan.site, "www.alphapolis.co.jp", "{target}");
            assert_eq!(plan.host, "www.alphapolis.co.jp", "{target}");
            assert_eq!(plan.cookie_count, 2, "{target}");
            assert_eq!(plan.group.display_name(), "Firefox");
            assert_eq!(
                plan.group.merged_cookie(),
                "aws-waf-token=tok123==; sid=second"
            );
        }
    }

    #[test]
    fn plan_cookie_paste_rejects_malformed_or_injected_input_without_echoing_secret() {
        let sites = sample_sites();
        let secret = "SUPER_SECRET_TOKEN_VALUE";
        for bad_cookie in [
            "",
            "Cookie:   ",
            &format!("Set-Cookie: sid={secret}; Path=/; HttpOnly"),
            &format!("sid={secret}\r\nX-Injected: 1"),
            &format!("sid={secret}\nother=2"),
            &format!("not_a_pair_{secret}"),
            &format!("bad name={secret}"),
        ] {
            let err = plan_cookie_paste(&sites, "www.alphapolis.co.jp", bad_cookie, None, None)
                .unwrap_err()
                .to_string();
            assert!(!err.contains(secret), "error leaked cookie value: {err}");
        }
        assert!(plan_cookie_paste(&sites, "", "sid=1", None, None).is_err());
        assert!(plan_cookie_paste(&sites, "unknown.example.invalid", "sid=1", None, None).is_err());
    }

    #[test]
    fn plan_cookie_paste_returns_format_error_for_multibyte_prefixes_instead_of_panicking() {
        let sites = sample_sites();
        // どちらも接頭辞判定の固定バイト位置 (11 / 7) がマルチバイト文字の
        // 途中に当たり、修正前は文字境界以外のスライスで panic していた。
        for raw_cookie in [
            "クッキー: sid=SUPER_SECRET_TOKEN_VALUE",
            "クッキ sid=SUPER_SECRET_TOKEN_VALUE",
            "クッキー: これは Set-Cookie ではありません",
        ] {
            let err = plan_cookie_paste(&sites, "www.alphapolis.co.jp", raw_cookie, None, None)
                .unwrap_err()
                .to_string();
            assert!(
                !err.contains("SUPER_SECRET_TOKEN_VALUE"),
                "error leaked cookie value: {err}"
            );
        }
    }

    #[test]
    fn save_pasted_cookie_merges_and_lists_available_sites_with_login_first() {
        let sites = sample_sites();
        let listed = available_login_sites(&sites);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["site"], "www.alphapolis.co.jp");
        assert_eq!(listed[0]["has_login"], true);
        assert_eq!(listed[1]["site"], "plain.example.test");
        assert_eq!(listed[1]["has_login"], false);

        futures::executor::block_on(async {
            let store = crate::platform::mocks::MemoryCookieStore::default();
            let plan = plan_cookie_paste(
                &sites,
                "alphapolis.co.jp",
                "aws-waf-token=secret_val; sid=abc",
                Some("LXC"),
                None,
            )
            .unwrap();
            let message = save_pasted_cookie(&store, &plan).await.unwrap();
            assert!(message.contains("www.alphapolis.co.jp"));
            assert!(message.contains("2 件"));
            assert!(!message.contains("secret_val"));
            let stored = store.list_groups().await.unwrap();
            assert_eq!(stored["www.alphapolis.co.jp"].len(), 1);
            assert_eq!(stored["www.alphapolis.co.jp"][0].display_name(), "LXC");
            assert_eq!(
                stored["www.alphapolis.co.jp"][0].merged_cookie(),
                "aws-waf-token=secret_val; sid=abc"
            );
        });
    }
}
