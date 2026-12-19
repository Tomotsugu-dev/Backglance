//! 浏览器应用识别与内核分类（单一数据源）。
//!
//! 误将普通应用识别为浏览器会触发无效的平台 URL 读取（macOS 弹出自动化授权框、Windows 执行 UIA
//! 扫描，且读取失败时隐私过滤会按未知 URL 跳过截图），因此所有短名称均采用词边界或精确匹配以避免误伤。

/// 浏览器内核分类，决定各平台选用的 URL 读取策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BrowserKind {
    Safari,
    Chromium,
    Gecko,
}

impl BrowserKind {
    /// 根据应用名或进程名识别浏览器内核；非已知浏览器返回 `None`。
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

/// 判断给定应用名或进程名是否属于已知浏览器。
pub fn is_browser_app(app_name: &str) -> bool {
    BrowserKind::from_app_name(app_name).is_some()
}

fn is_safari(lower: &str) -> bool {
    lower.contains("safari")
}

/// 判断小写应用名是否属于 Chromium 系浏览器。
fn is_chromium(lower: &str) -> bool {
    // 较长且无歧义的名称走子串匹配；edge / opera / arc 等短词必须按词边界匹配，
    // 避免误伤 "Ledger Live"、"Operator"、"Archive Utility" 等非浏览器应用
    lower.contains("chrome")
        || lower.contains("chromium")
        || lower.contains("msedge")
        || lower.contains("brave")
        || lower.contains("vivaldi")
        || ["edge", "opera", "arc"]
            .iter()
            .any(|w| name_has_word(lower, w))
}

/// 判断小写应用名是否属于 Firefox 及主流 Gecko 系分支浏览器。
fn is_gecko(lower: &str) -> bool {
    // 覆盖 Firefox 各发布渠道（Release / Developer Edition / Nightly / Beta / ESR）
    // 及主流分支（Zen Browser、LibreWolf、Waterfox、Floorp、Tor Browser）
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
    // "zen" / "zen.exe" 必须精确匹配，避免误伤 "ZenlessZoneZero.exe"、"Zen Pinball"、"Citizen"、"Frozen"、"Ryzen Master"
    matches!(lower, "zen" | "zen.exe")
}

/// 判断 `needle` 是否在按非字母数字分词后的 `app_name_lower` 中作为独立词出现。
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
