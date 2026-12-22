//! Browser URL detection: identifies browser applications and reads the active URL of a focused
//! browser window.
//!
//! One platform implementation is selected at compile time behind a shared interface:
//! - Windows → [`windows`]
//! - macOS → [`macos`]
//! - Linux → [`linux`]
//!
//! [`read_url`] classifies the browser engine from the application name ([`BrowserKind`]) and
//! delegates to the active platform implementation.
//!
//! Browser name matching lives in [`browsers`], URL normalization and stats host extraction live
//! in [`url`](self::url), and shared Firefox/Gecko accessibility rules live in [`gecko`].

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
pub(crate) use self::url::url_to_unicode;
pub use browsers::is_browser_app;

/// Returns the URL of the page shown in the focused browser window `window`, or None when it
/// cannot be read.
///
/// It blocks for tens to hundreds of milliseconds, so callers must run it on a background thread.
pub fn read_url(window: &WindowInfo) -> Option<String> {
    let kind = BrowserKind::from_app_name(&window.app_name)?;
    imp::read_url(window, kind)
}
