//! 按应用名判断是不是浏览器、是哪类浏览器。浏览器名单只在这里。

/// 浏览器的种类。同一种类的浏览器，读网址的办法相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BrowserKind {
    Safari,
    Chromium,
    Gecko,
}

impl BrowserKind {
    /// 按应用名判断是哪类浏览器；不是浏览器时返回 None。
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

/// 该应用是不是浏览器（基于进程名 / app_name 粗判）。
/// 非浏览器就不要花平台调用的钱。
///
/// 误判成浏览器的代价不小：拿不到 URL 时隐私过滤 fail-closed → 该应用**永远
/// 没有截图**；macOS 每 tick 对它发 AppleScript 还会触发"XX 想控制 YY"的
/// 自动化授权弹窗；Windows 每 tick 白跑最多 ~4s 的 UIA 扫描。
/// 所以短而泛的词（edge / opera / arc）必须按独立词匹配，不能裸 contains。
pub fn is_browser_app(app_name: &str) -> bool {
    BrowserKind::from_app_name(app_name).is_some()
}

fn is_safari(lower: &str) -> bool {
    lower.contains("safari")
}

fn is_chromium(lower: &str) -> bool {
    // 长且无歧义的名字按子串匹配；短词按独立词匹配，理由见 is_browser_app 的文档
    lower.contains("chrome")
        || lower.contains("chromium")
        || lower.contains("msedge")
        || lower.contains("brave")
        || lower.contains("vivaldi")
        || ["edge", "opera", "arc"]
            .iter()
            .any(|w| name_has_word(lower, w))
}

/// Returns `true` when `lower` identifies Firefox or a Gecko-based browser.
///
/// Covers official Firefox channels (Release / Developer Edition / Nightly / Beta / ESR) and major
/// Gecko forks (Zen Browser, LibreWolf, Waterfox, Floorp, Tor Browser).
///
/// Short names like `"zen"` / `"zen.exe"` are matched exactly rather than via substring to avoid
/// false positives on `"ZenlessZoneZero.exe"`, `"Zen Pinball"`, `"Citizen"`, `"Frozen"`, or
/// `"Ryzen Master"`.
fn is_gecko(lower: &str) -> bool {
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
    matches!(lower, "zen" | "zen.exe")
}

/// 词边界匹配：needle 必须按非字母数字切词后作为独立词出现。
/// 给 edge/opera/arc 这类短词用——裸 contains 会把 "Ledger Live"(edge) /
/// "Operator"(opera) / "Archive Utility"(arc) 误判成浏览器。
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
        // 短词误伤回归：这些名字含 arc/edge/opera 子串但不是浏览器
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

    /// Chromium 系和 Safari 在三个系统上常见的应用名都算浏览器。
    #[test]
    fn chromium_and_safari_names_on_every_system_are_browsers() {
        for name in [
            // macOS：应用的显示名
            "Google Chrome",
            "Microsoft Edge",
            "Brave Browser",
            "Vivaldi",
            "Opera",
            "Opera GX",
            "Arc",
            "Safari",
            "Safari Technology Preview",
            // Windows：进程的文件名
            "chrome.exe",
            "msedge.exe",
            "brave.exe",
            "vivaldi.exe",
            "opera.exe",
            "arc.exe",
            // Linux：窗口类名
            "google-chrome",
            "microsoft-edge",
            "brave-browser",
            "vivaldi-stable",
        ] {
            assert!(is_browser_app(name), "{name} should be a browser");
        }
    }

    /// Chromium 的名字里没有 chrome，要单独认出来。Windows 上它的进程名是 chrome.exe，不在这里测。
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
