use std::collections::{HashMap, VecDeque};

use crate::error::Result;
use crate::platform::{HttpClient, RateLimiter};

use super::http_policy;
use super::preprocess::PreprocessJobs;
use super::site_setting::SiteSetting;
use super::types::{MAX_SECTION_CACHE, SectionElement, SubtitleInfo};
use super::util::{build_section_url, pretreatment_source_with_jobs};

pub struct SectionCache {
    cache: HashMap<String, SectionElement>,
    order: VecDeque<String>,
    context: Option<[u8; 32]>,
}

impl Default for SectionCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SectionCache {
    pub fn new() -> Self {
        Self {
            cache: HashMap::new(),
            order: VecDeque::new(),
            context: None,
        }
    }

    fn bind_policy(&mut self, policy: &http_policy::FetchPolicy) {
        let context = policy.cache_context();
        if context.is_none() || self.context != context {
            self.cache.clear();
            self.order.clear();
            self.context = context;
        }
    }

    pub fn get(&self, key: &str) -> Option<&SectionElement> {
        self.cache.get(key)
    }

    pub fn insert(&mut self, key: String, element: SectionElement) {
        if !self.cache.contains_key(&key) {
            while self.cache.len() >= MAX_SECTION_CACHE {
                let Some(oldest_key) = self.order.pop_front() else {
                    break;
                };
                self.cache.remove(&oldest_key);
            }
            self.order.push_back(key.clone());
        }
        self.cache.insert(key, element);
    }
}

fn section_cache_key(setting: &SiteSetting, toc_url: &str, subtitle: &SubtitleInfo) -> String {
    build_section_url(setting, toc_url, &subtitle.href)
}

pub async fn download_section(
    http: &dyn HttpClient,
    rate_limiter: &dyn RateLimiter,
    cache: &mut SectionCache,
    setting: &SiteSetting,
    subtitle: &SubtitleInfo,
    toc_url: &str,
    jobs: &mut PreprocessJobs,
) -> Result<(SectionElement, String)> {
    let url = section_cache_key(setting, toc_url, subtitle);
    let policy = http_policy::FetchPolicy::for_site(setting);
    jobs.bind_policy(&policy, &url);
    cache.bind_policy(&policy);
    if let Some(cached) = cache.get(&url) {
        return Ok((cached.clone(), String::new()));
    }

    let mut html_source = match jobs.json_source(&url) {
        Some(source) => source,
        None => http_policy::fetch_text(http, rate_limiter, &url, &policy, Some(setting.encoding())).await?,
    };
    pretreatment_source_with_jobs(super::util::PretreatmentRequest {
        http,
        rate_limiter,
        policy: &policy,
        src: &mut html_source,
        encoding: setting.encoding(),
        setting: Some(setting),
        jobs,
        url: &url,
    })
    .await?;
    if setting.compiled_error_message_pattern().is_some_and(|pattern| pattern.is_match(&html_source))
    {
        return Err(crate::error::NarouError::Http(format!("section is unavailable while fetching {url}")));
    }
    if setting.is_login_wall(&html_source) {
        // ログインページが本文として返された。`login_wall_error: login` の
        // サイトは認証エラーとして返し、別の保存済みログインで再試行できる
        // ようにする。既定は従来どおりの失敗。
        return Err(match setting.login_wall_error {
            super::site_setting::LoginWallError::Login => setting.login_wall_failure(),
            super::site_setting::LoginWallError::NotFound => {
                crate::error::NarouError::Http(format!("section is unavailable while fetching {url}"))
            }
        });
    }
    let (element, raw_html) = parse_section_html(setting, html_source)?;
    cache.insert(url, element.clone());
    Ok((element, raw_html))
}

