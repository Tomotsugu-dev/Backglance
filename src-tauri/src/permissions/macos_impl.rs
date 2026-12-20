//! macOS runtime permission checks and prompts.
//!
//! - Screen Recording: CoreGraphics `CGPreflightScreenCaptureAccess` (query only) and
//!   `CGRequestScreenCaptureAccess` (blocking system prompt, public since macOS 11;
//!   `CoreGraphics.framework` is linked transitively by Tauri).
//! - Accessibility: ApplicationServices `AXIsProcessTrusted` (query only) and
//!   `AXIsProcessTrustedWithOptions` (registers the app and optionally prompts).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
    let _ = write_marker(&marker);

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

/// Marker filename written to `<data_root>/.accessibility_requested` to avoid re-prompting across restarts.
const ACCESSIBILITY_MARKER_FILE: &str = ".accessibility_requested";

/// In-process guard preventing duplicate prompts under concurrency or when writing the marker file fails.
static ACCESSIBILITY_ASKED: AtomicBool = AtomicBool::new(false);

/// Checks whether macOS Accessibility permission is granted without displaying any prompt.
pub fn is_accessibility_granted() -> bool {
    // SAFETY: AXIsProcessTrusted is a thread-safe ApplicationServices C API with no pointer args.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// See [`super::request_accessibility_once`].
pub fn request_accessibility_once(browser: &str) {
    ask_once(
        is_accessibility_granted(),
        &accessibility_marker_path(),
        &ACCESSIBILITY_ASKED,
        || show_accessibility_alert(browser.to_string()),
    );
}

/// See [`super::open_accessibility_settings`].
///
/// Explicitly opening Settings bypasses the requested marker: if not yet granted, it prompts and
/// writes the marker.
pub fn open_accessibility_settings() -> crate::error::Result<()> {
    if !is_accessibility_granted() {
        ACCESSIBILITY_ASKED.store(true, Ordering::Relaxed);
        let _ = write_marker(&accessibility_marker_path());
        show_accessibility_prompt();
    }

    open::that("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .map_err(|e| {
            crate::error::Error::Capture(format!(
                "could not open macOS Accessibility settings: {e}"
            ))
        })
}

fn accessibility_marker_path() -> PathBuf {
    crate::bootstrap::data_root().join(ACCESSIBILITY_MARKER_FILE)
}

/// Triggers the macOS Accessibility prompt asynchronously and registers Backglance in System Settings.
fn show_accessibility_prompt() {
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};

    let key = CFString::from_static_str("AXTrustedCheckOptionPrompt");
    let options =
        CFDictionary::<CFString, CFBoolean>::from_slices(&[&key], &[CFBoolean::new(true)]);
    // SAFETY: `options` is a valid CFDictionary for the whole call.
    unsafe {
        let _ = AXIsProcessTrustedWithOptions(options.as_opaque());
    }
}

/// Invokes `prompt` at most once when permission is not granted and has not been requested,
/// persisting `marker`.
///
/// `asked` enforces once-per-process (including when `marker` cannot be written); `marker`
/// deduplicates across restarts.
fn ask_once(granted: bool, marker: &Path, asked: &AtomicBool, prompt: impl FnOnce()) {
    if granted || asked.swap(true, Ordering::Relaxed) || marker.exists() {
        return;
    }
    // Persist the marker before prompting so exiting or re-entering while the prompt is open cannot drop it.
    if let Err(e) = write_marker(marker) {
        log::warn!("could not write {}: {e}", marker.display());
    }
    prompt();
}

/// Writes a permission marker file, creating parent directories if needed.
fn write_marker(marker: &Path) -> std::io::Result<()> {
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(marker, b"1")
}

/// Localized copy for the Accessibility permission alert dialog.
#[derive(Debug, PartialEq, Eq)]
struct AlertText {
    title: String,
    message: String,
    open: &'static str,
    later: &'static str,
}

