//! Windows: UI Automation 抠前台窗口 URL。
//!
//! 设计：
//!   1. `GetForegroundWindow()` 拿到当前前台窗口 HWND；它的进程不是焦点读到的那个就不读
//!   2. UI Automation 扫该窗口下所有 Edit / Document 控件
//!   3. 拿每个控件的 value pattern / legacy IAccessible value / name，
//!      第一个能解析成 URL（含 chrome:// 等内部 scheme）就返回
//!   4. 找不到返回 None
//!
//! 不评分、不挑"最像地址栏的那个" —— 我们只用结果做"要不要存截图"的判断，
//! 偶尔误把表单 URL 当地址栏 URL 影响很小（最坏只是少截一张截图，对隐私是
//! 更安全的方向）；而评分门槛会在 Chrome 高版本改 omnibox classname、
//! chrome:// 不带 http(s) 等场景里把真正的地址栏挡掉。
//!
//! 注意 matcher 必须显式 `.depth(50)` —— uiautomation 0.24 的 matcher 默认
//! 只看直接子节点，浏览器地址栏埋在很深的子树里，不开 depth 永远找不到。
//!
//! 性能：UIA 偶尔卡 ~300ms。

use super::browsers::BrowserKind;
use super::url::{normalize_url, pick_best_document_url};
use crate::capture::focus::WindowInfo;

/// 同步阻塞：从前台窗口抠 URL。前台已经换成别的进程时返回 None。
pub(super) fn read_url(window: &WindowInfo) -> Option<String> {
    let expected_pid = window.pid;
    let is_gecko = BrowserKind::from_app_name(&window.app_name) == Some(BrowserKind::Gecko);
    // catch_unwind 防 COM 异常一路把进程带崩
    std::panic::catch_unwind(move || get_url_via_uiautomation(expected_pid, is_gecko))
        .ok()
        .flatten()
}

/// `expected_pid` 为 0 表示焦点没读到 pid，这时不核对。
fn get_url_via_uiautomation(expected_pid: u32, is_gecko: bool) -> Option<String> {
    use uiautomation::types::{ControlType, Handle, TreeScope, UIProperty};
    use uiautomation::variants::Variant;
    use uiautomation::UIAutomation;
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

    // 任何 Edit / Document 控件的 value 第一个能解析成 URL 的就用——见文件头注释里的设计说明。
    fn try_extract(elem: &uiautomation::UIElement) -> Option<String> {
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

    let scan_control_type =
        |control_type: ControlType, depth: u32, timeout: u64| -> Option<String> {
            let elements = automation
                .create_matcher()
                .from(window_element.clone())
                .control_type(control_type)
                .timeout(timeout)
                .depth(depth)
                .find_all()
                .ok()?;
            for el in elements {
                if let Some(url) = try_extract(&el) {
                    return Some(url);
                }
            }
            None
        };

    let scan_documents = || -> Option<String> {
        let docs = automation
            .create_matcher()
            .from(window_element.clone())
            .control_type(ControlType::Document)
            .timeout(2000)
            .depth(50)
            .find_all()
            .ok()?;
        let candidates: Vec<String> = docs.iter().filter_map(try_extract).collect();
        pick_best_document_url(&candidates)
    };

    if is_gecko {
        // 1. Fast native COM lookup for Firefox / Gecko's address bar (`urlbar-input`), which may
        //    be exposed as ComboBox (modern Firefox) or Edit (older Firefox / ESR / forks).
        if let Ok(cond) = automation.create_property_condition(
            UIProperty::AutomationId,
            Variant::from("urlbar-input"),
            None,
        ) {
            if let Ok(urlbar) = window_element.find_first(TreeScope::Descendants, &cond) {
                if let Some(url) = try_extract(&urlbar) {
                    return Some(url);
                }
            }
        }
        // 2. Shallow ComboBox fallback for Gecko forks that rename `urlbar-input`.
        if let Some(url) = scan_control_type(ControlType::ComboBox, 15, 1500) {
            return Some(url);
        }
        // 3. Document fallback (skipping chrome://browser shell docs) for empty new-tab bars,
        //    fullscreen/compact modes, or while the user is typing search text.
        if let Some(url) = scan_documents() {
            return Some(url);
        }
        // 4. Edit fallback for older Gecko versions.
        return scan_control_type(ControlType::Edit, 50, 2000);
    }

    // 先扫 Edit（地址栏几乎都是 Edit）
    if let Some(url) = scan_control_type(ControlType::Edit, 50, 2000) {
        return Some(url);
    }
    // 再扫 Document 兜底（少数浏览器版本把 URL 放在 Document 上）
    scan_documents()
}
