//! Screenshot policy: decides whether this focus switch gets a screenshot saved.
//! Backend of the "Privacy" section in settings.
//!
//! A match only skips the screenshot — the activity row is still stored, still
//! timed, and still uploaded. Whether it counts towards the stats is
//! [`crate::capture::ignore`]'s job; the two are orthogonal.

use crate::capture::browser_url::url_to_unicode;

/// Returns `true` if the activity hits any privacy keyword: `url` matches `url_keywords`, or
/// `app_name` / `title` matches `window_keywords`.
///
/// Matching is case-insensitive substring matching; empty lists, whitespace-only keywords, and a
/// missing `url` never match. Both the raw `url` and its [`url_to_unicode`] form are checked so
/// either hits.
pub fn is_privacy_keyword_hit(
    app_name: &str,
    title: &str,
    url: Option<&str>,
    url_keywords: &[String],
    window_keywords: &[String],
) -> bool {
    // Support both human-readable keywords typed from the address bar and copied encoded URLs.
    url.is_some_and(|u| {
        matches_any(u, url_keywords) || matches_any(&url_to_unicode(u), url_keywords)
    }) || matches_any(app_name, window_keywords)
        || matches_any(title, window_keywords)
}

pub(crate) fn matches_any(haystack: &str, keywords: &[String]) -> bool {
    let h = haystack.to_lowercase();
    keywords.iter().any(|k| {
        let k = k.trim();
        if k.is_empty() {
            return false;
        }
        h.contains(&k.to_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn 空列表不过滤() {
        assert!(!is_privacy_keyword_hit(
            "Chrome",
            "百度一下",
            Some("https://www.baidu.com/"),
            &[],
            &[],
        ));
    }

    #[test]
    fn url路径片段命中即跳过() {
        let url_kw = s(&["/login", "/oauth"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "Sign in - Google Accounts",
            Some("https://accounts.google.com/o/oauth2/v2/auth?...."),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn url大小写忽略() {
        let url_kw = s(&["/Login"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/LOGIN/index"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 没有url时url列表不参与() {
        let url_kw = s(&["/login"]);
        // 没传 URL，url 列表怎么写都不命中
        assert!(!is_privacy_keyword_hit(
            "Chrome",
            "百度一下",
            None,
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 应用名命中() {
        let app_kw = s(&["微信"]);
        assert!(is_privacy_keyword_hit(
            "微信",
            "聊天 - 张三",
            None,
            &[],
            &app_kw,
        ));
    }

    #[test]
    fn 标题命中() {
        let app_kw = s(&["招商银行"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "招商银行 - 个人主页",
            None,
            &[],
            &app_kw,
        ));
    }

    #[test]
    fn 任意一路命中即跳过() {
        // url 不命中、app 命中
        let url_kw = s(&["/login"]);
        let app_kw = s(&["微信"]);
        assert!(is_privacy_keyword_hit(
            "微信",
            "聊天",
            Some("https://baidu.com/"),
            &url_kw,
            &app_kw,
        ));
    }

    #[test]
    fn 关键词前后空白被吃掉() {
        let app_kw = s(&["  微信  "]);
        assert!(is_privacy_keyword_hit("微信", "x", None, &[], &app_kw,));
    }

    #[test]
    fn 全空白关键词不命中() {
        // 防止误把全空白 keyword 当成"匹配空串"（contains("") 永远 true）
        let app_kw = s(&["   "]);
        assert!(!is_privacy_keyword_hit(
            "Chrome",
            "百度一下",
            None,
            &[],
            &app_kw,
        ));
    }

    // 采集到的网址是规范化过的：路径里的中文变成 %E7…，中文域名变成 xn--…（见 browser_url::url）。
    // 用户的关键词照常写中文，要能命中。

    #[test]
    fn 编码过的中文路径也能命中中文关键词() {
        let url_kw = s(&["/登录"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/%E7%99%BB%E5%BD%95?next=1"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 编码过的中文查询也能命中中文关键词() {
        let url_kw = s(&["q=工资条"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/search?q=%E5%B7%A5%E8%B5%84%E6%9D%A1"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 编码过的中文域名也能命中中文关键词() {
        let url_kw = s(&["例子测试"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://xn--ihq29ad1otregb823svx8b.com/path"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 按编码写法填的关键词照样命中() {
        // 0.14.1 起已经有人照着地址栏复制出来的 %E7… 填关键词，不能因为还原就失效
        let url_kw = s(&["%E7%99%BB%E5%BD%95"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/%E7%99%BB%E5%BD%95"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 还原不了的编码不影响其余部分匹配() {
        // %FF 不是合法的 UTF-8，还原时不能 panic，也不能让后面的 /secret 漏掉
        let url_kw = s(&["/secret"]);
        assert!(is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/%FF/secret"),
            &url_kw,
            &[],
        ));
    }

    #[test]
    fn 还原后不命中的照样不跳过() {
        let url_kw = s(&["/登录"]);
        assert!(!is_privacy_keyword_hit(
            "Chrome",
            "x",
            Some("https://example.com/%E9%A6%96%E9%A1%B5"),
            &url_kw,
            &[],
        ));
    }
}
