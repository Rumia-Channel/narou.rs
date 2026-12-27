//! バージョン文字列の比較（native の自己更新と Worker の `/api/version/*` が共有する）。
//!
//! `src/version.rs` は native 専用ビルドに閉じているため、比較だけをここへ切り出して
//! 両方のビルドから使えるようにする。依存は標準ライブラリだけ。

/// Extract the numeric `x.y.z` core from a version string, ignoring `v`
/// prefixes, suffixes like `(develop)`/`(local-build)`, and any invisible
/// characters that may slip into release metadata.
pub fn version_core(version: &str) -> String {
    let mut core = String::new();
    for ch in version.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            core.push(ch);
        } else if !core.is_empty() {
            break;
        }
    }
    core.trim_end_matches('.').to_string()
}

/// Numeric semver-style comparison of two version cores.
/// Returns `Some(Ordering)` when both sides parse, `None` otherwise.
pub fn version_compare(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let parse = |v: &str| -> Option<Vec<u64>> {
        let parts: Option<Vec<u64>> = v.split('.').map(|p| p.parse().ok()).collect();
        parts.filter(|p| !p.is_empty())
    };
    let (av, bv) = (parse(a)?, parse(b)?);
    let len = av.len().max(bv.len());
    for i in 0..len {
        let x = av.get(i).copied().unwrap_or(0);
        let y = bv.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => {}
            ord => return Some(ord),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

/// `true` when `current` is at most `boundary` (e.g. `version_at_most("0.4.0")`
/// for the self-update variant prompt). Unparseable input returns `false`.
pub fn version_at_most(current: &str, boundary: &str) -> bool {
    matches!(
        version_compare(&version_core(current), boundary),
        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
    )
}

/// GitHub Releases の Atom フィード。
/// `api.github.com` の未認証レート制限 (60 回/時/IP) に掛からず最新リリースを参照できる
/// (native `src/web/misc.rs` と Worker の共有定数)。
pub const RELEASES_ATOM_URL: &str =
    "https://github.com/Rumia-Channel/narou.rs/releases.atom";
pub const RELEASES_PAGE_URL: &str =
    "https://github.com/Rumia-Channel/narou.rs/releases/latest";
const RELEASE_TAG_PREFIX: &str =
    "https://github.com/Rumia-Channel/narou.rs/releases/tag/";

/// Atom フィードの先頭エントリから (バージョンコア, リリース URL) を取り出す。
/// 先頭以外のエントリや別ホストのリンクは採用しない。
pub fn parse_latest_release_from_atom(atom: &str) -> Option<(String, String)> {
    let entry_start = atom.find("<entry")?;
    let entry = &atom[entry_start..];
    let entry_end = entry.find("</entry>").unwrap_or(entry.len());
    let entry = &entry[..entry_end];
    let version = version_core(extract_tag(entry, "<title", "</title>")?);
    if version.is_empty() {
        return None;
    }
    let mut rest = entry;
    while let Some(link_start) = rest.find("<link") {
        let tag_end = rest[link_start..].find('>')? + link_start;
        let tag = &rest[link_start..tag_end];
        if tag.contains("rel=\"alternate\"")
            && let Some(href) = extract_attr(tag, "href")
            && href.starts_with(RELEASE_TAG_PREFIX)
        {
            return Some((version, href.to_string()));
        }
        rest = &rest[tag_end + 1..];
    }
    Some((version, RELEASES_PAGE_URL.to_string()))
}

fn extract_tag<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let gt = text[start..].find('>')? + start;
    let end = text[gt + 1..].find(close)? + gt + 1;
    Some(text[gt + 1..end].trim())
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

#[cfg(test)]
mod release_atom_tests {
    use super::*;

    const ATOM_SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from narou.rs</title>
  <entry>
    <id>tag:github.com,2008:Repository/1202008539/v0.7.7</id>
    <updated>2026-12-26T18:19:07Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/Rumia-Channel/narou.rs/releases/tag/v0.7.7"/>
    <title>v0.7.7</title>
  </entry>
  <entry>
    <title>v0.7.6</title>
    <link rel="alternate" type="text/html" href="https://github.com/Rumia-Channel/narou.rs/releases/tag/v0.7.6"/>
  </entry>
</feed>"#;

    #[test]
    fn parses_first_release_entry() {
        assert_eq!(
            parse_latest_release_from_atom(ATOM_SAMPLE),
            Some((
                "0.7.7".to_string(),
                "https://github.com/Rumia-Channel/narou.rs/releases/tag/v0.7.7".to_string()
            ))
        );
    }

    #[test]
    fn ignores_entries_without_a_release_tag_link() {
        let atom = r#"<feed><title>Release notes</title><entry><title>v0.7.7</title><link rel="alternate" href="https://example.com/other"/></entry></feed>"#;
        assert_eq!(
            parse_latest_release_from_atom(atom),
            Some(("0.7.7".to_string(), RELEASES_PAGE_URL.to_string()))
        );
    }

    #[test]
    fn rejects_empty_feed() {
        assert_eq!(parse_latest_release_from_atom("<feed></feed>"), None);
    }
}
