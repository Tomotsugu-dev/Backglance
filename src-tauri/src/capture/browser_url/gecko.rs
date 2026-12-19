//! Firefox 系浏览器界面的规则，macOS 和 Windows 的读法共用。

/// 地址栏输入框的 id：macOS 上是 `AXDOMIdentifier`，Windows 上是 `AutomationId`。
pub(super) const URLBAR_ID: &str = "urlbar-input";

/// Returns `true` if `url` is Firefox's top-level browser chrome document container
/// (`chrome://browser/...`), which may host the address bar toolbar and content web areas.
pub(super) fn is_main_window_document(url: &str) -> bool {
    url.trim()
        .to_ascii_lowercase()
        .starts_with("chrome://browser/")
}

/// Returns `true` if `url` belongs to Firefox's own XUL/chrome UI shell or DevTools container
/// rather than the user's visited page.
pub(super) fn is_ui_document(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    is_main_window_document(&lower)
        || lower.starts_with("chrome://global/")
        || lower.starts_with("about:devtools")
}

/// Picks the most representative document URL from candidate document elements.
///
/// Firefox exposes its chrome UI shell (`chrome://browser/content/browser.xhtml`) as a document
/// alongside web documents. We drop chrome shell documents, prefer the first `http://` or
/// `https://` page, and otherwise fall back to the first non-shell internal URL (such as
/// `about:newtab`, `about:privatebrowsing`, `file://`, or `moz-extension://`).
pub(super) fn pick_page_url(candidates: &[String]) -> Option<String> {
    let mut fallback: Option<String> = None;
    for cand in candidates {
        if is_ui_document(cand) {
            continue;
        }
        let lower = cand.trim().to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(cand.clone());
        }
        if fallback.is_none() {
            fallback = Some(cand.clone());
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_documents_are_skipped_and_http_pages_preferred() {
        assert!(is_main_window_document(
            "chrome://browser/content/browser.xhtml"
        ));
        assert!(!is_main_window_document(
            "chrome://global/content/commonDialog.xhtml"
        ));
        assert!(!is_main_window_document("about:devtools-toolbox"));
        assert!(!is_main_window_document("about:newtab"));
        assert!(!is_main_window_document("https://github.com"));

        assert!(is_ui_document("chrome://browser/content/browser.xhtml"));
        assert!(is_ui_document("chrome://global/content/commonDialog.xhtml"));
        assert!(is_ui_document("about:devtools-toolbox"));
        assert!(!is_ui_document("about:newtab"));
        assert!(!is_ui_document("https://github.com"));

        assert_eq!(
            pick_page_url(&[
                "chrome://browser/content/browser.xhtml".into(),
                "about:blank".into(),
                "https://github.com/ZerothRound/Backglance".into(),
            ])
            .as_deref(),
            Some("https://github.com/ZerothRound/Backglance")
        );

        assert_eq!(
            pick_page_url(&[
                "chrome://browser/content/browser.xhtml".into(),
                "about:newtab".into(),
            ])
            .as_deref(),
            Some("about:newtab")
        );

        assert_eq!(
            pick_page_url(&[
                "chrome://browser/content/browser.xhtml".into(),
                "about:devtools-toolbox".into(),
            ]),
            None
        );
    }
}
