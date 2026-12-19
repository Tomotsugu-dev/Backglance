//! macOS Accessibility (`AXUIElement`) URL reader for Firefox and Gecko-based browsers.
//!
//! Firefox does not expose an AppleScript scripting dictionary for tabs. Instead, querying
//! `AXRole` on its `AXUIElement` application wakes Gecko's accessibility tree (without setting
//! `AXEnhancedUserInterface`, avoiding window manager side effects from Bug 1664992), and a
//! bounded BFS over the focused window extracts the address bar (`AXDOMIdentifier ==
//! "urlbar-input"`) or falls back to the active `AXWebArea`'s `AXURL`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::raw::c_char;
use std::time::{Duration, Instant};

use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex};
use core_foundation_sys::base::{
    kCFAllocatorDefault, CFGetTypeID, CFIndex, CFRelease, CFRetain, CFTypeID, CFTypeRef,
};
use core_foundation_sys::string::{
    kCFStringEncodingUTF8, CFStringCreateWithBytes, CFStringGetCString, CFStringGetLength,
    CFStringGetMaximumSizeForEncoding, CFStringGetTypeID, CFStringRef,
};
use core_foundation_sys::url::{CFURLGetString, CFURLGetTypeID};

use super::super::gecko::{is_main_window_document, pick_page_url, URLBAR_ID};
use super::super::url::normalize_url;
use crate::capture::focus::WindowInfo;

const AX_ERROR_SUCCESS: i32 = 0;
const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.5;
const AX_MAX_DEPTH: usize = 14;
const AX_MAX_NODES: usize = 500;
const AX_TIME_BUDGET: Duration = Duration::from_millis(250);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout_in_seconds: f32) -> i32;
    fn AXUIElementGetTypeID() -> CFTypeID;
}

/// Owns a retained CoreFoundation object reference and releases it on drop.
struct CfRef(CFTypeRef);

impl CfRef {
    fn from_retained(raw: CFTypeRef) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        // SAFETY: `CfRef` is only constructed from non-null, retained CoreFoundation references.
        unsafe { CFRelease(self.0) };
    }
}

fn cf_string(s: &str) -> Option<CfRef> {
    // SAFETY: `s.as_ptr()` is valid for `s.len()` bytes; `CFStringCreateWithBytes` copies them.
    let raw = unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as CFIndex,
            kCFStringEncodingUTF8,
            0,
        )
    };
    CfRef::from_retained(raw.cast())
}

fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    // SAFETY: Caller verified `cf_str` is a valid `CFStringRef`.
    unsafe {
        let len = CFStringGetLength(cf_str);
        if len < 0 {
            return None;
        }
        let max_size = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8);
        if max_size < 0 {
            return None;
        }
        let buf_len = (max_size as usize).saturating_add(1);
        let mut buf = vec![0u8; buf_len];
        if CFStringGetCString(
            cf_str,
            buf.as_mut_ptr().cast::<c_char>(),
            buf_len as CFIndex,
            kCFStringEncodingUTF8,
        ) == 0
        {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8(buf[..nul].to_vec()).ok()
    }
}

fn ax_copy_attr(el: CFTypeRef, attr: &str) -> Option<CfRef> {
    let key = cf_string(attr)?;
    let mut value: CFTypeRef = std::ptr::null();
    // SAFETY: `el` is a valid AXUIElementRef and `key.0` is a valid CFStringRef.
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.0.cast(), &raw mut value) };
    if err != AX_ERROR_SUCCESS {
        return None;
    }
    CfRef::from_retained(value)
}

fn ax_copy_string(el: CFTypeRef, attr: &str) -> Option<String> {
    let val = ax_copy_attr(el, attr)?;
    // SAFETY: `val.0` is a valid non-null CFTypeRef; we verify its type ID before casting.
    unsafe {
        if CFGetTypeID(val.0) != CFStringGetTypeID() {
            return None;
        }
        cf_string_to_rust(val.0.cast())
    }
}

