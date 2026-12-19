//! Accessibility tree identification rules for Firefox and Gecko-based browsers, shared by
//! macOS (AX) and Windows (UIA).
//!
//! Gecko exposes its own browser chrome (main windows, sidebars, dialogs, DevTools) as document
//! nodes alongside web pages. This module distinguishes three document categories:
//! - Main window container documents (`chrome://browser/`): host the address bar and tab content.
//! - Browser UI documents (`chrome://`, `about:devtools`): skipped when selecting a page URL.
//! - Tab content documents (`http(s)://`, `about:newtab`, `file://`, `moz-extension://`, etc.):
//!   valid page URL candidates.

/// Element identifier for the address bar input (`AXDOMIdentifier` on macOS, `AutomationId` on Windows).
pub(super) const URLBAR_ID: &str = "urlbar-input";

/// Returns `true` if `url` is a Firefox main window container document (`chrome://browser/` prefix,
/// such as `browser.xhtml`).
///
/// Both the address bar and tab content live beneath this document, so accessibility traversal must
/// descend into it. Sidebars sharing the prefix contain no address bar and do not cause false matches.
#[cfg(any(target_os = "macos", test))]
pub(super) fn is_main_window_document(url: &str) -> bool {
    url.trim()
        .to_ascii_lowercase()
        .starts_with("chrome://browser/")
}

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
        assert!(is_main_window_document(
            "chrome://browser/content/browser.xhtml"
        ));
        assert!(!is_main_window_document(
            "chrome://global/content/commonDialog.xhtml"
        ));
        assert!(!is_main_window_document("about:devtools-toolbox"));
        assert!(!is_main_window_document("about:newtab"));
        assert!(!is_main_window_document("https://github.com"));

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
