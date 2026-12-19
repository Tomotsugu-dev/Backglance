//! macOS 平台通过 AppleScript（`/usr/bin/osascript`）读取 Safari 与 Chromium 系浏览器的当前 URL。
//!
//! 脚本直接内嵌为字符串，避免外部 `.applescript` 资源在开发与发布包中的路径差异。
//!
//! 权限与性能约束：
//! - 首次调用会触发 macOS「自动化（Automation）」授权弹窗，说明文案取自 `Info.plist` 中的
//!   `NSAppleEventsUsageDescription`；用户拒绝或撤销授权时 `osascript` 非零退出，模块返回 `None`。
//! - 每次调用都会启动子进程并解析脚本，通常阻塞 50–150ms，调用方应在后台线程执行。

use std::process::Command;

use super::super::url::normalize_url;

const OSASCRIPT: &str = "/usr/bin/osascript";

/// 构造读取 Safari（含 Safari Technology Preview）当前文档 URL 的 AppleScript。
pub(super) fn safari_script(app_name: &str) -> String {
    let target = if app_name.to_lowercase().contains("technology preview") {
        "Safari Technology Preview"
    } else {
        "Safari"
    };
    format!(r#"tell application "{target}" to get URL of front document"#)
}

/// 构造读取 Chromium 系浏览器当前活动标签页 URL 的 AppleScript。
pub(super) fn chromium_script(app_name: &str) -> String {
    // macOS 上窗口应用名通常直接对应 .app 显示名（如 "Google Chrome"、"Brave Browser"）
    format!(
        r#"tell application "{}" to get URL of active tab of front window"#,
        escape_applescript(app_name)
    )
}

/// 同步执行 AppleScript 并将标准输出规范化为 URL。
///
/// 进程启动失败、非零退出（未授权、无活动窗口等）或输出无法解析为有效 URL 时返回 `None`。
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

/// 转义 AppleScript 字符串字面量中的反斜杠与双引号。
fn escape_applescript(s: &str) -> String {
    // 防御性转义，避免异常应用名破坏脚本语法或造成 AppleScript 注入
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
