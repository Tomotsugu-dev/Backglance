//! Windows 平台通过 UI Automation 读取前台浏览器窗口的当前 URL。
//!
//! 按浏览器内核采用不同查找策略：
//! - Chromium 系（[`read_chromium`]）：扫描 `Edit` 与 `Document` 控件，返回首个可规范化的 URL。
//!   不依赖控件类名或启发式评分，避免浏览器升级改动地址栏类名或访问 `chrome://` 等内部页时漏读。
//! - Firefox / Gecko 系（[`read_gecko`]）：优先按 `AutomationId` 定位地址栏，再依次回退到
//!   `ComboBox`、`Document`（过滤界面外壳文档）与 `Edit`。
//!
//! UIA 调用偶尔会阻塞数百毫秒，调用方应在后台线程执行。

use uiautomation::types::{ControlType, Handle, TreeScope, UIProperty};
use uiautomation::variants::Variant;
use uiautomation::{UIAutomation, UIElement};

use super::browsers::BrowserKind;
use super::gecko::{pick_page_url, URLBAR_ID};
use super::url::normalize_url;
use crate::capture::focus::WindowInfo;

/// 同步读取前台浏览器窗口的当前 URL；若前台窗口已切换为其他进程或读取失败，返回 `None`。
pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    let expected_pid = window.pid;
    // 捕获 UIA / COM 可能触发的 panic，避免拖垮主进程
    std::panic::catch_unwind(move || {
        let (automation, window_element) = foreground_window(expected_pid)?;
        match kind {
            BrowserKind::Chromium => read_chromium(&automation, &window_element),
            BrowserKind::Gecko => read_gecko(&automation, &window_element),
            // Windows 平台无 Safari
            BrowserKind::Safari => None,
        }
    })
    .ok()
    .flatten()
}

/// 获取当前前台窗口的 UI Automation 实例与根元素。
///
/// 若 `expected_pid` 非 0 且与当前前台窗口所属进程不一致，返回 `None`；
/// `expected_pid == 0` 表示焦点采集未获取到 PID，此时跳过进程校验。
fn foreground_window(expected_pid: u32) -> Option<(UIAutomation, UIElement)> {
    use winapi::um::winuser::{GetForegroundWindow, GetWindowThreadProcessId};

    // SAFETY: Win32 `GetForegroundWindow` 无前置条件，无前台窗口时返回空指针。
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    // 焦点采集与 URL 读取之间前台可能已切换；校验 PID 避免把其他窗口文本误记为当前浏览器的 URL
    let mut pid: u32 = 0;
    // SAFETY: `hwnd` 已判非空，`&mut pid` 指向有效可写栈变量。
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

/// 读取 Chromium 系浏览器的 URL：优先扫描 `Edit` 控件，未命中时回退至 `Document`。
fn read_chromium(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    // 地址栏通常暴露为 Edit，少数版本/模式下仅在 Document 上暴露当前页面 URL
    first_url(automation, window, ControlType::Edit, 50, 2000)
        .or_else(|| first_url(automation, window, ControlType::Document, 50, 2000))
}

/// 读取 Firefox / Gecko 系浏览器的 URL，按定位精度依次回退至兜底控件。
fn read_gecko(automation: &UIAutomation, window: &UIElement) -> Option<String> {
    // 1. 直接按原生 AutomationId (`urlbar-input`) 定位地址栏，兼容新版 ComboBox 与旧版/分支 Edit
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
    // 2. 浅层 ComboBox 回退，兼容修改了 `urlbar-input` ID 的 Gecko 分支
    if let Some(url) = first_url(automation, window, ControlType::ComboBox, 15, 1500) {
        return Some(url);
    }
    // 3. Document 回退（过滤 chrome://browser 等界面外壳文档），覆盖新标签页、全屏/紧凑模式或正在输入搜索词的场景
    let documents = all_urls(automation, window, ControlType::Document, 50, 2000);
    if let Some(url) = pick_page_url(&documents) {
        return Some(url);
    }
    // 4. Edit 回退，兼容更早期的 Gecko 版本
    first_url(automation, window, ControlType::Edit, 50, 2000)
}

/// 在 `window` 子树中查找指定控件类型，返回首个可规范化为 URL 的值。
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

/// 在 `window` 子树中查找指定控件类型，按遍历顺序返回所有可规范化为 URL 的值。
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

/// 在 `window` 子树中按控件类型、最大深度与超时时间枚举 UIA 元素，失败时返回空列表。
fn find(
    automation: &UIAutomation,
    window: &UIElement,
    control_type: ControlType,
    depth: u32,
    timeout: u64,
) -> Vec<UIElement> {
    // uiautomation 0.24 的 matcher 默认仅查直接子节点，必须显式设置 depth 才能深入浏览器控件子树
    automation
        .create_matcher()
        .from(window.clone())
        .control_type(control_type)
        .timeout(timeout)
        .depth(depth)
        .find_all()
        .unwrap_or_default()
}

/// 从单个 UIA 元素提取可规范化为 URL 的字符串，依次尝试 `Value`、`LegacyIAccessible` 与 `Name`。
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