/// Returns localized Accessibility alert copy for `lang` and `browser`.
///
/// Expects one of the six language codes returned by [`crate::platform::system_language`];
/// unrecognized codes fall back to English.
fn accessibility_alert_text(lang: &str, browser: &str) -> AlertText {
    let (title, message, open, later) = match lang {
        "zh" => (
            format!("Backglance 还读不到 {browser} 的网址"),
            format!(
                "在「系统设置」里点 + 添加 Backglance，即可记录 {browser} 访问的网站；\
                 如系统提示选择应用，请选择 {browser}。"
            ),
            "打开系统设置",
            "稍后",
        ),
        "tw" => (
            format!("Backglance 還讀不到 {browser} 的網址"),
            format!(
                "在「系統設定」中點 + 加入 Backglance，即可記錄 {browser} 造訪的網站；\
                 如系統提示選擇應用程式，請選擇 {browser}。"
            ),
            "打開系統設定",
            "稍後",
        ),
        "ja" => (
            format!("Backglance はまだ {browser} のサイトを読み取れません"),
            format!(
                "「システム設定」で + をクリックして Backglance を追加すると、{browser} で開いたサイトを\
                 記録できます。アプリの選択を求められたら、{browser} を選んでください。"
            ),
            "システム設定を開く",
            "後で",
        ),
        "pt" => (
            format!("O Backglance ainda não consegue ler os sites do {browser}"),
            format!(
                "Clique em + nos Ajustes do Sistema para adicionar o Backglance e registrar os \
                 sites acessados no {browser}. Se for solicitado que você selecione aplicativos, \
                 escolha o {browser}."
            ),
            "Abrir Ajustes do Sistema",
            "Mais tarde",
        ),
        "es" => (
            format!("Backglance aún no puede leer los sitios de {browser}"),
            format!(
                "Haz clic en + en Ajustes del Sistema para añadir Backglance y registrar los \
                 sitios que visitas en {browser}. Si se te pide seleccionar aplicaciones, elige {browser}."
            ),
            "Abrir Ajustes del Sistema",
            "Más tarde",
        ),
        _ => (
            format!("Backglance can't read {browser} sites yet"),
            format!(
                "Click + in System Settings to add Backglance and record websites in {browser}. \
                 If prompted to select apps, choose {browser}."
            ),
            "Open System Settings",
            "Later",
        ),
    };
    AlertText {
        title,
        message,
        open,
        later,
    }
}

/// Displays the Accessibility permission alert on a background thread and returns immediately.
///
/// Opens Accessibility settings via [`open_accessibility_settings`] if the user confirms.
fn show_accessibility_alert(browser: String) {
    std::thread::spawn(move || {
        let text = accessibility_alert_text(crate::platform::system_language(), &browser);
        if user_chose_open(&text) {
            if let Err(e) = open_accessibility_settings() {
                log::warn!("{e}");
            }
        }
    });
}