fn ax_copy_url_string(el: CFTypeRef, attr: &str) -> Option<String> {
    let val = ax_copy_attr(el, attr)?;
    // SAFETY: `val.0` is a valid non-null CFTypeRef; `CFURLGetString` returns a borrowed
    // `CFStringRef` owned by `val` for the lifetime of `val`.
    unsafe {
        let tid = CFGetTypeID(val.0);
        if tid == CFURLGetTypeID() {
            let cf_str = CFURLGetString(val.0.cast());
            cf_string_to_rust(cf_str)
        } else if tid == CFStringGetTypeID() {
            cf_string_to_rust(val.0.cast())
        } else {
            None
        }
    }
}

fn set_ax_timeout(el: CFTypeRef) {
    // SAFETY: `el` is a valid non-null AXUIElementRef. Apple's messaging timeout applies per
    // element unless configured system-wide, so we apply it to the app, window, and each child.
    unsafe {
        let _ = AXUIElementSetMessagingTimeout(el, AX_MESSAGING_TIMEOUT_SECS);
    }
}

fn ax_copy_children(el: CFTypeRef) -> Vec<CfRef> {
    let Some(arr) = ax_copy_attr(el, "AXChildren") else {
        return Vec::new();
    };
    // SAFETY: `arr.0` is a valid non-null CFTypeRef; elements are retained before returning.
    unsafe {
        if CFGetTypeID(arr.0) != CFArrayGetTypeID() {
            return Vec::new();
        }
        let ax_tid = AXUIElementGetTypeID();
        let count = CFArrayGetCount(arr.0.cast());
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for idx in 0..count {
            let item: *const c_void = CFArrayGetValueAtIndex(arr.0.cast(), idx);
            if item.is_null() || CFGetTypeID(item) != ax_tid {
                continue;
            }
            if let Some(child) = CfRef::from_retained(CFRetain(item)) {
                set_ax_timeout(child.0);
                out.push(child);
            }
        }
        out
    }
}

fn frontmost_matches_pid(expected_pid: u32) -> bool {
    use objc2_app_kit::NSWorkspace;
    objc2::rc::autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let Some(app) = workspace.frontmostApplication() else {
            return true;
        };
        let pid = app.processIdentifier();
        pid <= 0 || pid as u32 == expected_pid
    })
}

/// Reads the current page URL from a focused Firefox / Gecko window via macOS Accessibility.
///
/// Returns `None` silently when macOS Accessibility permission is missing, when the foreground
/// process changed, or when no URL can be extracted within the traversal budget.
pub(super) fn read_url(window: &WindowInfo) -> Option<String> {
    if !crate::permissions::is_accessibility_granted()
        || window.pid == 0
        || window.pid > i32::MAX as u32
    {
        return None;
    }
    if !frontmost_matches_pid(window.pid) {
        return None;
    }

    // SAFETY: `AXUIElementCreateApplication` returns a retained AXUIElementRef (or null).
    let ax_app = CfRef::from_retained(unsafe { AXUIElementCreateApplication(window.pid as i32) })?;
    set_ax_timeout(ax_app.0);

    // Querying `AXRole` on the application triggers Gecko's lazy accessibility initialization
    // (`GeckoNSApplication::accessibilityRole`) without setting `AXEnhancedUserInterface`.
    let _ = ax_copy_attr(ax_app.0, "AXRole");

    let win = ax_copy_attr(ax_app.0, "AXFocusedWindow")
        .or_else(|| ax_copy_attr(ax_app.0, "AXMainWindow"))?;
    // SAFETY: Verify the returned attribute is actually an AXUIElementRef.
    if unsafe { CFGetTypeID(win.0) != AXUIElementGetTypeID() } {
        return None;
    }
    set_ax_timeout(win.0);

    collect_candidates(win).choose()
}

/// 遍历辅助功能树时找到的候选网址。
#[derive(Default)]
struct Candidates {
    /// 地址栏里的网址
    urlbar: Option<String>,
    /// 工具栏里第一个能解析成网址的文本框
    toolbar: Option<String>,
    /// 网页文档（`AXWebArea`）的网址，按遍历顺序
    pages: Vec<String>,
}

impl Candidates {
    /// 地址栏优先，其次是工具栏里的文本框，最后从网页文档里挑。
    fn choose(self) -> Option<String> {
        self.urlbar
            .or(self.toolbar)
            .or_else(|| pick_page_url(&self.pages))
    }
}

