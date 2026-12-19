//! macOS URL reader for Safari and Chromium-based browsers via AppleScript (`/usr/bin/osascript`).
//!
//! Scripts are embedded inline to avoid dev-vs-release bundle resource path differences.
//!
//! Permissions and performance:
//! - The first call triggers macOS's Automation permission prompt (`NSAppleEventsUsageDescription`
//!   in `Info.plist`). If denied or revoked, `osascript` exits non-zero and this module returns `None`.
//! - Each call spawns a subprocess and typically blocks for 50–150 ms; callers must run it on a
//!   background thread.

use std::process::Command;

use super::super::url::normalize_url;

const OSASCRIPT: &str = "/usr/bin/osascript";

/// Builds the AppleScript that reads the front document URL from Safari (including Technology Preview).
pub(super) fn safari_script(app_name: &str) -> String {
    let target = if app_name.to_lowercase().contains("technology preview") {
        "Safari Technology Preview"
    } else {
        "Safari"
    };
    format!(r#"tell application "{target}" to get URL of front document"#)
}

/// Builds the AppleScript that reads the active tab URL from a Chromium-based browser.
pub(super) fn chromium_script(app_name: &str) -> String {
    // On macOS, window application names normally match the `.app` display name
    // (e.g. "Google Chrome", "Brave Browser").
    format!(
        r#"tell application "{}" to get URL of active tab of front window"#,
        escape_applescript(app_name)
    )
}

/// Runs `script` synchronously with `osascript` and normalizes stdout into a URL.
///
/// Returns `None` if spawning fails, `osascript` exits non-zero (missing permission, no active
/// window, etc.), or stdout cannot be normalized into a URL.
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

/// Escapes backslashes and double quotes for embedding inside an AppleScript string literal.
fn escape_applescript(s: &str) -> String {
    // Defensive escaping to prevent unusual app names from breaking syntax or injecting AppleScript.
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