/// Displays a native macOS alert blocking until the user responds, returning `true` if they chose
/// the primary "Open System Settings" button.
fn user_chose_open(text: &AlertText) -> bool {
    use objc2_core_foundation::{
        kCFUserNotificationDefaultResponse, kCFUserNotificationNoteAlertLevel, CFOptionFlags,
        CFString, CFUserNotification,
    };

    let title = CFString::from_str(&text.title);
    let message = CFString::from_str(&text.message);
    let open = CFString::from_static_str(text.open);
    let later = CFString::from_static_str(text.later);
    let mut response: CFOptionFlags = 0;
    // SAFETY: every argument outlives the call, and `response` is a valid pointer.
    let result = unsafe {
        CFUserNotification::display_alert(
            0.0,
            kCFUserNotificationNoteAlertLevel,
            None,
            None,
            None,
            Some(&title),
            Some(&message),
            Some(&open),
            Some(&later),
            None,
            &mut response,
        )
    };
    // The lowest two bits of `response` encode which button the user pressed.
    result == 0 && response & 0x3 == kCFUserNotificationDefaultResponse
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Temporary directory cleaned up automatically on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "hindsight-permissions-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn marker(&self) -> PathBuf {
            self.0.join(ACCESSIBILITY_MARKER_FILE)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn 没权限且没弹过_弹一次并留标记() {
        let dir = TempDir::new();
        let prompts = Cell::new(0);
        ask_once(false, &dir.marker(), &AtomicBool::new(false), || {
            prompts.set(prompts.get() + 1)
        });
        assert_eq!(prompts.get(), 1);
        assert!(dir.marker().exists());
    }

    #[test]
    fn 已有标记_不再弹() {
        let dir = TempDir::new();
        std::fs::write(dir.marker(), b"1").unwrap();
        let prompts = Cell::new(0);
        ask_once(false, &dir.marker(), &AtomicBool::new(false), || {
            prompts.set(prompts.get() + 1)
        });
        assert_eq!(prompts.get(), 0);
    }

    #[test]
    fn 已授权_不弹也不留标记() {
        let dir = TempDir::new();
        let prompts = Cell::new(0);
        ask_once(true, &dir.marker(), &AtomicBool::new(false), || {
            prompts.set(prompts.get() + 1)
        });
        assert_eq!(prompts.get(), 0);
        assert!(!dir.marker().exists());
    }

    #[test]
    fn 弹框时标记已经写好() {
        let dir = TempDir::new();
        let marker = dir.marker();
        let marker_at_prompt = Cell::new(None);
        ask_once(false, &marker, &AtomicBool::new(false), || {
            marker_at_prompt.set(Some(marker.exists()))
        });
        assert_eq!(marker_at_prompt.get(), Some(true));
    }

    #[test]
    fn 标记写不进去_本次运行只弹一次() {
        let dir = TempDir::new();
        // Place a regular file at the parent path so directory creation fails and the marker cannot be written.
        let not_a_dir = dir.0.join("not-a-dir");
        std::fs::write(&not_a_dir, b"").unwrap();
        let marker = not_a_dir.join(ACCESSIBILITY_MARKER_FILE);
        let asked = AtomicBool::new(false);
        let prompts = Cell::new(0);
        for _ in 0..2 {
            ask_once(false, &marker, &asked, || prompts.set(prompts.get() + 1));
        }
        assert_eq!(prompts.get(), 1);
        assert!(!marker.exists());
    }

    // Each of the six supported languages interpolates the browser name into title and body;
    // unrecognized language codes fall back to English.
    #[test]
    fn accessibility_alert_text_per_language() {
        let english = (
            "Backglance can't read Zen sites yet",
            "Click + in System Settings to add Backglance and record websites in Zen. \
             If prompted to select apps, choose Zen.",
            "Open System Settings",
            "Later",
        );
        let cases = [
            ("en", english),
            (
                "zh",
                (
                    "Backglance 还读不到 Zen 的网址",
                    "在「系统设置」里点 + 添加 Backglance，即可记录 Zen 访问的网站；\
                     如系统提示选择应用，请选择 Zen。",
                    "打开系统设置",
                    "稍后",
                ),
            ),
            (
                "tw",
                (
                    "Backglance 還讀不到 Zen 的網址",
                    "在「系統設定」中點 + 加入 Backglance，即可記錄 Zen 造訪的網站；\
                     如系統提示選擇應用程式，請選擇 Zen。",
                    "打開系統設定",
                    "稍後",
                ),
            ),
            (
                "ja",
                (
                    "Backglance はまだ Zen のサイトを読み取れません",
                    "「システム設定」で + をクリックして Backglance を追加すると、Zen で開いたサイトを\
                     記録できます。アプリの選択を求められたら、Zen を選んでください。",
                    "システム設定を開く",
                    "後で",
                ),
            ),
            (
                "pt",
                (
                    "O Backglance ainda não consegue ler os sites do Zen",
                    "Clique em + nos Ajustes do Sistema para adicionar o Backglance e registrar os \
                     sites acessados no Zen. Se for solicitado que você selecione aplicativos, \
                     escolha o Zen.",
                    "Abrir Ajustes do Sistema",
                    "Mais tarde",
                ),
            ),
            (
                "es",
                (
                    "Backglance aún no puede leer los sitios de Zen",
                    "Haz clic en + en Ajustes del Sistema para añadir Backglance y registrar los \
                     sitios que visitas en Zen. Si se te pide seleccionar aplicaciones, elige Zen.",
                    "Abrir Ajustes del Sistema",
                    "Más tarde",
                ),
            ),
            ("fr", english),
        ];
        for (lang, (title, message, open, later)) in cases {
            let expected = AlertText {
                title: title.to_string(),
                message: message.to_string(),
                open,
                later,
            };
            assert_eq!(accessibility_alert_text(lang, "Zen"), expected, "{lang}");
        }
    }
}
