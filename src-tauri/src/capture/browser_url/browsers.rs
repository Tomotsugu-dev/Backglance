//! Browser application detection and engine classification (single source of truth).
//!
//! Misclassifying a non-browser app triggers spurious platform URL queries (macOS Automation
//! prompts, Windows UIA scans, and fail-closed screenshot skips when no URL is returned), so short
//! names use word-boundary or exact matching to avoid false positives.

/// Browser engine family, used to select each platform's URL extraction strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BrowserKind {
    Safari,
    Chromium,
    Gecko,
}

impl BrowserKind {
    /// Classifies an application or process name into a browser engine; returns `None` for non-browsers.
    pub(super) fn from_app_name(app_name: &str) -> Option<Self> {
        let lower = app_name.trim().to_lowercase();
        if is_safari(&lower) {
            Some(Self::Safari)
        } else if is_chromium(&lower) {
            Some(Self::Chromium)
        } else if is_gecko(&lower) {
            Some(Self::Gecko)
        } else {
            None
        }
    }
}

/// Returns `true` if `app_name` matches a known browser application or process name.
pub fn is_browser_app(app_name: &str) -> bool {
    BrowserKind::from_app_name(app_name).is_some()
}

fn is_safari(lower: &str) -> bool {
    lower.contains("safari")
}

/// Returns `true` if the lowercased app name identifies a Chromium-based browser.
fn is_chromium(lower: &str) -> bool {
    // Long unambiguous names use substring matching; short words (`edge`, `opera`, `arc`) require
    // word-boundary matching to avoid false positives like "Ledger Live", "Operator", or "Archive Utility".
    lower.contains("chrome")
        || lower.contains("chromium")
        || lower.contains("msedge")
        || lower.contains("brave")
        || lower.contains("vivaldi")
        || ["edge", "opera", "arc"]
            .iter()
            .any(|w| name_has_word(lower, w))
}

/// Returns `true` if the lowercased app name identifies Firefox or a major Gecko-based fork.
fn is_gecko(lower: &str) -> bool {
    // Covers official Firefox channels (Release, Developer Edition, Nightly, Beta, ESR)
    // and major Gecko forks (Zen Browser, LibreWolf, Waterfox, Floorp, Tor Browser).
    if lower.contains("firefox")
        || lower.contains("librewolf")
        || lower.contains("waterfox")
        || lower.contains("floorp")
        || lower.contains("tor browser")
        || lower.contains("torbrowser")
        || lower.contains("zen-browser")
        || lower.contains("zen_browser")
        || lower.contains("zen browser")
        || lower.contains("zen-twilight")
        || lower.contains("zen twilight")
        || lower.contains("zen-beta")
        || lower.contains("zen-alpha")
    {
        return true;
    }
    // Match `"zen"` / `"zen.exe"` exactly to avoid false positives such as "ZenlessZoneZero.exe",
    // "Zen Pinball", "Citizen", "Frozen", or "Ryzen Master".
    matches!(lower, "zen" | "zen.exe")
}

/// Returns `true` if `needle` appears as a whole token in `app_name_lower` split on non-alphanumerics.
fn name_has_word(app_name_lower: &str, needle: &str) -> bool {
    app_name_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 浏览器名命中() {
        assert!(is_browser_app("Google Chrome"));
        assert!(is_browser_app("Safari"));
        assert!(is_browser_app("firefox.exe"));
        assert!(is_browser_app("Microsoft Edge"));
        assert!(is_browser_app("Brave Browser"));
    }

    #[test]
    fn 非浏览器不命中() {
        assert!(!is_browser_app("Code"));
        assert!(!is_browser_app("Slack"));
        assert!(!is_browser_app("微信"));
        // Regression checks: names containing `arc` / `edge` / `opera` substrings that are not browsers.
        assert!(!is_browser_app("Archive Utility"));
        assert!(!is_browser_app("Ledger Live"));
        assert!(!is_browser_app("Operator"));
        assert!(!is_browser_app("SearchHost.exe"));
    }

    #[test]
    fn 短词浏览器仍命中() {
        assert!(is_browser_app("Arc"));
        assert!(is_browser_app("Microsoft Edge"));
        assert!(is_browser_app("msedge.exe"));
        assert!(is_browser_app("Opera GX"));
    }

    /// Common Chromium and Safari names across macOS, Windows, and Linux should match.
    #[test]
    fn chromium_and_safari_names_on_every_system_are_browsers() {
        for name in [
            // macOS: display names
            "Google Chrome",
            "Microsoft Edge",
            "Brave Browser",
            "Vivaldi",
            "Opera",
            "Opera GX",
            "Arc",
            "Safari",
            "Safari Technology Preview",
            // Windows: executable names
            "chrome.exe",
            "msedge.exe",
            "brave.exe",
            "vivaldi.exe",
            "opera.exe",
            "arc.exe",
            // Linux: WM_CLASS / app IDs
            "google-chrome",
            "microsoft-edge",
            "brave-browser",
            "vivaldi-stable",
        ] {
            assert!(is_browser_app(name), "{name} should be a browser");
        }
    }

    /// Chromium names do not contain "chrome" and must match separately (on Windows it uses `chrome.exe`).
    #[test]
    fn chromium_is_a_browser() {
        for name in ["Chromium", "chromium", "chromium-browser"] {
            assert!(is_browser_app(name), "{name} should be a browser");
        }
    }

    #[test]
    fn browser_names_map_to_their_kind() {
        for (name, kind) in [
            ("Safari", BrowserKind::Safari),
            ("Safari Technology Preview", BrowserKind::Safari),
            ("Google Chrome", BrowserKind::Chromium),
            ("msedge.exe", BrowserKind::Chromium),
            ("Chromium", BrowserKind::Chromium),
            ("Arc", BrowserKind::Chromium),
            ("Firefox", BrowserKind::Gecko),
            ("zen.exe", BrowserKind::Gecko),
        ] {
            assert_eq!(BrowserKind::from_app_name(name), Some(kind), "{name}");
        }
    }

    #[test]
    fn gecko_browsers_match() {
        for name in [
            "Firefox",
            "firefox.exe",
            "org.mozilla.firefox",
            "Firefox Developer Edition",
            "Firefox Nightly",
            "firefox-esr",
            "Zen",
            "zen.exe",
            "Zen Browser",
            "zen-browser",
            "app.zen_browser.zen",
            "Zen Twilight",
            "LibreWolf",
            "librewolf.exe",
            "Waterfox",
            "waterfox.exe",
            "Floorp",
            "floorp.exe",
            "Tor Browser",
            "tor browser.exe",
        ] {
            assert_eq!(
                BrowserKind::from_app_name(name),
                Some(BrowserKind::Gecko),
                "{name} should be Gecko"
            );
        }
    }

    #[test]
    fn gecko_excludes_false_positives_and_non_gecko_browsers() {
        for non_browser in [
            "ZenlessZoneZero.exe",
            "Zen Pinball",
            "Citizen",
            "Frozen",
            "Ryzen Master",
            "Tor",
        ] {
            assert_eq!(
                BrowserKind::from_app_name(non_browser),
                None,
                "{non_browser} must not match browser"
            );
        }

        for other_browser in ["Google Chrome", "Safari", "Microsoft Edge"] {
            let kind = BrowserKind::from_app_name(other_browser);
            assert!(kind.is_some(), "{other_browser} is still a browser");
            assert_ne!(
                kind,
                Some(BrowserKind::Gecko),
                "{other_browser} is not Gecko"
            );
        }
    }
}
