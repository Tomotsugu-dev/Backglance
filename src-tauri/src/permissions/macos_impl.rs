//! macOS runtime permission checks and prompts.
//!
//! - Screen Recording: CoreGraphics `CGPreflightScreenCaptureAccess` (query only) and
//!   `CGRequestScreenCaptureAccess` (blocking system prompt, public since macOS 11;
//!   `CoreGraphics.framework` is linked transitively by Tauri).
//! - Accessibility: ApplicationServices `AXIsProcessTrusted` (query only) and
//!   `AXIsProcessTrustedWithOptions` (registers the app and optionally prompts).

use super::ScreenRecordingState;

extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// Marker file created at `<data_root>/.screen_recording_requested` after the first system prompt.
///
/// Persists across upgrades and is scoped per user via `data_root`; deleting it re-enables the
/// system prompt on the next launch.
const REQUESTED_MARKER_FILE: &str = ".screen_recording_requested";

/// Checks macOS Screen Recording permission and prompts at most once per installation.
///
/// If preflight returns `false` and [`REQUESTED_MARKER_FILE`] does not exist, invokes the blocking
/// system dialog and writes the marker. Subsequent launches with a `false` preflight skip the
/// dialog and return [`ScreenRecordingState::NotGranted`], avoiding repeated prompts on macOS 15
/// (Sequoia) where preflight can transiently report `false` even when granted.
pub fn ensure_screen_recording() -> ScreenRecordingState {
    // SAFETY: CoreGraphics C API with no preconditions or pointer arguments.
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return ScreenRecordingState::Granted;
    }

    let marker = crate::bootstrap::data_root().join(REQUESTED_MARKER_FILE);
    if marker.exists() {
        log::warn!(
            "Screen Recording preflight=false 但已请求过；跳过系统弹框（去系统设置 → 隐私与安全性 手动授权）"
        );
        return ScreenRecordingState::NotGranted;
    }

    // First launch: prompt synchronously until the user responds.
    // SAFETY: CoreGraphics C API with no preconditions or pointer arguments.
    let granted = unsafe { CGRequestScreenCaptureAccess() };
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, b"1");

    if granted {
        ScreenRecordingState::Granted
    } else {
        // TCC caches Screen Recording approval per process at launch, so even after the user grants
        // access, preflight may not report `true` until the next restart.
        ScreenRecordingState::NotGranted
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: &objc2_core_foundation::CFDictionary) -> u8;
}

/// Checks whether macOS Accessibility permission is granted without displaying any prompt.
pub fn is_accessibility_granted() -> bool {
    // SAFETY: AXIsProcessTrusted is a thread-safe ApplicationServices C API with no pointer args.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Registers Backglance in macOS Accessibility settings (when not yet granted) and opens the
/// Privacy & Security -> Accessibility pane.
pub fn open_accessibility_settings() -> crate::error::Result<()> {
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};

    if !is_accessibility_granted() {
        let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
        let options =
            CFDictionary::<CFString, CFBoolean>::from_slices(&[&key], &[CFBoolean::new(true)]);
        // SAFETY: `options` is a valid CFDictionary for the whole call.
        unsafe {
            let _ = AXIsProcessTrustedWithOptions(options.as_opaque());
        }
    }

    open::that("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .map_err(|e| {
            crate::error::Error::Capture(format!(
                "could not open macOS Accessibility settings: {e}"
            ))
        })
}