pub fn parse_section_html(
    setting: &SiteSetting,
    html_source: String,
) -> Result<(SectionElement, String)> {
    let mut element = SectionElement {
        data_type: "html".to_string(),
        introduction: String::new(),
        postscript: String::new(),
        body: String::new(),
    };

    if let Some(re) = setting.compiled_introduction_pattern()
        && let Some(caps) = re.captures(&html_source)
    {
        element.introduction = caps
            .name("introduction")
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
    }

    if let Some(re) = setting.compiled_postscript_pattern()
        && let Some(caps) = re.captures(&html_source)
    {
        element.postscript = caps
            .name("postscript")
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
    }

    if let Some(re) = setting.compiled_body_pattern()
        && let Some(caps) = re.captures(&html_source)
    {
        element.body = caps
            .name("body")
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
    }

    if setting.require_body && element.body.trim().is_empty() {
        return Err(crate::error::NarouError::SiteSetting(format!(
            "{}: 本文を抽出できませんでした。サイト定義の body_pattern を確認してください。",
            setting.sitename
        )));
    }

    Ok((element, html_source))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subtitle(index: &str, href: &str) -> SubtitleInfo {
        SubtitleInfo {
            index: index.to_string(),
            href: href.to_string(),
            chapter: String::new(),
            subchapter: String::new(),
            subtitle: "subtitle".to_string(),
            file_subtitle: "subtitle".to_string(),
            subdate: String::new(),
            subupdate: None,
            download_time: None,
            download_revision: 0,
        }
    }

    #[test]
    fn section_cache_key_uses_resolved_section_url_not_index() {
        let settings = SiteSetting::load_all().unwrap();
        let setting = settings.iter().find(|s| s.domain == "kakuyomu.jp").unwrap();
        let toc_url = "https://kakuyomu.jp/works/111";

        let first = subtitle("10", "/works/111/episodes/10");
        let second = subtitle("10", "/works/222/episodes/10");

        assert_ne!(
            section_cache_key(setting, toc_url, &first),
            section_cache_key(setting, toc_url, &second)
        );
    }

    #[test]
    fn hameln_section_patterns_extract_ruby_body_and_author_notes() {
        let settings = SiteSetting::load_all().unwrap();
        let setting = settings.iter().find(|s| s.domain == "syosetu.org").unwrap();
        let html = r#"
<div id="maegaki">前書き<ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby><br><hr><br></div>
<div id="honbun"><p>本文<ruby><rb>死線</rb><rp>(</rp><rt>デッドライン</rt><rp>)</rp></ruby></p></div>
<div id="atogaki"><br><hr><br>後書き</div>
<span id="analytics_end"></span>
"#;

        let (section, _) = parse_section_html(setting, html.to_string()).unwrap();

        assert_eq!(
            section.introduction,
            "前書き<ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>"
        );
        assert_eq!(
            section.body,
            "<p>本文<ruby><rb>死線</rb><rp>(</rp><rt>デッドライン</rt><rp>)</rp></ruby></p>"
        );
        assert_eq!(section.postscript, "後書き");
    }

    /// 現行マークアップ (2026-12 以降): honbun div は
    /// `data-correct-episode` / `data-correct-revision` などの属性を持つ。
    /// `<div id="honbun">` に完全一致した旧パターンは本文を拾えず、
    /// 空のまま保存されていた。
    #[test]
    fn hameln_section_patterns_extract_body_with_data_attributes() {
        let settings = SiteSetting::load_all().unwrap();
        let setting = settings.iter().find(|s| s.domain == "syosetu.org").unwrap();
        let html = concat!(
            r#"<div id="maegaki" data-novel="1">前書き<br><hr><br></div>"#,
            "\n",
            r#"<div id="honbun" data-correct-episode="4427664" data-correct-revision="d421215"><p>本文</p><a href="https://pic.syosetu.org/novel/1.png" alt="挿絵" name='img'>【挿絵表示】</a></div>"#,
            "\n",
            r#"<div id="atogaki" data-post="x"><br><hr><br>後書き</div>"#,
            "\n",
            r#"<span id="analytics_end"></span>"#,
        );

        let (section, _) = parse_section_html(setting, html.to_string()).unwrap();

        assert_eq!(section.introduction, "前書き");
        assert_eq!(
            section.body,
            "<p>本文</p><a href=\"https://pic.syosetu.org/novel/1.png\" alt=\"挿絵\" name='img'>【挿絵表示】</a>"
        );
        assert_eq!(section.postscript, "後書き");

        // 挿絵リンクは illust_grep_pattern が本文から拾える。
        let illust = regex::Regex::new(setting.illust_grep_pattern.as_deref().unwrap()).unwrap();
        assert_eq!(
            &illust.captures(&section.body).unwrap()["src"],
            "https://pic.syosetu.org/novel/1.png"
        );
    }

    /// `require_body: true` により honbun が無い・空のページはエラーになり、
    /// 空本文がそのまま保存されない。
    #[test]
    fn hameln_section_rejects_empty_or_missing_body() {
        let settings = SiteSetting::load_all().unwrap();
        let setting = settings.iter().find(|s| s.domain == "syosetu.org").unwrap();
        assert!(setting.require_body);

        for html in [
            r#"<div class="ss">本文を含まないページ</div><span id="analytics_end"></span>"#,
            r#"<div id="honbun" data-correct-episode="1"></div><span id="analytics_end"></span>"#,
            r#"<div id="honbun"></div><div id="atogaki"><br><hr><br>後書き</div><span id="analytics_end"></span>"#,
            r#"<div id="honbun">　 </div><span id="analytics_end"></span>"#,
        ] {
            assert!(
                parse_section_html(setting, html.to_string()).is_err(),
                "{html}"
            );
        }
    }

    #[test]
    fn akatsuki_body_pattern_extracts_reading_body() {
        let settings = SiteSetting::load_all().unwrap();
        let setting = settings.iter().find(|s| s.domain == "www.akatsuki-novels.com").unwrap();
        let mut html = r#"
<div class="reading-pane">
  <div class="ad-slot my-6 text-center">広告</div>
  <div class="whitespace-pre-line reading-body mt-6">　本文一行目。
<ruby><rb>扇皇</rb><rp>（</rp><rt>せんおう</rt><rp>）</rp></ruby> ゼンヒ。
　本文二行目。 </div>
  <div class="ad-slot my-6 text-center">広告</div>
</div>
"#.to_string();

        // 実際の取得経路と同じく前処理を先に通す (生改行を <br> に変換する)。
        crate::downloader::util::pretreatment_source(&mut html, "UTF-8", Some(setting));
        let (section, _) = parse_section_html(setting, html).unwrap();

        assert_eq!(
            section.body,
            "　本文一行目。<br><ruby><rb>扇皇</rb><rp>（</rp><rt>せんおう</rt><rp>）</rp></ruby> ゼンヒ。<br>　本文二行目。 "
        );
        assert!(section.introduction.is_empty());
        assert!(section.postscript.is_empty());
    }
}
