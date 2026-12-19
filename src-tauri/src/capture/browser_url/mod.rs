//! Browser addresses: whether an app is a browser, and the address shown in the focused browser
//! window.
//!
//! One implementation per system, chosen at compile time, all with the same interface:
//! - Windows → [`windows`]
//! - macOS → [`macos`]
//! - Linux → [`linux`]
//!
//! [`read_url`] 先按应用名判断是哪类浏览器（[`BrowserKind`]），再交给本系统的实现，由它按种类决定怎么读。
//!
//! The browser name list is in [`browsers`], and the URL string helpers are in [`url`](self::url).
//! Firefox 系的界面规则在 [`gecko`]，macOS 和 Windows 共用。
//! Each system's implementation only reads the text in the address bar.

use crate::capture::focus::WindowInfo;

mod browsers;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod gecko;
mod url;

use browsers::BrowserKind;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "windows")]
use windows as imp;

pub use self::url::host_for_stats;
pub use browsers::is_browser_app;

/// Returns the address in the address bar of the focused window `window`, or None when it cannot
/// be read.
///
/// It blocks for tens to hundreds of milliseconds, so callers must run it on a background thread.
pub fn read_url(window: &WindowInfo) -> Option<String> {
    let kind = BrowserKind::from_app_name(&window.app_name)?;
    imp::read_url(window, kind)
}
