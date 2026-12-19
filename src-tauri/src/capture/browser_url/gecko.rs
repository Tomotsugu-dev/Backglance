//! Firefox 系浏览器的界面规则，macOS 和 Windows 的读法共用。
//!
//! Firefox 的界面本身也是网页文档：主窗口、侧栏、对话框、开发者工具都从 `chrome://` 网址加载。
//! 系统的辅助功能接口（macOS 的 AX、Windows 的 UI Automation）把它们和标签页里的网页一样报成文档。
//! 这里管这些文档叫「界面文档」，读网址时要认出来跳过。
//! 标签页里的内置页面（`about:newtab`、`about:preferences`、扩展的 `moz-extension://` 页面）不是界面文档。

/// 地址栏输入框的 id：macOS 上是 `AXDOMIdentifier`，Windows 上是 `AutomationId`。
pub(super) const URLBAR_ID: &str = "urlbar-input";

/// 判断 `url` 是不是 `chrome://browser/` 开头的文档。主窗口 `browser.xhtml` 属于这一类。
///
/// 地址栏和标签页都在主窗口文档里面，macOS 遍历时要进到这类文档里找。
/// 侧栏也属于这一类，进去找不到地址栏，不影响结果。
#[cfg(any(target_os = "macos", test))]
pub(super) fn is_main_window_document(url: &str) -> bool {
    url.trim()
        .to_ascii_lowercase()
        .starts_with("chrome://browser/")
}

/// 判断 `url` 是不是 Firefox 自己的界面文档，而不是标签页里的页面。
///
/// 界面文档都是 `chrome://` 网址，用户浏览的网页不会是这种网址；开发者工具面板是 `about:devtools` 开头。
/// 扩展的侧栏、弹出框也是 `moz-extension://` 文档，单看网址和扩展的标签页分不开，这里一律算页面。
pub(super) fn is_ui_document(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("chrome://") || lower.starts_with("about:devtools")
}

/// 从候选文档的网址里挑出标签页正在显示的页面。
///
/// 跳过界面文档。优先返回第一个 `http://` 或 `https://` 网址；没有就返回剩下的第一个
/// （如 `about:newtab`、`file://`）；一个都不剩时返回 `None`。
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

        // Firefox 自己的界面：窗口、侧栏、对话框、开发者工具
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
        // 标签页里显示的页面，内置页面也算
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
