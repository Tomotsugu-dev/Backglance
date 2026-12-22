//! Shared SQL fragments.
//!
//! The activity → group → category chain is walked by reports, AI summaries,
//! chat tools, export and the unclassified-apps list. Written out at every call
//! site it drifted: some places joined `categories` and some did not, the alias
//! for `app_group_members` was `gm` in most places and `m` in one, and the
//! fallback for an unclassified activity was spelled three different ways.
//!
//! These constants are the single definition of the chain. Callers append their
//! own SELECT list and WHERE clause; nothing about filtering belongs here.

// TODO: 统计已经改用 from_stats_category_sql，会套上网站规则；AI 总结、导出还在用
// 这个常量，网站规则对它们不生效（ADR-0013 决定 4）。以后合并成一个。
/// `FROM` clause resolving an activity to its app group and the category of that group.
///
/// Aliases: `a` = activities, `gm` = app_group_members, `g` = app_groups,
/// `c` = categories. All joins are LEFT, so an activity whose process has no
/// group, or whose group is soft-deleted, still comes through with `g.*` NULL.
/// `c.id IS NULL` covers all three ways the chain can break: the process has no group, the
/// group is deleted, or `g.category_id` still points at a category that was
/// deleted (a cascade that missed a reference).
///
/// Unclassified activities therefore land on `c.* = NULL`; callers decide what
/// that means — `COALESCE(c.id, 'other')` to bucket them, `c.id IS NULL` to
/// select them.
pub const FROM_ACTIVITY_GROUP_CATEGORY: &str = "FROM activities a
     LEFT JOIN app_group_members gm
       ON gm.process_name = a.process_name AND gm.deleted_at IS NULL
     LEFT JOIN app_groups g
       ON g.id = gm.group_id AND g.deleted_at IS NULL
     LEFT JOIN categories c
       ON c.id = g.category_id AND c.deleted_at IS NULL";

/// `FROM` clause pairing every group membership with its group.
///
/// Aliases: `gm` = app_group_members, `g` = app_groups. Inner join, no
/// `deleted_at` filter — callers wanting live rows add it in WHERE; sync push
/// needs the soft-deleted ones too, to emit tombstones.
pub const FROM_MEMBER_GROUP: &str = "FROM app_group_members gm
     JOIN app_groups g ON g.id = gm.group_id";

/// 查每个网站在每个浏览器里用哪条规则（ADR-0025）。
///
/// 1. 浏览器自己的规则：网站自己的，没有就用最近的上级域名的（`live.bilibili.com`
///    没有规则就用 `bilibili.com` 的）。
/// 2. 浏览器没有规则适用，就按同样的办法用通用设置的（`browser` 为空）。
///
/// 通用设置里是隐私的网站，在每个浏览器里都是隐私。
///
/// 用法：`hosts_sql` 给出要查的网站（一列，不重复）；返回的 SQL 放在 `WITH RECURSIVE` 后面，
/// 结果是 `host_rule(host, browser, rule_host, category_id)`。调用方连两次：`browser` 等于
/// 应用组 id 的叫 `own`，等于空的叫 `general`，取 `COALESCE(own, general)`。
pub fn matching_rule_host_sql(hosts_sql: &str) -> String {
    format!(
        "hosts(host) AS ({hosts_sql}),
         -- 网站自己和它的每一级上级域名
         up(host, cand) AS (
             SELECT host, host FROM hosts
             UNION ALL
             SELECT host, substr(cand, instr(cand, '.') + 1) FROM up
              WHERE instr(cand, '.') > 0
         ),
         -- 通用设置和每个浏览器，各自离网站最近的规则。有 MAX 时，SQLite 让其余的列取自
         -- 域名最长的那一行
         nearest(host, browser, rule_host, category_id, host_len) AS (
             SELECT up.host, r.browser, r.host, r.category_id, MAX(length(r.host))
               FROM up JOIN site_rules r
                 ON r.host = up.cand AND r.device = '' AND r.deleted_at IS NULL
              GROUP BY up.host, r.browser
         ),
         -- 通用设置里是隐私的，去掉浏览器自己的规则
         host_rule(host, browser, rule_host, category_id) AS (
             SELECT n.host, n.browser, n.rule_host, n.category_id
               FROM nearest n
               LEFT JOIN nearest general ON general.host = n.host AND general.browser = ''
              WHERE n.browser = '' OR general.category_id IS NOT 'private'
         )"
    )
}

/// Generates the leading `WITH RECURSIVE` clause for statistics queries.
///
/// It takes the websites seen in the date range from the `source` table (`activities` or
/// `daily_usage`), finds the website rule that applies to each, and defines `host_rule` for
/// [`from_stats_category_sql`] to join (see [`matching_rule_host_sql`]). The condition is
/// `url_host <> ''`, which leaves out both NULL and '': rows without a website in `daily_usage`
/// store ''.
///
/// The returned SQL has two `?` parameters: the start date, then the end date.
pub fn host_rule_with_sql(source: &str) -> String {
    format!(
        "WITH RECURSIVE {}",
        matching_rule_host_sql(&format!(
            "SELECT DISTINCT url_host FROM {source}
              WHERE url_host <> '' AND local_date >= ? AND local_date <= ?"
        ))
    )
}

/// Generates a reusable `FROM … LEFT JOIN …` fragment for statistics queries.
///
/// Using `source` as the input relation, it resolves the “process → app group → category”
/// and “domain → website rule → category” paths, exposing the final category as `c`.
///
/// It contains no `SELECT` or `WHERE` clause; callers must first use
/// [`host_rule_with_sql`] to define the `host_rule` CTE.
pub fn from_stats_category_sql(source: &str) -> String {
    format!(
        "FROM {source} a
         -- Resolve each process to its app group and assigned category.
         LEFT JOIN app_group_members gm
           ON gm.process_name = a.process_name AND gm.deleted_at IS NULL
         LEFT JOIN app_groups g
           ON g.id = gm.group_id AND g.deleted_at IS NULL
         -- Keep the app group's assigned category only if it has not been soft-deleted.
         LEFT JOIN categories ac
           ON ac.id = g.category_id AND ac.deleted_at IS NULL
         -- Join the precomputed matching website rule and its live category.
         LEFT JOIN host_rule own ON own.host = a.url_host AND own.browser = gm.group_id
         LEFT JOIN host_rule general ON general.host = a.url_host AND general.browser = ''
         LEFT JOIN categories rc
           ON rc.id = COALESCE(own.category_id, general.category_id) AND rc.deleted_at IS NULL
         -- Resolve the effective category: private wins over everything (ADR-0019); then
         -- hidden apps stay hidden; otherwise prefer a live website-rule category and fall
         -- back to the app group's category.
         LEFT JOIN categories c
           ON c.id = CASE WHEN g.category_id = 'private' OR rc.id = 'private' THEN 'private'
                          WHEN g.category_id = 'hidden' THEN 'hidden'
                          ELSE COALESCE(rc.id, g.category_id) END
          AND c.deleted_at IS NULL"
    )
}
