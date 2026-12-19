//! Firefox / Gecko 系浏览器的辅助功能树识别规则，供 macOS（AX）与 Windows（UIA）共用。
//!
//! Gecko 的浏览器外壳（主窗口、侧栏、对话框、开发者工具）同样以文档节点暴露在辅助功能树中，
//! 与真实标签页混在一起。本模块区分三类文档：
//! - 主窗口容器文档（`chrome://browser/`）：承载地址栏与标签页内容区；
//! - 浏览器界面文档（`chrome://`、`about:devtools`）：提取页面 URL 时过滤；
//! - 标签页内容文档（`http(s)://`、`about:newtab`、`file://`、`moz-extension://` 等）：候选页面 URL。

/// 地址栏输入框的元素标识（macOS 对应 `AXDOMIdentifier`，Windows 对应 `AutomationId`）。
pub(super) const URLBAR_ID: &str = "urlbar-input";

/// 判断 `url` 是否为 Firefox 浏览器主窗口容器文档（`chrome://browser/` 前缀，如 `browser.xhtml`）。
///
/// 地址栏与标签页均嵌套在该类文档之下，遍历辅助功能树时需进入其子树；
/// 同前缀的侧栏文档不含地址栏，进入后不会产生误匹配。
#[cfg(any(target_os = "macos", test))]
pub(super) fn is_main_window_document(url: &str) -> bool {
    url.trim()
        .to_ascii_lowercase()
        .starts_with("chrome://browser/")
}

/// 判断 `url` 是否属于浏览器自身界面文档（`chrome://` 外壳或 `about:devtools` 面板），而非标签页内容。
///
/// `moz-extension://` 既可能是扩展标签页也可能是侧栏或弹窗，仅凭 URL 无法区分，统一视为内容页。
pub(super) fn is_ui_document(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("chrome://") || lower.starts_with("about:devtools")
}

/// 从候选文档 URL 列表中选出最具代表性的页面 URL。
///
/// 跳过所有界面文档（[`is_ui_document`]），优先返回首个 `http://` 或 `https://` URL；
/// 若不存在则回退至首个其余候选 URL（如 `about:newtab`、`file://`），全部被过滤时返回 `None`。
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
