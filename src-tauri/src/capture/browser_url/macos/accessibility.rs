//! macOS Accessibility (`AXUIElement`) URL reader for Firefox and Gecko-based browsers.
//!
//! Firefox does not expose an AppleScript scripting dictionary for tabs. Instead, querying
//! `AXRole` on its `AXUIElement` application wakes Gecko's accessibility tree (without setting
//! `AXEnhancedUserInterface`, avoiding window manager side effects from Bug 1664992), and a
//! bounded BFS over the focused window collects the `AXURL` of the `AXWebArea` documents.

use std::collections::VecDeque;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFArray, CFGetTypeID, CFRetained, CFString, CFType, CFTypeID, CFURL};

use super::super::gecko::pick_page_url;
use super::super::url::normalize_url;
use crate::capture::focus::WindowInfo;

const AX_ERROR_SUCCESS: i32 = 0;
const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.5;
const AX_MAX_DEPTH: usize = 14;
const AX_MAX_NODES: usize = 500;
const AX_TIME_BUDGET: Duration = Duration::from_millis(250);

// `AXUIElement` values are CoreFoundation objects; we treat them uniformly as `CFType`
// and validate them at runtime via `is_ax_element`.
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> Option<NonNull<CFType>>;
    fn AXUIElementCopyAttributeValue(
        element: &CFType,
        attribute: &CFString,
        value: &mut *const CFType,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: &CFType, timeout_in_seconds: f32) -> i32;
    fn AXUIElementGetTypeID() -> CFTypeID;
}

/// Returns `true` if `value` is an `AXUIElement`.
fn is_ax_element(value: &CFType) -> bool {
    // SAFETY: Takes no arguments and returns the constant CoreFoundation type ID for AXUIElement.
    CFGetTypeID(Some(value)) == unsafe { AXUIElementGetTypeID() }
}

/// Reads attribute `attr` from `el`, returning `None` if unavailable.
fn ax_copy_attr(el: &CFType, attr: &str) -> Option<CFRetained<CFType>> {
    let key = CFString::from_str(attr);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `el` is an AXUIElement and `key` is a CFString. On success `value` holds a
    // reference that the caller owns (the Copy rule), which `CFRetained` releases on drop.
    let err = unsafe { AXUIElementCopyAttributeValue(el, &key, &mut value) };
    if err != AX_ERROR_SUCCESS {
        return None;
    }
    let value = NonNull::new(value.cast_mut())?;
    // SAFETY: See above.
    Some(unsafe { CFRetained::from_raw(value) })
}

fn ax_copy_string(el: &CFType, attr: &str) -> Option<String> {
    let value = ax_copy_attr(el, attr)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn ax_copy_url_string(el: &CFType, attr: &str) -> Option<String> {
    let value = ax_copy_attr(el, attr)?;
    if let Some(url) = value.downcast_ref::<CFURL>() {
        return Some(url.string().to_string());
    }
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn set_ax_timeout(el: &CFType) {
    // SAFETY: `el` is an AXUIElement. Apple's messaging timeout applies per element unless
    // configured system-wide, so we apply it to the app, window, and each child.
    unsafe {
        let _ = AXUIElementSetMessagingTimeout(el, AX_MESSAGING_TIMEOUT_SECS);
    }
}

fn ax_copy_children(el: &CFType) -> Vec<CFRetained<CFType>> {
    let Some(children) = ax_copy_attr(el, "AXChildren") else {
        return Vec::new();
    };
    let Some(children) = children.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    // SAFETY: Every item of a CFArray is a CoreFoundation object.
    let children: &CFArray<CFType> = unsafe { children.cast_unchecked() };
    let mut out = Vec::with_capacity(children.len());
    for child in children.iter() {
        if is_ax_element(&child) {
            set_ax_timeout(&child);
            out.push(child);
        }
    }
    out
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
/// Triggers a one-time Accessibility permission alert and returns `None` when permission is
/// missing. Also returns `None` when the foreground process changed or no URL is found within the
/// traversal budget.
pub(super) fn read_url(window: &WindowInfo) -> Option<String> {
    if !crate::permissions::is_accessibility_granted() {
        crate::permissions::request_accessibility_once(&window.app_name);
        return None;
    }
    if window.pid == 0 || window.pid > i32::MAX as u32 {
        return None;
    }
    if !frontmost_matches_pid(window.pid) {
        return None;
    }

    // SAFETY: `AXUIElementCreateApplication` takes a pid and returns an AXUIElement that the
    // caller owns, or null.
    let ax_app = unsafe { AXUIElementCreateApplication(window.pid as i32) }?;
    // SAFETY: See above.
    let ax_app = unsafe { CFRetained::from_raw(ax_app) };
    set_ax_timeout(&ax_app);

    // Querying `AXRole` on the application triggers Gecko's lazy accessibility initialization
    // (`GeckoNSApplication::accessibilityRole`) without setting `AXEnhancedUserInterface`.
    let _ = ax_copy_attr(&ax_app, "AXRole");

    let win = ax_copy_attr(&ax_app, "AXFocusedWindow")
        .or_else(|| ax_copy_attr(&ax_app, "AXMainWindow"))?;
    if !is_ax_element(&win) {
        return None;
    }
    set_ax_timeout(&win);

    pick_page_url(&page_urls(win))
}

/// Returns the URLs of the `AXWebArea` documents in `win`, in BFS order.
///
/// Stops when the node or time budget is exhausted.
fn page_urls(win: CFRetained<CFType>) -> Vec<String> {
    let started = Instant::now();
    let mut visited = 0usize;
    let mut queue = VecDeque::new();
    queue.push_back((win, 0usize));

    let mut pages = Vec::new();

    while let Some((el, depth)) = queue.pop_front() {
        if visited >= AX_MAX_NODES || started.elapsed() >= AX_TIME_BUDGET {
            break;
        }
        visited += 1;

        let role = ax_copy_string(&el, "AXRole").unwrap_or_default();
        if role == "AXWebArea" {
            if let Some(url) = ax_copy_url_string(&el, "AXURL").and_then(|raw| normalize_url(&raw))
            {
                pages.push(url);
            }
            // Never descend into web page DOM nodes, iframes, or DevTools documents.
            continue;
        }
        // These hold no documents. The tab strip (`AXTabGroup`) alone has a few nodes per open
        // tab, and with hundreds of tabs it would use up the node budget before the page is reached.
        if matches!(
            role.as_str(),
            "AXMenuBar" | "AXMenu" | "AXSheet" | "AXToolbar" | "AXTabGroup"
        ) {
            continue;
        }

        if depth < AX_MAX_DEPTH {
            for child in ax_copy_children(&el) {
                queue.push_back((child, depth + 1));
            }
        }
    }

    pages
}

#[cfg(test)]
mod tests {
    use super::*;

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
