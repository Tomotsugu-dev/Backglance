//! macOS browser URL dispatch module.
//!
//! Routes each browser engine to its extraction backend:
//! - Safari and Chromium-based browsers via AppleScript ([`applescript`]).
//! - Firefox / Gecko-based browsers via the Accessibility tree ([`accessibility`]), since Gecko
//!   does not expose an AppleScript scripting dictionary.

use super::browsers::BrowserKind;
use crate::capture::focus::WindowInfo;

mod accessibility;
mod applescript;

/// Reads the current URL of `window` according to `kind`; returns `None` when permissions are
/// missing, no active document is available, or extraction fails.
pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    match kind {
        BrowserKind::Safari => applescript::run(&applescript::safari_script(&window.app_name)),
        BrowserKind::Chromium => applescript::run(&applescript::chromium_script(&window.app_name)),
        BrowserKind::Gecko => accessibility::read_url(window),
    }
}
