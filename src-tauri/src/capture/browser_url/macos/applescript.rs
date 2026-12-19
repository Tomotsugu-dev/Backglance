//! Safari 和 Chromium 系：通过 AppleScript 抠浏览器地址栏 URL。
//!
//! 设计：
//!   1. 内嵌脚本字符串调 `/usr/bin/osascript -e <script>` —— 不走外部 .applescript
//!      文件，免去打包资源 / dev-vs-release 路径分歧
//!   2. 解析 stdout，复用路由层 `normalize_url`
//!   3. osascript 失败（未授权 / 浏览器没开 / 无前窗）→ None
//!
//! Chromium 系（Chrome / Edge / Brave / Vivaldi / Opera / Arc / Chromium）：
//!   `tell application "<APP>" to get URL of active tab of front window`
//!
//! Safari：
//!   `tell application "Safari" to get URL of front document`
//!
//! 权限：第一次调会触发"自动化"权限弹框（System Settings → Privacy & Security
//! → Automation），文案来自 Info.plist 的 `NSAppleEventsUsageDescription`。
//! 用户拒绝 / 撤销 → osascript 非零退出 → 我们返回 None，与未实现时一致。
//!
//! 性能：osascript 启动 ~50–150ms（fork 子进程 + 解析 AS）。[`super::super::read_url`] 的调用方
//! 把它放到后台线程；浏览器在前台时，每个 tick 调一次。

use std::process::Command;

use super::super::url::normalize_url;

const OSASCRIPT: &str = "/usr/bin/osascript";

/// 返回向 Safari 要当前网址的命令，Safari Technology Preview 也一样。
pub(super) fn safari_script(app_name: &str) -> String {
    let target = if app_name.to_lowercase().contains("technology preview") {
        "Safari Technology Preview"
    } else {
        "Safari"
    };
    format!(r#"tell application "{target}" to get URL of front document"#)
}

/// 返回向 Chromium 系浏览器要当前网址的命令。
pub(super) fn chromium_script(app_name: &str) -> String {
    // 直接拿 app_name 当 AppleScript 目标 app
    // （macOS 上 app_name 通常就是 .app 显示名，比如 "Google Chrome" / "Brave Browser"）
    format!(
        r#"tell application "{}" to get URL of active tab of front window"#,
        escape_applescript(app_name)
    )
}

/// 同步阻塞：用 osascript 执行 `script`，把输出整理成网址。执行失败时返回 None。
pub(super) fn run(script: &str) -> Option<String> {
    let output = Command::new(OSASCRIPT)
        .arg("-e")
        .arg(script)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    normalize_url(raw.trim())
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
        let s = chromium_script("Google Chrome");
        assert!(s.contains(r#"tell application "Google Chrome""#));
        assert!(s.contains("active tab of front window"));
    }

    #[test]
    fn edge_脚本() {
        let s = chromium_script("Microsoft Edge");
        assert!(s.contains(r#"tell application "Microsoft Edge""#));
    }

    #[test]
    fn brave_脚本() {
        let s = chromium_script("Brave Browser");
        assert!(s.contains(r#"tell application "Brave Browser""#));
    }

    #[test]
    fn safari_脚本() {
        let s = safari_script("Safari");
        assert!(s.contains(r#"tell application "Safari""#));
        assert!(s.contains("front document"));
    }

    #[test]
    fn safari_tp_脚本() {
        let s = safari_script("Safari Technology Preview");
        assert!(s.contains(r#"tell application "Safari Technology Preview""#));
    }

    #[test]
    fn 转义引号() {
        assert_eq!(escape_applescript(r#"a"b"#), r#"a\"b"#);
        assert_eq!(escape_applescript(r"a\b"), r"a\\b");
    }
}
