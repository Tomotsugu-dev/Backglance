//! Browser URL normalization and stats hostname extraction.

/// Extracts a normalized hostname for website statistics (lowercased, trailing `.` and `www.`
/// prefix stripped, port omitted).
///
/// Only `http://` and `https://` URLs are accepted; internal browser pages (`chrome://`, `about:`,
/// `file://`, etc.), unparseable strings, and empty hosts return `None`. Subdomains are preserved
/// (e.g. `docs.github.com` stays separate from `github.com`) without a public suffix list. Only
/// this hostname is persisted for stats; full URLs are never stored.
pub fn host_for_stats(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    // Reject bare prefix-only hosts such as "https://www./" or "https://www".
    if host.is_empty() || host == "www" {
        None
    } else {
        Some(host.to_string())
    }
}

/// Decodes an encoded URL into a human-readable form: unescapes `%XX` percent-encoding and
/// converts `xn--` Punycode hostnames to Unicode.
///
/// Invalid UTF-8 byte sequences are replaced with `U+FFFD` without aborting the rest of the URL.
/// The returned string is meant for substring matching and is not guaranteed to remain a valid URL.
pub(crate) fn url_to_unicode(url: &str) -> String {
    // Decode to raw bytes before lossy UTF-8 conversion so one malformed escape does not fail the
    // whole URL.
    let bytes = urlencoding::decode_binary(url.as_bytes());
    let unicode = String::from_utf8_lossy(&bytes).into_owned();
    let host = url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned));
    match host {
        Some(host) if host.contains("xn--") => {
            unicode.replacen(&host, &url::quirks::domain_to_unicode(&host), 1)
        }
        _ => unicode,
    }
}

/// Normalizes raw text read from an address bar or document element into a URL with a scheme;
/// returns `None` if it cannot be recognized as a URL.
///
/// Preserves known schemes (including internal pages such as `chrome://`, `about:`, `file://`,
/// and `moz-extension://`) and prepends `https://` to bare domains or `localhost` addresses.
/// `http(s)` URLs are canonicalized via [`standard_form`].
#[cfg(any(target_os = "windows", target_os = "macos", test))]
pub(crate) fn normalize_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(standard_form(s));
    }
    // Keep strings that already carry a recognized scheme (internal pages are preserved for
    // privacy keyword matching upstream).
    if lower.starts_with("chrome://")
        || lower.starts_with("edge://")
        || lower.starts_with("about:")
        || lower.starts_with("file://")
        || lower.starts_with("moz-extension://")
    {
        return Some(s.to_string());
    }
    // Browsers often hide `https://` in the address bar (e.g. "example.com/path", "localhost:5173").
    // Reject CJK only in the host (to filter search queries) because decoded paths/queries may contain CJK.
    if !s.contains(' ') && (s.contains('.') || is_bare_localhost(&lower)) {
        let host = s.split(['/', '?', '#']).next().unwrap_or_default();
        let host_has_cjk = host.chars().any(|c| c >= '\u{4E00}');
        if !host_has_cjk {
            return Some(standard_form(&format!("https://{s}")));
        }
    }
    None
}

/// Canonicalizes `url` via `url::Url`, returning it unchanged if parsing fails.
///
/// Keeps display-formatted address bar text (omitted trailing `/`, decoded UTF-8) and raw
/// document URLs identical for the same page.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn standard_form(url: &str) -> String {
    url::Url::parse(url).map_or_else(|_| url.to_string(), String::from)
}

#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn is_bare_localhost(lower: &str) -> bool {
    lower == "localhost" || lower.starts_with("localhost:") || lower.starts_with("localhost/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lowercases, strips `www.` and port, preserves subdomains; rejects non-http(s) and internal URLs.
    #[test]
    fn host_for_stats_normalizes_and_filters() {
        assert_eq!(
            host_for_stats("https://www.GitHub.com/Tomotsugu-dev/Hindsight?x=1"),
            Some("github.com".into())
        );
        assert_eq!(
            host_for_stats("https://docs.github.com/en"),
            Some("docs.github.com".into()),
            "subdomains stay separate from the root domain"
        );
        assert_eq!(
            host_for_stats("http://localhost:5173/chat"),
            Some("localhost".into()),
            "port is omitted from stats host"
        );
        assert_eq!(
            host_for_stats("https://192.168.1.10:8080/"),
            Some("192.168.1.10".into())
        );
        assert_eq!(
            host_for_stats("https://www./"),
            None,
            "empty after stripping www."
        );
        for internal in [
            "chrome://settings",
            "about:blank",
            "about:newtab",
            "about:privatebrowsing",
            "file:///tmp/a.html",
            "edge://flags",
            "moz-extension://12345678-1234-1234-1234-1234567890ab/popup.html",
        ] {
            assert_eq!(
                host_for_stats(internal),
                None,
                "{internal} is not a website"
            );
        }
        assert_eq!(host_for_stats("not a url"), None);
        assert_eq!(host_for_stats(""), None);
    }

    #[test]
    fn normalize_url_带_scheme() {
        assert_eq!(
            normalize_url("https://example.com/").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(
            normalize_url("chrome://settings").as_deref(),
            Some("chrome://settings")
        );
        assert_eq!(
            normalize_url("about:newtab").as_deref(),
            Some("about:newtab")
        );
        assert_eq!(
            normalize_url("moz-extension://abcd/options.html").as_deref(),
            Some("moz-extension://abcd/options.html")
        );
    }

    #[test]
    fn normalize_url_无_scheme_补_https() {
        assert_eq!(
            normalize_url("example.com/path").as_deref(),
            Some("https://example.com/path")
        );
        assert_eq!(
            normalize_url("localhost:5173/chat").as_deref(),
            Some("https://localhost:5173/chat")
        );
        assert_eq!(
            normalize_url("localhost").as_deref(),
            Some("https://localhost/")
        );
    }

    #[test]
    fn normalize_url_中文_或_空格_拒收() {
        assert!(normalize_url("百度一下").is_none());
        assert!(normalize_url("hello world").is_none());
        assert!(normalize_url("Search with Google or enter address").is_none());
        assert!(normalize_url("").is_none());
    }

    /// 地址栏会把路径和查询里的中文解码后显示（Firefox 实测如此）；只有域名里的中文才拒收。
    #[test]
    fn normalize_url_路径里的中文照收() {
        assert!(normalize_url("example.com/中文/页面?q=测试").is_some());
        assert!(normalize_url("example.com#章节").is_some());
        assert!(normalize_url("中文.com").is_none());
        assert!(normalize_url("中文.com/path").is_none());
    }

    /// 同一个页面，地址栏显示的和页面给的写法不同，规范化后必须是同一串：采集按整串网址判断换没换页面。
    /// 右列是 Firefox 实测从页面读到的值；第三组是带 scheme 的中文域名。
    #[test]
    fn normalize_url_同一页面两种写法结果相同() {
        for (shown, page) in [
            ("example.com", "https://example.com/"),
            (
                "example.com/中文/页面?q=测试",
                "https://example.com/%E4%B8%AD%E6%96%87/%E9%A1%B5%E9%9D%A2?q=%E6%B5%8B%E8%AF%95",
            ),
            (
                "https://例子测试不存在.com/path",
                "https://xn--ihq29ad1otregb823svx8b.com/path",
            ),
        ] {
            assert_eq!(normalize_url(shown).as_deref(), Some(page), "{shown}");
            assert_eq!(normalize_url(page).as_deref(), Some(page), "{page}");
        }
    }
}
