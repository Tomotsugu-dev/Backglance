//! Accessibility tree identification rules for Firefox and Gecko-based browsers, shared by
//! macOS (AX) and Windows (UIA).
//!
//! Both readers take the URL from the document nodes, never from the address bar: the address
//! bar can hold text the user typed and left without pressing Enter, even after it loses focus.
//!
//! Gecko exposes parts of its own UI (for example, dialogs and DevTools) as document nodes
//! alongside web pages. This module distinguishes two document categories:
//! - Browser UI documents (`chrome://`, `about:devtools`): skipped when selecting a page URL.
//! - Tab content documents (`http(s)://`, `about:newtab`, `file://`, `moz-extension://`, etc.):
//!   valid page URL candidates.

/// Returns `true` if `url` belongs to Firefox's own UI shell (`chrome://`) or DevTools
/// (`about:devtools`) rather than tab content.
///
/// `moz-extension://` can represent either an extension tab or a sidebar/popup and cannot be
/// distinguished by URL alone, so it is treated as page content.
pub(super) fn is_ui_document(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("chrome://") || lower.starts_with("about:devtools")
}

/// Selects the most representative page URL from candidate document URLs.
///
/// Skips all UI documents ([`is_ui_document`]), preferring the first `http://` or `https://` URL,
/// otherwise falling back to the first remaining candidate (e.g. `about:newtab`, `file://`).
/// Returns `None` if no candidates remain.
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
        // Firefox UI documents: main window, sidebars, dialogs, and DevTools.
        for ui in [
            "chrome://browser/content/browser.xhtml",
            "chrome://browser/content/places/bookmarksSidebar.xhtml",
            "chrome://global/content/commonDialog.xhtml",
            "chrome://mozapps/content/downloads/unknownContentType.xhtml",
            "chrome://pippki/content/certViewer.xhtml",
            "chrome://devtools/content/inspector/index.xhtml",
            "about:devtools-toolbox",
        ] {
            assert!(is_ui_document(ui), "{ui} is Firefox UI");
        }
        // Pages displayed inside tabs, including built-in and extension pages.
        for page in [
            "https://github.com",
            "about:newtab",
            "about:preferences",
            "about:logins",
            "moz-extension://abcd/options.html",
        ] {
            assert!(!is_ui_document(page), "{page} is a page");
        }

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