/// 从窗口 `win` 开始广度优先遍历辅助功能树，收集候选网址。
///
/// 找到地址栏就停；走满节点数或时间预算也停。
fn collect_candidates(win: CfRef) -> Candidates {
    let started = Instant::now();
    let mut visited = 0usize;
    let mut queue = VecDeque::new();
    queue.push_back((win, 0usize, false));

    let mut found = Candidates::default();

    while let Some((el, depth, in_toolbar)) = queue.pop_front() {
        if visited >= AX_MAX_NODES || started.elapsed() >= AX_TIME_BUDGET {
            break;
        }
        visited += 1;

        let role = ax_copy_string(el.0, "AXRole").unwrap_or_default();
        if role == "AXWebArea" {
            let url = ax_copy_url_string(el.0, "AXURL").and_then(|raw| normalize_url(&raw));
            let is_browser_doc = url.as_deref().is_some_and(is_main_window_document);
            if !is_browser_doc {
                if let Some(url) = url {
                    found.pages.push(url);
                }
                // Never descend into web page DOM nodes, iframes, or DevTools documents.
                continue;
            }
        }
        if matches!(role.as_str(), "AXMenuBar" | "AXMenu" | "AXSheet") {
            continue;
        }

        if matches!(role.as_str(), "AXComboBox" | "AXTextField") {
            let dom_id = ax_copy_string(el.0, "AXDOMIdentifier");
            if dom_id.as_deref() == Some(URLBAR_ID) {
                if let Some(val) = ax_copy_string(el.0, "AXValue") {
                    if let Some(url) = normalize_url(&val) {
                        found.urlbar = Some(url);
                        break;
                    }
                }
            } else if in_toolbar && found.toolbar.is_none() {
                if let Some(val) = ax_copy_string(el.0, "AXValue") {
                    if let Some(url) = normalize_url(&val) {
                        found.toolbar = Some(url);
                    }
                }
            }
        }

        if depth < AX_MAX_DEPTH {
            let child_in_toolbar = in_toolbar || role == "AXToolbar";
            for child in ax_copy_children(el.0) {
                queue.push_back((child, depth + 1, child_in_toolbar));
            }
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn urlbar_comes_first() {
        let found = Candidates {
            urlbar: Some("https://urlbar.example/".into()),
            toolbar: Some("https://toolbar.example/".into()),
            pages: urls(&["https://page.example/"]),
        };
        assert_eq!(found.choose().as_deref(), Some("https://urlbar.example/"));
    }

    #[test]
    fn toolbar_comes_before_pages() {
        let found = Candidates {
            urlbar: None,
            toolbar: Some("https://toolbar.example/".into()),
            pages: urls(&["https://page.example/"]),
        };
        assert_eq!(found.choose().as_deref(), Some("https://toolbar.example/"));
    }

    /// 只剩网页文档时，跳过 Firefox 自己的界面文档
    #[test]
    fn pages_skip_firefox_ui_documents() {
        let found = Candidates {
            urlbar: None,
            toolbar: None,
            pages: urls(&[
                "chrome://browser/content/browser.xhtml",
                "https://page.example/",
            ]),
        };
        assert_eq!(found.choose().as_deref(), Some("https://page.example/"));
        assert_eq!(Candidates::default().choose(), None);
    }

    /// Manual smoke test (ignored by default and not run in CI): reads the URL from the focused
    /// Firefox/Gecko window using macOS Accessibility.
    /// Run with `cargo test --lib firefox_ax_read_url_smoke -- --ignored --nocapture`.
    #[test]
    #[ignore = "requires a live Firefox window and macOS Accessibility permission"]
    fn firefox_ax_read_url_smoke() {
        use objc2_app_kit::NSWorkspace;
        let (app_name, pid) = objc2::rc::autoreleasepool(|_| {
            let ws = NSWorkspace::sharedWorkspace();
            ws.frontmostApplication()
                .map(|a| {
                    (
                        a.localizedName().map(|s| s.to_string()).unwrap_or_default(),
                        a.processIdentifier().max(0) as u32,
                    )
                })
                .unwrap_or_default()
        });
        assert!(pid > 0, "no foreground app");
        let info = WindowInfo {
            app_name,
            title: String::new(),
            app_path: None,
            pid,
        };
        println!(
            "granted={} foreground={:?} url={:?}",
            crate::permissions::is_accessibility_granted(),
            info,
            read_url(&info)
        );
    }
}
