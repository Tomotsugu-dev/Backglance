//! Windows: UI Automation 抠前台窗口 URL。
//!
//! 设计：
//!   1. `GetForegroundWindow()` 拿到当前前台窗口 HWND；它的进程不是焦点读到的那个就不读
//!   2. Chromium 系（[`read_chromium`]）：UI Automation 扫该窗口下所有 Edit / Document 控件，
//!      拿每个控件的 value pattern / legacy IAccessible value / name，
//!      第一个能解析成 URL（含 chrome:// 等内部 scheme）就返回
//!   3. Firefox 系（[`read_gecko`]）：先按地址栏 id 找，再依次找 ComboBox、Document、Edit；
//!      Document 要跳过 Firefox 自己的界面文档
//!   4. 找不到返回 None
//!
//! Chromium 系不评分、不挑"最像地址栏的那个" —— 我们只用结果做"要不要存截图"的判断，
//! 偶尔误把表单 URL 当地址栏 URL 影响很小（最坏只是少截一张截图，对隐私是
//! 更安全的方向）；而评分门槛会在 Chrome 高版本改 omnibox classname、
//! chrome:// 不带 http(s) 等场景里把真正的地址栏挡掉。
//!
//! 注意 matcher 必须显式 `.depth(...)` —— uiautomation 0.24 的 matcher 默认
//! 只看直接子节点，浏览器地址栏埋在很深的子树里，不开 depth 永远找不到。
//!
//! 性能：UIA 偶尔卡 ~300ms。

use uiautomation::types::{ControlType, Handle, TreeScope, UIProperty};
use uiautomation::variants::Variant;
use uiautomation::{UIAutomation, UIElement};

use super::browsers::BrowserKind;
use super::gecko::{pick_page_url, URLBAR_ID};
use super::url::normalize_url;
use crate::capture::focus::WindowInfo;

/// 同步阻塞：从前台窗口抠 URL。前台已经换成别的进程时返回 None。
pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    let expected_pid = window.pid;
    // catch_unwind 防 COM 异常一路把进程带崩
    std::panic::catch_unwind(move || {
        let (automation, window_element) = foreground_window(expected_pid)?;
        match kind {
            BrowserKind::Chromium => read_chromium(&automation, &window_element),
            BrowserKind::Gecko => read_gecko(&automation, &window_element),
            // Windows 上没有 Safari
            BrowserKind::Safari => None,
        }
    })
    .ok()
    .flatten()
}

/// 前台窗口还属于 `expected_pid` 的进程时，返回 UI Automation 和这个窗口的元素。
///
/// `expected_pid` 为 0 表示焦点没读到 pid，这时不核对。
fn foreground_window(expected_pid: u32) -> Option<(UIAutomation, UIElement)> {
    use winapi::um::winuser::{GetForegroundWindow, GetWindowThreadProcessId};

    // SAFETY: 不收参数，只返回当前前台窗口的句柄，没有前台窗口时返回空指针
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    // 读焦点和读网址之间用户可能已经切走。前台换了进程就不读，免得把别的窗口里的文字
    // 记成这个浏览器的网址
    let mut pid: u32 = 0;
    // SAFETY: hwnd 是上面刚拿到的非空句柄，&mut pid 指向本地变量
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

/// Chromium 系：先找 Edit（地址栏几乎都是 Edit），再找 Document 兜底（少数浏览器版本把 URL
/// 放在 Document 上），都取第一个能解析成网址的值。
fn read_chromium(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    first_url(automation, window, ControlType::Edit, 50, 2000)
        .or_else(|| first_url(automation, window, ControlType::Document, 50, 2000))
}

/// Firefox 系：地址栏、ComboBox、Document、Edit 依次找，找到就返回。
fn read_gecko(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    // 1. Fast native COM lookup for Firefox / Gecko's address bar (`urlbar-input`), which may
    //    be exposed as ComboBox (modern Firefox) or Edit (older Firefox / ESR / forks).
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
    // 2. Shallow ComboBox fallback for Gecko forks that rename `urlbar-input`.
    if let Some(url) = first_url(automation, window, ControlType::ComboBox, 15, 1500) {
        return Some(url);
    }
    // 3. Document fallback (skipping chrome://browser shell docs) for empty new-tab bars,
    //    fullscreen/compact modes, or while the user is typing search text.
    let documents = all_urls(automation, window, ControlType::Document, 50, 2000);
    if let Some(url) = pick_page_url(&documents) {
        return Some(url);
    }
    // 4. Edit fallback for older Gecko versions.
    first_url(automation, window, ControlType::Edit, 50, 2000)
}

/// 在 `window` 下找 `control_type` 类型的元素，返回第一个能解析成网址的值。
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

/// 在 `window` 下找 `control_type` 类型的元素，按找到的顺序返回所有能解析成网址的值。
fn all_urls(
    automation: &UIAutomation,
    window: &UIElement,
    control_type: ControlType,
    depth: u32,
    timeout: u64,
) -> Vec<String> {
    find(automation, window, control_type, depth, timeout)
        .iter()
        .filter_map(try_extract)
        .collect()
}

fn find(
    automation: &UIAutomation,
    window: &UIElement,
    control_type: ControlType,
    depth: u32,
    timeout: u64,
) -> Vec<UIElement> {
    automation
        .create_matcher()
        .from(window.clone())
        .control_type(control_type)
        .timeout(timeout)
        .depth(depth)
        .find_all()
        .unwrap_or_default()
}

/// 依次读元素的 value pattern、legacy IAccessible value、name，返回第一个能解析成网址的。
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
