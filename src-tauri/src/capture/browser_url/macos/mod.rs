//! macOS: 通过 AppleScript 抠浏览器地址栏 URL。
//!
//! 设计：
//!   1. 由 `app_name` 决定走哪条 AppleScript（Chromium 系 vs Safari）
//!   2. 内嵌脚本字符串调 `/usr/bin/osascript -e <script>` —— 不走外部 .applescript
//!      文件，免去打包资源 / dev-vs-release 路径分歧
//!   3. 解析 stdout，复用路由层 `normalize_url`
//!   4. osascript 失败（未授权 / 浏览器没开 / 无前窗）→ None
//!
//! Chromium 系（Chrome / Edge / Brave / Vivaldi / Opera / Arc / Chromium）：
//!   `tell application "<APP>" to get URL of active tab of front window`
//!
//! Safari：
//!   `tell application "Safari" to get URL of front document`
//!
//! Firefox 系（Firefox / Developer Edition / Nightly / ESR / Zen / LibreWolf / Waterfox /
//! Floorp / Tor Browser）：不暴露 AppleScript URL 接口，改由 [`accessibility::read_url_via_ax`]
//! 走 macOS Accessibility API（`AXUIElement`，需「辅助功能」权限）读取。
//!
//! 权限：第一次调会触发"自动化"权限弹框（System Settings → Privacy & Security
//! → Automation），文案来自 Info.plist 的 `NSAppleEventsUsageDescription`。
//! 用户拒绝 / 撤销 → osascript 非零退出 → 我们返回 None，与未实现时一致。
//!
//! 性能：osascript 启动 ~50–150ms（fork 子进程 + 解析 AS）。[`super::read_url`] 的调用方把它
//! 放到后台线程；浏览器在前台时，每个 tick 调一次。

use std::process::Command;

use super::browsers::is_gecko_browser;
use super::url::normalize_url;
use crate::capture::focus::WindowInfo;

mod accessibility;

const OSASCRIPT: &str = "/usr/bin/osascript";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserKind {
    Safari,
    Chromium,
    Gecko,
}

fn classify_browser(app_name: &str) -> Option<BrowserKind> {
    let lower = app_name.to_lowercase();
    if lower.contains("safari") {
        Some(BrowserKind::Safari)
    } else if is_chromium_macos(&lower) {
        Some(BrowserKind::Chromium)
    } else if is_gecko_browser(app_name) {
        Some(BrowserKind::Gecko)
    } else {
        None
    }
}

/// 同步阻塞：按窗口的应用名选脚本，调 osascript 拿 URL；Firefox / Gecko 改走 Accessibility。
pub(super) fn read_url(window: &WindowInfo) -> Option<String> {
    match classify_browser(&window.app_name)? {
        BrowserKind::Gecko => accessibility::read_url_via_ax(window),
        BrowserKind::Safari | BrowserKind::Chromium => {
            let script = build_script(&window.app_name)?;
            let output = Command::new(OSASCRIPT)
                .arg("-e")
                .arg(&script)
                .output()
                .ok()?;

            if !output.status.success() {
                return None;
            }

            let raw = String::from_utf8_lossy(&output.stdout);
            normalize_url(raw.trim())
        }
    }
}

/// 根据 app_name 生成对应的 AppleScript。不支持的浏览器返回 None。
fn build_script(app_name: &str) -> Option<String> {
    let lower = app_name.to_lowercase();

    match classify_browser(app_name)? {
        // Safari（含 Safari Technology Preview）
        BrowserKind::Safari => {
            let target = if lower.contains("technology preview") {
                "Safari Technology Preview"
            } else {
                "Safari"
            };
            Some(format!(
                r#"tell application "{target}" to get URL of front document"#
            ))
        }
        // Chromium 系：直接拿 app_name 当 AppleScript 目标 app
        // （macOS 上 app_name 通常就是 .app 显示名，比如 "Google Chrome" / "Brave Browser"）
        BrowserKind::Chromium => Some(format!(
            r#"tell application "{}" to get URL of active tab of front window"#,
            escape_applescript(app_name)
        )),
        // Firefox 系不走 AppleScript
        BrowserKind::Gecko => None,
    }
}

fn is_chromium_macos(lower: &str) -> bool {
    // 短词（edge/opera/arc）按独立词匹配，同 is_browser_app 的理由：
    // 对误判的 app 发 AppleScript 会触发自动化授权弹窗 + 每 tick 白跑 osascript
    lower.contains("chrome")
        || lower.contains("chromium")
        || lower.contains("brave")
        || lower.contains("vivaldi")
        || ["edge", "opera", "arc"]
            .iter()
            .any(|w| super::browsers::name_has_word(lower, w))
}

/// AppleScript 字面量转义：反斜杠和双引号。
/// app_name 由 xcap 提供，正常情况不含这些字符；防御性转义防 AS 注入。
fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_脚本() {
        let s = build_script("Google Chrome").unwrap();
        assert!(s.contains(r#"tell application "Google Chrome""#));
        assert!(s.contains("active tab of front window"));
    }

    #[test]
    fn edge_脚本() {
        let s = build_script("Microsoft Edge").unwrap();
        assert!(s.contains(r#"tell application "Microsoft Edge""#));
    }

    #[test]
    fn brave_脚本() {
        let s = build_script("Brave Browser").unwrap();
        assert!(s.contains(r#"tell application "Brave Browser""#));
    }

    #[test]
    fn safari_脚本() {
        let s = build_script("Safari").unwrap();
        assert!(s.contains(r#"tell application "Safari""#));
        assert!(s.contains("front document"));
    }

    #[test]
    fn safari_tp_脚本() {
        let s = build_script("Safari Technology Preview").unwrap();
        assert!(s.contains(r#"tell application "Safari Technology Preview""#));
    }

    #[test]
    fn gecko_routes_to_ax_and_has_no_applescript() {
        for name in [
            "Firefox",
            "Firefox Developer Edition",
            "LibreWolf",
            "Zen",
            "Zen Browser",
            "Waterfox",
            "Floorp",
            "Tor Browser",
        ] {
            assert_eq!(classify_browser(name), Some(BrowserKind::Gecko), "{name}");
            assert!(
                build_script(name).is_none(),
                "{name} must not use AppleScript"
            );
        }
    }

    #[test]
    fn 转义引号() {
        assert_eq!(escape_applescript(r#"a"b"#), r#"a\"b"#);
        assert_eq!(escape_applescript(r"a\b"), r"a\\b");
    }

    #[test]
    fn 非浏览器返回_none() {
        assert_eq!(classify_browser("Slack"), None);
        assert_eq!(classify_browser("Code"), None);
        assert!(build_script("Slack").is_none());
        assert!(build_script("Code").is_none());
    }
}
