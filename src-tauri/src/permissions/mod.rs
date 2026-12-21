//! Runtime permissions that depend on the platform. There are two, and only macOS needs them:
//!
//! - Screen Recording: without it, xcap cannot read the window titles of other processes
//!   ([CGWindowListCopyWindowInfo] returns an empty kCGWindowName without an error). Focused
//!   window capture, the core feature, then stops working.
//! - Accessibility: needed to read URLs from Firefox-based browsers. Shows a one-time native
//!   alert linking to System Settings when missing; further requests happen from Settings.
//!
//! The API is the same on every platform: on Windows and Linux it does nothing, and on macOS it
//! calls the system APIs.

#[cfg(target_os = "macos")]
mod macos_impl;
// Every platform other than macOS (Windows, Linux) uses the same stub:
// - Windows: Win32 GDI / DWM give every window's owner pid and title; there is no OS-level
//   screen recording permission.
// - Linux: xcap reads windows through X11 / Wayland; there is no common permission model either.
// Both count as granted, so callers can call these functions on any platform.
#[cfg(not(target_os = "macos"))]
mod stub_impl {
    pub fn ensure_screen_recording() -> super::ScreenRecordingState {
        super::ScreenRecordingState::Granted
    }

    pub fn is_accessibility_granted() -> bool {
        true
    }

    pub fn open_accessibility_settings() -> crate::error::Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
use macos_impl as imp;
#[cfg(not(target_os = "macos"))]
use stub_impl as imp;

/// macOS Screen Recording 权限的当前状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenRecordingState {
    /// 已授权，xcap / 截屏可以工作
    Granted,
    /// 没拿到 —— 可能是从未请求过（弹框中 / 用户没决定），可能是用户显式拒绝过。
    /// CG API 没法区分这两种状态；上层只关心「能不能工作」，不区分原因。
    /// `#[allow]` 因为只在 macOS 编译目标下被 macos_impl 构造，Windows / Linux
    /// build 时 macos_impl 不参与编译 → 编译器看不到 producer → dead_code 警告。
    #[allow(dead_code)]
    NotGranted,
}

/// 启动时调用一次：preflight + 必要时显式弹框请求。
/// 弹框是同步阻塞的（macOS 在用户决定前不返回）。
///
/// 返回值 = 当前最终的状态。
pub fn ensure_screen_recording() -> ScreenRecordingState {
    imp::ensure_screen_recording()
}

/// Returns whether Accessibility permission is granted on macOS (always `true` elsewhere).
pub fn is_accessibility_granted() -> bool {
    imp::is_accessibility_granted()
}

/// Opens the macOS Accessibility settings. If permission is not granted yet, first shows the
/// system prompt and writes the marker that records the request.
///
/// Does nothing on other platforms.
pub fn open_accessibility_settings() -> crate::error::Result<()> {
    imp::open_accessibility_settings()
}

/// Shows a one-time native alert asking the user to grant macOS Accessibility permission for
/// `browser` (interpolated into the alert text).
///
/// Skips silently if permission is already granted or if this machine was prompted in this or a
/// prior run.
#[cfg(target_os = "macos")]
pub fn request_accessibility_once(browser: &str) {
    imp::request_accessibility_once(browser)
}
