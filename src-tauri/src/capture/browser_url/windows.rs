//! Windows URL reader using UI Automation to inspect the foreground browser window.
//!
//! Lookup strategies differ by browser engine:
//! - Chromium ([`read_chromium`]): scans `Edit` then `Document` controls and returns the first
//!   normalizable URL. Avoids brittle class-name or heuristic scoring so browser updates and
//!   internal pages (`chrome://`) still match.
//! - Firefox / Gecko ([`read_gecko`])：先按 `AutomationId` 找地址栏；地址栏里不是网址时，
//!   从当前标签页的文档里挑。
//!
//! UIA queries can occasionally block for several hundred milliseconds; callers must run them on
//! a background thread.

use uiautomation::types::{ControlType, Handle, TreeScope, UIProperty};
use uiautomation::variants::Variant;
use uiautomation::{UIAutomation, UIElement};

use super::browsers::BrowserKind;
use super::gecko::{pick_page_url, URLBAR_ID};
use super::url::normalize_url;
use crate::capture::focus::WindowInfo;

/// Reads the current URL from the foreground browser window synchronously.
///
/// Returns `None` if foreground focus moved to a different process or extraction fails.
pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    let expected_pid = window.pid;
    // Catch any panic originating from UIA / COM so it cannot bring down the main process.
    std::panic::catch_unwind(move || {
        let (automation, window_element) = foreground_window(expected_pid)?;
        match kind {
            BrowserKind::Chromium => read_chromium(&automation, &window_element),
            BrowserKind::Gecko => read_gecko(&automation, &window_element),
            // Safari is not available on Windows.
            BrowserKind::Safari => None,
        }
    })
    .ok()
    .flatten()
}

/// Returns a UI Automation session and root element for the current foreground window.
///
/// Returns `None` if `expected_pid` is non-zero and does not match the foreground window's PID.
/// An `expected_pid` of `0` indicates focus capture did not obtain a PID and skips the check.
fn foreground_window(expected_pid: u32) -> Option<(UIAutomation, UIElement)> {
    use winapi::um::winuser::{GetForegroundWindow, GetWindowThreadProcessId};

    // SAFETY: Win32 `GetForegroundWindow` has no preconditions and returns null if none exists.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    // Focus may have changed between focus capture and URL lookup; verify the PID so text from
    // another application is never recorded as this browser's URL.
    let mut pid: u32 = 0;
    // SAFETY: `hwnd` was checked non-null above and `&mut pid` points to a valid local variable.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if expected_pid != 0 && pid != 0 && pid != expected_pid {
        return None;
    }
    let hwnd_raw = hwnd as isize;

    let automation = UIAutomation::new().ok()?;
    let window_element = automation
        .element_from_handle(Handle::from(hwnd_raw))
        .ok()?;
    Some((automation, window_element))
}

/// Reads a Chromium browser's URL by scanning `Edit` controls first, falling back to `Document`.
fn read_chromium(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    // The omnibox is normally exposed as an Edit control; a few builds/modes expose the URL only on Document.
    first_url(automation, window, ControlType::Edit, 50, 2000)
        .or_else(|| first_url(automation, window, ControlType::Document, 50, 2000))
}

/// 读 Firefox 系浏览器的网址：地址栏里是网址就用它，否则从当前标签页的文档里挑。
fn read_gecko(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    // 1. Direct native COM lookup by `AutomationId` (`urlbar-input`), covering both modern
    //    ComboBox and legacy/fork Edit address bars.
    if let Ok(cond) = automation.create_property_condition(
        UIProperty::AutomationId,
        Variant::from(URLBAR_ID),
        None,
    ) {
        if let Ok(urlbar) = window.find_first(TreeScope::Descendants, &cond) {
            if let Some(url) = try_extract(&urlbar) {
                return Some(url);
            }
        }
    }
    // 2. 地址栏是空的（新标签页）、是搜索词或者没找到时，读当前标签页的文档。
    //    页面里的下拉框、输入框不读：它们的值可能像网址，却不是当前的网址。
    pick_page_url(&current_tab_documents(automation, window))
}

/// 当前标签页的文档网址，按 UIA 返回的顺序。
///
/// 后台标签页和预加载的新标签页也是文档，它们的 `IsOffscreen` 是 true，这里排除掉。
fn current_tab_documents(automation: &UIAutomation, window: &UIElement) -> Vec<String> {
    let condition = automation
        .create_property_condition(
            UIProperty::ControlType,
            Variant::from(ControlType::Document as i32),
            None,
        )
        .and_then(|is_document| {
            let on_screen = automation.create_property_condition(
                UIProperty::IsOffscreen,
                Variant::from(false),
                None,
            )?;
            automation.create_and_condition(is_document, on_screen)
        });
    let Ok(condition) = condition else {
        return Vec::new();
    };
    window
        .find_all(TreeScope::Descendants, &condition)
        .unwrap_or_default()
        .iter()
        .filter_map(try_extract)
        .collect()
}

/// Searches `window` for `control_type` elements and returns the first normalizable URL.
fn first_url(
    automation: &UIAutomation,
    window: &UIElement,
    control_type: ControlType,
    depth: u32,
    timeout: u64,
) -> Option<String> {
    find(automation, window, control_type, depth, timeout)
        .iter()
        .find_map(try_extract)
}

/// Enumerates UIA elements of `control_type` under `window` up to `depth` and `timeout`,
/// returning an empty `Vec` on failure.
fn find(
    automation: &UIAutomation,
    window: &UIElement,
    control_type: ControlType,
    depth: u32,
    timeout: u64,
) -> Vec<UIElement> {
    // In `uiautomation` 0.24 the matcher inspects only direct children by default; `depth` must be
    // set explicitly to reach deeply nested browser toolbar/document controls.
    automation
        .create_matcher()
        .from(window.clone())
        .control_type(control_type)
        .timeout(timeout)
        .depth(depth)
        .find_all()
        .unwrap_or_default()
}

/// Extracts and normalizes a URL from a UIA element, trying `Value`, `LegacyIAccessible`, and `Name`.
fn try_extract(elem: &UIElement) -> Option<String> {
    use uiautomation::patterns::{UILegacyIAccessiblePattern, UIValuePattern};
    if let Ok(p) = elem.get_pattern::<UIValuePattern>() {
        if let Ok(v) = p.get_value() {
            if let Some(u) = normalize_url(&v) {
                return Some(u);
            }
        }
    }
    if let Ok(p) = elem.get_pattern::<UILegacyIAccessiblePattern>() {
        if let Ok(v) = p.get_value() {
            if let Some(u) = normalize_url(&v) {
                return Some(u);
            }
        }
    }
    if let Ok(name) = elem.get_name() {
        if let Some(u) = normalize_url(&name) {
            return Some(u);
        }
    }
    None
}
