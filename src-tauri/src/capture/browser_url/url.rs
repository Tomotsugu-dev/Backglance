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

/// Normalizes raw text read from an address bar or document element into a URL with a scheme;
/// returns `None` if it cannot be recognized as a URL.
///
/// Preserves known schemes (including internal pages such as `chrome://`, `about:`, `file://`,
/// and `moz-extension://`) and prepends `https://` to bare domains or `localhost` addresses.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
pub(crate) fn normalize_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_lowercase();
    // Keep strings that already carry a recognized scheme (internal pages are preserved for
    // privacy keyword matching upstream).
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("chrome://")
        || lower.starts_with("edge://")
        || lower.starts_with("about:")
        || lower.starts_with("file://")
        || lower.starts_with("moz-extension://")
    {
        return Some(s.to_string());
    }
    // Some browsers hide `https://` in the address bar (e.g. "example.com/path" or "localhost:5173/...").
    // Prepend `https://` when there are no spaces or characters >= U+4E00 (to reject common CJK search
    // queries) and the text contains `.` or starts with bare `localhost`.
    if !s.contains(' ') && (s.contains('.') || is_bare_localhost(&lower)) {
        let has_cjk = s.chars().any(|c| c >= '\u{4E00}');
        if !has_cjk {
            return Some(format!("https://{s}"));
        }
    }
    None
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
            Some("https://localhost")
        );
    }

    #[test]
    fn normalize_url_中文_或_空格_拒收() {
        assert!(normalize_url("百度一下").is_none());
        assert!(normalize_url("hello world").is_none());
        assert!(normalize_url("Search with Google or enter address").is_none());
        assert!(normalize_url("").is_none());
    }
}
