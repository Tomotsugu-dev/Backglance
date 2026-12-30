//! Website classification rules (ADR-0013, ADR-0025): maps websites to categories so browser
//! usage counts toward the matching category.
//!
//! Each rule is either global ([`ALL_BROWSERS`], applying to all browsers) or scoped to a single
//! browser app group; rules are device-agnostic.
//!
//! Entry points:
//! - Query: [`list`], [`list_for_browser`], [`list_browsers`], [`category_of`],
//!   [`has_private_sites`]
//! - Mutate: [`set`], [`set_for_browser`], [`remove`], [`remove_for_browser`]
//! - App-group migration: [`copy_browser_rules`], [`move_browser_rules`]

use std::collections::HashMap;

use chrono::{Duration, NaiveDate};
use rusqlite::{OptionalExtension, Transaction};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::repo::classification::categories::PRIVATE_CATEGORY_ID;
use crate::repo::classification::sql::matching_rule_host_sql;
use crate::repo::sync::outbox::{enqueue, OutboxEntity, OutboxOp};
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};

/// One row of the website classification page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRow {
    pub host: String,
    /// Time in the last 30 days, today included
    pub minutes_30d: u32,
    pub minutes_total: u32,
    /// The category this website counts toward, from its own rule or a parent
    /// domain's rule; `None` when no rule applies
    pub category_id: Option<String>,
    /// The parent domain whose rule the category is inherited from; the page shows
    /// it as "inherited from bilibili.com". `None` when the category comes from the
    /// website's own rule, or no rule applies
    pub follows: Option<String>,
    /// `true` when listing a specific browser and the effective rule falls back to the global rule.
    pub from_all_browsers: bool,
    /// Per-browser overrides for this website; populated only when listing global rules.
    pub browser_rules: Vec<BrowserRule>,
}

/// A per-browser category override for a website.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRule {
    pub browser_group_id: String,
    /// Display name of the browser app group.
    pub name: String,
    pub category_id: String,
}

/// A browser entry selectable on the website classification page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteBrowser {
    /// App group ID.
    pub id: String,
    /// Display name of the app group.
    pub name: String,
    /// Most-used process name in the group, used to resolve its icon.
    pub icon_process: String,
    /// Total website time in the last 30 days (including today).
    pub minutes_30d: u32,
}

/// Sentinel `browser_group_id` value representing a global rule that applies to all browsers.
pub const ALL_BROWSERS: &str = "";

/// Lists global website rules and combined usage across all browsers (shorthand for
/// [`list_for_browser`] with [`ALL_BROWSERS`]).
pub async fn list(pool: &DbPool, today: NaiveDate) -> Result<Vec<SiteRow>> {
    list_for_browser(pool, ALL_BROWSERS, today).await
}

/// Lists browsers that have recorded website usage or per-browser rules, ordered by 30-day usage
/// descending.
pub async fn list_browsers(pool: &DbPool, today: NaiveDate) -> Result<Vec<SiteBrowser>> {
    let (from, to) = last_30_days(today);
    let browsers = pool
        .0
        .call(move |conn| {
            let browsers = conn
                .prepare(
                    "WITH seen(id, process_name, secs_30d, secs_total) AS (
                         SELECT gm.group_id, a.process_name,
                                SUM(CASE WHEN a.local_date BETWEEN ?1 AND ?2
                                         THEN a.duration_secs ELSE 0 END),
                                SUM(a.duration_secs)
                           FROM activities a
                           JOIN app_group_members gm
                             ON gm.process_name = a.process_name AND gm.deleted_at IS NULL
                          WHERE a.url_host IS NOT NULL AND a.excluded = 0
                          GROUP BY gm.group_id, a.process_name
                         UNION ALL
                         SELECT browser, browser, 0, 0 FROM site_rules
                          WHERE browser <> '' AND device = '' AND deleted_at IS NULL
                     )
                     -- With MAX(), SQLite picks process_name from the row with the highest total duration.
                     SELECT s.id, COALESCE(g.display_name, s.id) AS name, s.process_name,
                            SUM(s.secs_30d) AS secs_30d, MAX(s.secs_total)
                       FROM seen s LEFT JOIN app_groups g ON g.id = s.id
                      GROUP BY s.id
                      ORDER BY secs_30d DESC, name",
                )
                .db()?
                .query_map([from, to], |r| {
                    Ok(SiteBrowser {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        icon_process: r.get(2)?,
                        minutes_30d: to_minutes(r.get(3)?),
                    })
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(browsers)
        })
        .await?;
    Ok(browsers)
}

/// Lists websites with their usage and effective category rules, ordered by 30-day usage descending.
///
/// Pass a browser app group ID to scope usage and rules to that browser, or [`ALL_BROWSERS`] for
/// combined usage and global rules.
pub async fn list_for_browser(
    pool: &DbPool,
    browser_group_id: &str,
    today: NaiveDate,
) -> Result<Vec<SiteRow>> {
    let browser_group_id = browser_group_id.to_string();
    let (from, to) = last_30_days(today);
    // Website sessions recorded in browser `?1` (or all browsers when `?1 = ''`).
    let sessions = "FROM activities a
                    LEFT JOIN app_group_members gm
                      ON gm.process_name = a.process_name AND gm.deleted_at IS NULL
                   WHERE a.url_host IS NOT NULL AND a.excluded = 0
                     AND (?1 = '' OR gm.group_id = ?1)";
    // Time per domain
    let usage_sql = format!(
        "SELECT a.url_host,
                SUM(CASE WHEN a.local_date BETWEEN ?2 AND ?3 THEN a.duration_secs ELSE 0 END),
                SUM(a.duration_secs)
           {sessions}
          GROUP BY a.url_host"
    );
    // The rule for each domain: domains seen in sessions, plus domains that only have a rule
    let rules_sql = format!(
        "WITH RECURSIVE {}
         SELECT h.host, COALESCE(own.rule_host, general.rule_host),
                COALESCE(own.category_id, general.category_id), own.host IS NULL
           FROM hosts h
           LEFT JOIN host_rule own ON own.host = h.host AND own.browser = ?1
           LEFT JOIN host_rule general ON general.host = h.host AND general.browser = ''
          WHERE COALESCE(own.host, general.host) IS NOT NULL",
        matching_rule_host_sql(&format!(
            "SELECT a.url_host {sessions}
             UNION
             SELECT host FROM site_rules
              WHERE browser = ?1 AND device = '' AND deleted_at IS NULL"
        )),
    );
    // Per-browser overrides, populated only when listing global rules (`?1 = ''`).
    let browser_rules_sql = "SELECT r.host, r.browser, COALESCE(g.display_name, r.browser) AS name,
                                    r.category_id
                               FROM site_rules r LEFT JOIN app_groups g ON g.id = r.browser
                              WHERE ?1 = '' AND r.browser <> '' AND r.device = ''
                                AND r.deleted_at IS NULL
                              ORDER BY name";

    let (usage, rules, browser_rules) = pool
        .0
        .call(move |conn| {
            let usage = conn
                .prepare(&usage_sql)
                .db()?
                .query_map(rusqlite::params![browser_group_id, from, to], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            let rules = conn
                .prepare(&rules_sql)
                .db()?
                .query_map([&browser_group_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            let browser_rules = conn
                .prepare(browser_rules_sql)
                .db()?
                .query_map([&browser_group_id], |r| {
                    let rule = BrowserRule {
                        browser_group_id: r.get(1)?,
                        name: r.get(2)?,
                        category_id: r.get(3)?,
                    };
                    Ok((r.get::<_, String>(0)?, rule))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok((usage, rules, browser_rules))
        })
        .await?;

    let mut rows: HashMap<String, SiteRow> = HashMap::new();
    for (host, secs_30d, secs_total) in usage {
        let row = rows
            .entry(host.clone())
            .or_insert_with(|| SiteRow::new(host));
        row.minutes_30d = to_minutes(secs_30d);
        row.minutes_total = to_minutes(secs_total);
    }
    // Each row of `rules`: `host` is the website; `rule_host` is the domain of the rule
    // that applies to it, the website itself or a parent domain; `category_id` is that
    // rule's category
    for (host, rule_host, category_id, from_all_browsers) in rules {
        let row = rows
            .entry(host.clone())
            .or_insert_with(|| SiteRow::new(host.clone()));
        row.category_id = Some(category_id);
        row.from_all_browsers = from_all_browsers;
        // A parent domain's rule applies: record which parent domain
        if rule_host != host {
            row.follows = Some(rule_host);
        }
    }
    for (host, rule) in browser_rules {
        rows.entry(host.clone())
            .or_insert_with(|| SiteRow::new(host))
            .browser_rules
            .push(rule);
    }

    let mut rows: Vec<SiteRow> = rows.into_values().collect();
    rows.sort_by(|a, b| {
        b.minutes_30d
            .cmp(&a.minutes_30d)
            .then(b.minutes_total.cmp(&a.minutes_total))
            .then(a.host.cmp(&b.host))
    });
    Ok(rows)
}

impl SiteRow {
    fn new(host: String) -> Self {
        Self {
            host,
            minutes_30d: 0,
            minutes_total: 0,
            category_id: None,
            follows: None,
            from_all_browsers: false,
            browser_rules: Vec::new(),
        }
    }
}

/// Sets the global rule for `host` (shorthand for [`set_for_browser`] with [`ALL_BROWSERS`]).
pub async fn set(pool: &DbPool, host: &str, category_id: &str) -> Result<()> {
    set_for_browser(pool, host, ALL_BROWSERS, category_id).await
}

/// Assigns website `host` to category `category_id`: creates the rule if there is none,
/// changes its category otherwise, and restores a removed rule.
///
/// The rule applies only in the browser `browser_group_id`, or is the global rule with
/// [`ALL_BROWSERS`].
///
/// Writes nothing, `updated_at` included, when the category is unchanged: sync keeps the
/// latest change, so refreshing the time without changing anything would overwrite a real
/// change made on another device.
pub async fn set_for_browser(
    pool: &DbPool,
    host: &str,
    browser_group_id: &str,
    category_id: &str,
) -> Result<()> {
    let host = normalize_host(host)?;
    let browser_group_id = browser_group_id.to_string();
    let cat = category_id.trim().to_string();
    if cat.is_empty() {
        return Err(Error::InvalidInput("category id must not be empty"));
    }

    let now = utc_now_rfc3339();
    let outcome = pool
        .0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            let category_exists = tx
                .query_row(
                    "SELECT 1 FROM categories WHERE id = ?1 AND deleted_at IS NULL",
                    [&cat],
                    |_| Ok(()),
                )
                .optional()
                .db()?
                .is_some();
            if !category_exists {
                return Ok(Err("category does not exist or was deleted"));
            }
            // The `browser` column has no FK constraint; soft-deleted app groups are still accepted
            // since they revive automatically when captured again.
            let group_exists = browser_group_id == ALL_BROWSERS
                || tx
                    .query_row(
                        "SELECT 1 FROM app_groups WHERE id = ?1",
                        [&browser_group_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .db()?
                    .is_some();
            if !group_exists {
                return Ok(Err("browser is not an app group"));
            }
            let changed = tx
                .execute(
                    "INSERT INTO site_rules(host, browser, category_id, updated_at)
                 VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(host, browser, device) DO UPDATE
                    SET category_id = excluded.category_id,
                        updated_at = excluded.updated_at,
                        deleted_at = NULL
                  WHERE site_rules.category_id IS NOT excluded.category_id
                     OR site_rules.deleted_at IS NOT NULL",
                    rusqlite::params![host, browser_group_id, cat, now],
                )
                .db()?;
            if changed > 0 {
                enqueue(&tx, OutboxOp::Upsert, OutboxEntity::SiteRule, &host, "{}").db()?;
            }
            tx.commit().db()?;
            Ok(Ok(()))
        })
        .await?;
    outcome.map_err(Error::InvalidInput)
}

/// Removes the global rule for `host` (shorthand for [`remove_for_browser`] with [`ALL_BROWSERS`]).
pub async fn remove(pool: &DbPool, host: &str) -> Result<()> {
    remove_for_browser(pool, host, ALL_BROWSERS).await
}

/// Removes the website's own rule by setting `deleted_at`. The row stays so that sync can
/// carry the removal to other devices. Does nothing when there is no rule.
///
/// `browser_group_id` follows the same convention as [`set_for_browser`].
pub async fn remove_for_browser(pool: &DbPool, host: &str, browser_group_id: &str) -> Result<()> {
    let host = normalize_host(host)?;
    let browser_group_id = browser_group_id.to_string();
    let now = utc_now_rfc3339();
    pool.0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            let changed = tx
                .execute(
                    "UPDATE site_rules SET deleted_at = ?3, updated_at = ?3
                 WHERE host = ?1 AND browser = ?2 AND device = '' AND deleted_at IS NULL",
                    rusqlite::params![host, browser_group_id, now],
                )
                .db()?;
            if changed > 0 {
                enqueue(&tx, OutboxOp::Upsert, OutboxEntity::SiteRule, &host, "{}").db()?;
            }
            tx.commit().db()
        })
        .await?;
    Ok(())
}

/// Copies active per-browser website rules from app group `from` to app group `to`, queueing a
/// sync outbox entry if any rows changed.
///
/// - Conflict policy: existing live rules on `(host, to, device)` are preserved untouched;
///   soft-deleted rules are revived with `from`'s category.
/// - Takes an existing transaction `tx` so rule updates commit atomically with app-group changes.
pub(crate) fn copy_browser_rules(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    now: &str,
) -> rusqlite::Result<()> {
    // Only insert missing rules or revive tombstoned ones so existing custom rules on `to` survive.
    let copied = tx.execute(
        "INSERT INTO site_rules(host, browser, device, category_id, updated_at)
         SELECT host, ?2, device, category_id, ?3 FROM site_rules
          WHERE browser = ?1 AND deleted_at IS NULL
         ON CONFLICT(host, browser, device) DO UPDATE
            SET category_id = excluded.category_id,
                updated_at = excluded.updated_at,
                deleted_at = NULL
          WHERE site_rules.deleted_at IS NOT NULL",
        [from, to, now],
    )?;
    if copied > 0 {
        enqueue(tx, OutboxOp::Upsert, OutboxEntity::SiteRule, "*", "{}")?;
    }
    Ok(())
}

/// Migrates per-browser website rules from app group `from` to `to` after merging browser groups
/// (manual merge or cross-OS alias pairing).
///
/// 1. Copies rules via [`copy_browser_rules`] (preserving live rules already on `to`).
/// 2. Soft-deletes `from`'s old rules (and queues sync) only if `from` has no remaining active
///    members; if other members remain (e.g. another platform's process), `from`'s rules stay.
///
/// Must be called inside the same transaction `tx` *after* moving the member out of `from` so
/// emptiness of `from` is evaluated accurately.
pub(crate) fn move_browser_rules(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    now: &str,
) -> rusqlite::Result<()> {
    copy_browser_rules(tx, from, to, now)?;
    // Soft-delete source rules only once `from` has no active members left.
    let removed = tx.execute(
        "UPDATE site_rules SET deleted_at = ?2, updated_at = ?2
          WHERE browser = ?1 AND deleted_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM app_group_members
                             WHERE group_id = ?1 AND deleted_at IS NULL)",
        [from, now],
    )?;
    if removed > 0 {
        enqueue(tx, OutboxOp::Upsert, OutboxEntity::SiteRule, "*", "{}")?;
    }
    Ok(())
}

/// Returns the effective global category for `host` (its own rule or nearest parent domain),
/// or `None` if neither exists.
pub async fn category_of(pool: &DbPool, host: &str) -> Result<Option<String>> {
    let host = host.to_string();
    let sql = format!(
        "WITH RECURSIVE {}
         SELECT category_id FROM host_rule WHERE browser = ''",
        matching_rule_host_sql("SELECT ?1"),
    );
    let category = pool
        .0
        .call(move |conn| {
            conn.prepare_cached(&sql)
                .db()?
                .query_row([&host], |r| r.get(0))
                .optional()
                .db()
        })
        .await?;
    Ok(category)
}

/// Whether any website is private in the browser `process_name`, by a global rule or by a rule of
/// its app group.
pub async fn has_private_sites(pool: &DbPool, process_name: &str) -> Result<bool> {
    let process_name = process_name.to_string();
    let found = pool
        .0
        .call(move |conn| {
            conn.prepare_cached(
                "SELECT EXISTS(
                     SELECT 1 FROM site_rules r
                      WHERE r.category_id = ?2 AND r.device = '' AND r.deleted_at IS NULL
                        AND (r.browser = ?3
                             OR r.browser IN (SELECT group_id FROM app_group_members
                                               WHERE process_name = ?1 AND deleted_at IS NULL)))",
            )
            .db()?
            .query_row(
                rusqlite::params![process_name, PRIVATE_CATEGORY_ID, ALL_BROWSERS],
                |r| r.get(0),
            )
            .db()
        })
        .await?;
    Ok(found)
}

/// Sessions store domains in lowercase (`browser_url::host_for_stats`), so rules do too,
/// or they would not match.
fn normalize_host(host: &str) -> Result<String> {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err(Error::InvalidInput("host must not be empty"));
    }
    Ok(host)
}

/// Returns the inclusive `(start, end)` dates for the last 30 days formatted as `YYYY-MM-DD`.
fn last_30_days(today: NaiveDate) -> (String, String) {
    let from = today - Duration::days(29);
    (
        from.format("%Y-%m-%d").to_string(),
        today.format("%Y-%m-%d").to_string(),
    )
}

fn to_minutes(secs: i64) -> u32 {
    (secs.max(0) as f64 / 60.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::reports::test_seed::insert_visit;
    use crate::repo::test_util::{fresh_test_pool, TEST_SELF_ID};

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    const TODAY: &str = "2026-10-07";

    /// 插一段浏览器会话：哪天、哪个域名、多少秒、是否被忽略。
    async fn visit(pool: &DbPool, date: &str, host: &str, secs: i64, excluded: bool) {
        let (date, host) = (date.to_string(), host.to_string());
        pool.0
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO activities(
                        started_at, ended_at, duration_secs, local_date, local_hour,
                        process_name, window_title, category_id, device_id, updated_at,
                        origin, url_host, excluded
                     ) VALUES(
                        ?1 || 'T10:00:00Z', ?1 || 'T10:30:00Z', ?2, ?1, 10,
                        'Google Chrome', '', 'browse', ?3, ?1 || 'T10:30:00Z',
                        'local', ?4, ?5
                     )",
                    rusqlite::params![date, secs, TEST_SELF_ID, host, excluded as i64],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn row(pool: &DbPool, host: &str) -> Option<SiteRow> {
        list(pool, day(TODAY))
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.host == host)
    }

    async fn stored(pool: &DbPool, host: &str) -> Option<(String, String, Option<String>)> {
        let host = host.to_string();
        pool.0
            .call(move |conn| {
                conn.query_row(
                    "SELECT category_id, updated_at, deleted_at FROM site_rules
                     WHERE host = ?1 AND browser = '' AND device = ''",
                    rusqlite::params![host],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .db()
            })
            .await
            .unwrap()
    }

    async fn rule_outbox_count(pool: &DbPool) -> i64 {
        pool.0
            .call(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM outbox_writes WHERE entity = 'site_rule'",
                    [],
                    |r| r.get(0),
                )
                .db()
            })
            .await
            .unwrap()
    }

    /// 设置、改分类、取消、取消后重新设置；没有变化时不动时间戳，也不入同步队列。
    #[tokio::test]
    async fn set_change_remove_and_set_again() {
        let pool = fresh_test_pool().await;
        visit(&pool, TODAY, "bilibili.com", 600, false).await;

        set(&pool, "bilibili.com", "video").await.unwrap();
        assert_eq!(rule_outbox_count(&pool).await, 1);
        assert_eq!(
            row(&pool, "bilibili.com")
                .await
                .unwrap()
                .category_id
                .as_deref(),
            Some("video")
        );

        set(&pool, "bilibili.com", "code").await.unwrap();
        let (cat, updated, _) = stored(&pool, "bilibili.com").await.unwrap();
        assert_eq!(cat, "code");
        assert_eq!(rule_outbox_count(&pool).await, 2);

        set(&pool, "bilibili.com", "code").await.unwrap();
        let (_, updated_again, _) = stored(&pool, "bilibili.com").await.unwrap();
        assert_eq!(updated, updated_again, "没改东西的写入不能动 updated_at");
        assert_eq!(rule_outbox_count(&pool).await, 2);

        remove(&pool, "bilibili.com").await.unwrap();
        let (_, _, deleted) = stored(&pool, "bilibili.com").await.unwrap();
        assert!(deleted.is_some(), "取消是软删，行还在");
        assert_eq!(rule_outbox_count(&pool).await, 3);
        assert_eq!(row(&pool, "bilibili.com").await.unwrap().category_id, None);

        remove(&pool, "bilibili.com").await.unwrap();
        remove(&pool, "no-rule.example").await.unwrap();
        assert_eq!(rule_outbox_count(&pool).await, 3);

        set(&pool, "bilibili.com", "video").await.unwrap();
        let (cat, _, deleted) = stored(&pool, "bilibili.com").await.unwrap();
        assert_eq!(
            (cat.as_str(), deleted),
            ("video", None),
            "取消后重新设置要恢复"
        );
        assert_eq!(rule_outbox_count(&pool).await, 4);
    }

    /// 子域名跟随母域名的规则；长得像但不是子域名的不算；子域名自己有规则时不再跟随，
    /// 它下面的域名改跟随它（往上找到的第一条）。
    #[tokio::test]
    async fn follows_parent_rule_but_not_lookalike() {
        let pool = fresh_test_pool().await;
        for host in [
            "bilibili.com",
            "live.bilibili.com",
            "a.live.bilibili.com",
            "notbilibili.com",
        ] {
            visit(&pool, TODAY, host, 600, false).await;
        }
        set(&pool, "bilibili.com", "video").await.unwrap();

        let parent = row(&pool, "bilibili.com").await.unwrap();
        assert_eq!(
            (parent.category_id.as_deref(), parent.follows),
            (Some("video"), None)
        );
        let live = row(&pool, "live.bilibili.com").await.unwrap();
        assert_eq!(
            (live.category_id.as_deref(), live.follows.as_deref()),
            (Some("video"), Some("bilibili.com")),
            "跟随母域名时，分类是母域名规则的分类"
        );
        let lookalike = row(&pool, "notbilibili.com").await.unwrap();
        assert_eq!((lookalike.category_id, lookalike.follows), (None, None));

        set(&pool, "live.bilibili.com", "code").await.unwrap();
        let live = row(&pool, "live.bilibili.com").await.unwrap();
        assert_eq!(
            (live.category_id.as_deref(), live.follows),
            (Some("code"), None)
        );
        let deeper = row(&pool, "a.live.bilibili.com").await.unwrap();
        assert_eq!(
            (deeper.category_id.as_deref(), deeper.follows.as_deref()),
            (Some("code"), Some("live.bilibili.com"))
        );
    }

    /// 今天在 `app` 里看了 `secs` 秒。应用组跟采集时一样建好。
    async fn visit_in(pool: &DbPool, app: &str, host: &str, secs: i64) {
        crate::repo::classification::app_groups::ensure_group(pool, app)
            .await
            .unwrap();
        insert_visit(pool, TODAY, app, Some(host), secs).await;
    }

    async fn row_in(pool: &DbPool, browser: &str, host: &str) -> Option<SiteRow> {
        list_for_browser(pool, browser, day(TODAY))
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.host == host)
    }

    /// 只给 Firefox 设的规则不影响通用设置那一页的分类；那一页列出各浏览器单独设了什么，
    /// 只有浏览器规则、没有会话的网站也列出来。
    #[tokio::test]
    async fn the_general_list_shows_browser_rules_without_applying_them() {
        let pool = fresh_test_pool().await;
        visit_in(&pool, "firefox.exe", "bilibili.com", 600).await;
        visit_in(&pool, "firefox.exe", "live.bilibili.com", 600).await;
        crate::repo::classification::app_groups::rename(&pool, "Firefox", "火狐")
            .await
            .unwrap();
        for host in ["bilibili.com", "unseen.example"] {
            set_for_browser(&pool, host, "Firefox", "video")
                .await
                .unwrap();
        }

        let parent = row(&pool, "bilibili.com").await.unwrap();
        assert_eq!((parent.category_id, parent.follows), (None, None));
        let firefox = BrowserRule {
            browser_group_id: "Firefox".into(),
            name: "火狐".into(),
            category_id: "video".into(),
        };
        assert_eq!(parent.browser_rules, vec![firefox.clone()]);
        let live = row(&pool, "live.bilibili.com").await.unwrap();
        assert_eq!((live.category_id, live.follows), (None, None));
        assert_eq!(live.browser_rules, vec![], "子域名自己没有规则");
        let unseen = row(&pool, "unseen.example").await.unwrap();
        assert_eq!(unseen.browser_rules, vec![firefox]);
    }

    /// 选中一个浏览器，只列它访问过的网站、只算它的时长；同组的两个进程名合在一起算。
    #[tokio::test]
    async fn list_counts_only_the_chosen_browser() {
        let pool = fresh_test_pool().await;
        visit_in(&pool, "chrome.exe", "google.com", 600).await;
        visit_in(&pool, "Google Chrome", "google.com", 1200).await;
        visit_in(&pool, "firefox.exe", "google.com", 300).await;
        visit_in(&pool, "firefox.exe", "github.com", 300).await;

        let chrome = list_for_browser(&pool, "Google Chrome", day(TODAY))
            .await
            .unwrap();
        let got: Vec<(&str, u32, u32)> = chrome
            .iter()
            .map(|r| (r.host.as_str(), r.minutes_30d, r.minutes_total))
            .collect();
        assert_eq!(got, vec![("google.com", 30, 30)]);
        assert_eq!(row(&pool, "google.com").await.unwrap().minutes_30d, 35);
    }

    /// 选中一个浏览器，每一行说清规则从哪来：浏览器自己的、它上级域名的、通用设置的。
    /// 通用设置里是隐私的，浏览器自己有规则也显示隐私。
    #[tokio::test]
    async fn list_says_where_the_rule_of_a_browser_comes_from() {
        let pool = fresh_test_pool().await;
        for host in [
            "google.com",
            "mail.google.com",
            "pay.google.com",
            "github.com",
            "gist.github.com",
            "none.example",
        ] {
            visit_in(&pool, "firefox.exe", host, 600).await;
        }
        set(&pool, "mail.google.com", "talk").await.unwrap();
        set(&pool, "pay.google.com", "private").await.unwrap();
        set(&pool, "github.com", "code").await.unwrap();
        set_for_browser(&pool, "google.com", "Firefox", "video")
            .await
            .unwrap();

        for (host, category, follows, from_all_browsers) in [
            ("google.com", Some("video"), None, false),
            ("mail.google.com", Some("video"), Some("google.com"), false),
            ("pay.google.com", Some("private"), None, true),
            ("github.com", Some("code"), None, true),
            ("gist.github.com", Some("code"), Some("github.com"), true),
            ("none.example", None, None, false),
        ] {
            let r = row_in(&pool, "Firefox", host).await.unwrap();
            assert_eq!(
                (
                    r.category_id.as_deref(),
                    r.follows.as_deref(),
                    r.from_all_browsers
                ),
                (category, follows, from_all_browsers),
                "{host}"
            );
        }
    }

    /// 一条浏览器规则都没有时，选中浏览器看到的分类全部来自通用设置。
    #[tokio::test]
    async fn a_browser_without_rules_lists_the_general_ones() {
        let pool = fresh_test_pool().await;
        visit_in(&pool, "Safari", "github.com", 600).await;
        set(&pool, "github.com", "code").await.unwrap();

        let r = row_in(&pool, "Safari", "github.com").await.unwrap();

        assert_eq!(
            (r.category_id.as_deref(), r.from_all_browsers),
            (Some("code"), true)
        );
    }

    /// 可选的浏览器：有网站记录的，和只有规则的；用得多的在前。没有网站记录的应用不列。
    /// 图标取组里用得最多的进程的。
    #[tokio::test]
    async fn list_browsers_has_those_with_websites_or_rules() {
        let pool = fresh_test_pool().await;
        assert_eq!(list_browsers(&pool, day(TODAY)).await.unwrap(), vec![]);
        visit_in(&pool, "firefox.exe", "google.com", 300).await;
        visit_in(&pool, "chrome.exe", "google.com", 900).await;
        visit_in(&pool, "Google Chrome", "github.com", 300).await;
        for app in ["Code", "Safari"] {
            crate::repo::classification::app_groups::ensure_group(&pool, app)
                .await
                .unwrap();
        }
        for browser in ["Safari", "Firefox"] {
            set_for_browser(&pool, "google.com", browser, "video")
                .await
                .unwrap();
        }

        let browsers = list_browsers(&pool, day(TODAY)).await.unwrap();

        let got: Vec<(&str, &str, u32)> = browsers
            .iter()
            .map(|b| (b.id.as_str(), b.icon_process.as_str(), b.minutes_30d))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Google Chrome", "chrome.exe", 20),
                ("Firefox", "firefox.exe", 5),
                ("Safari", "Safari", 0),
            ]
        );
    }

    /// 浏览器的规则和通用设置各存各的：改一边、取消一边，另一边不动。应用组里没有的浏览器拒绝。
    #[tokio::test]
    async fn browser_rules_are_set_and_removed_on_their_own() {
        let pool = fresh_test_pool().await;
        visit_in(&pool, "firefox.exe", "google.com", 600).await;
        set(&pool, "google.com", "code").await.unwrap();

        set_for_browser(&pool, "google.com", "Firefox", "video")
            .await
            .unwrap();
        let r = row_in(&pool, "Firefox", "google.com").await.unwrap();
        assert_eq!(r.category_id.as_deref(), Some("video"));
        assert_eq!(
            category_of(&pool, "google.com").await.unwrap().as_deref(),
            Some("code"),
            "插件读到的是通用设置"
        );

        remove_for_browser(&pool, "google.com", "Firefox")
            .await
            .unwrap();
        let r = row_in(&pool, "Firefox", "google.com").await.unwrap();
        assert_eq!(
            (r.category_id.as_deref(), r.from_all_browsers),
            (Some("code"), true)
        );
        assert_eq!(rule_outbox_count(&pool).await, 3);

        let err = set_for_browser(&pool, "google.com", "NoSuchBrowser", "video")
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
    }

    /// 近 30 天和全部时长分开算，被忽略的会话不算；先按近 30 天、再按全部时长排；
    /// 只有规则、没有会话的网站也列出来。
    #[tokio::test]
    async fn minutes_and_order() {
        let pool = fresh_test_pool().await;
        visit(&pool, TODAY, "a.com", 600, false).await;
        visit(&pool, "2026-08-28", "a.com", 600, false).await; // 40 天前
        visit(&pool, TODAY, "a.com", 6000, true).await; // 被忽略
        visit(&pool, "2026-09-08", "b.com", 1200, false).await; // 正好第 30 天
        visit(&pool, "2026-07-01", "c.com", 3000, false).await;
        set(&pool, "d.com", "video").await.unwrap();

        let rows = list(&pool, day(TODAY)).await.unwrap();
        let got: Vec<(&str, u32, u32)> = rows
            .iter()
            .map(|r| (r.host.as_str(), r.minutes_30d, r.minutes_total))
            .collect();
        assert_eq!(
            got,
            vec![
                ("b.com", 20, 20),
                ("a.com", 10, 20),
                ("c.com", 0, 50),
                ("d.com", 0, 0),
            ]
        );
    }

    /// 删分类时，指向它的规则跟着软删，网站回到没有规则的状态。
    #[tokio::test]
    async fn deleting_category_removes_its_rules() {
        let pool = fresh_test_pool().await;
        visit(&pool, TODAY, "github.com", 600, false).await;
        set(&pool, "github.com", "code").await.unwrap();

        crate::repo::classification::categories::delete(&pool, "code")
            .await
            .unwrap();

        let (_, _, deleted) = stored(&pool, "github.com").await.unwrap();
        assert!(deleted.is_some());
        assert_eq!(rule_outbox_count(&pool).await, 2);
        crate::repo::classification::categories::delete(&pool, "code")
            .await
            .unwrap();
        assert_eq!(rule_outbox_count(&pool).await, 2);
        assert_eq!(row(&pool, "github.com").await.unwrap().category_id, None);
    }

    #[tokio::test]
    async fn rule_changes_roll_back_when_outbox_write_fails() {
        let pool = fresh_test_pool().await;
        set(&pool, "github.com", "code").await.unwrap();
        let before = stored(&pool, "github.com").await.unwrap();
        pool.0
            .call(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_rule_outbox BEFORE INSERT ON sync_outbox
                     WHEN NEW.entity = 'site_rule'
                     BEGIN SELECT RAISE(ABORT, 'injected outbox failure'); END;",
                )
                .db()
            })
            .await
            .unwrap();

        assert!(set(&pool, "github.com", "video").await.is_err());
        assert_eq!(stored(&pool, "github.com").await.unwrap(), before);
        assert!(remove(&pool, "github.com").await.is_err());
        assert_eq!(stored(&pool, "github.com").await.unwrap(), before);
        assert!(
            crate::repo::classification::categories::delete(&pool, "code")
                .await
                .is_err()
        );
        assert_eq!(stored(&pool, "github.com").await.unwrap(), before);
        assert_eq!(rule_outbox_count(&pool).await, 1);
        let category_is_live: bool = pool
            .0
            .call(|conn| {
                conn.query_row(
                    "SELECT deleted_at IS NULL FROM categories WHERE id = 'code'",
                    [],
                    |r| r.get(0),
                )
                .db()
            })
            .await
            .unwrap();
        assert!(category_is_live);
    }

    /// 域名去掉首尾空格、转小写再存；空域名、空分类、不存在的分类都拒绝。
    #[tokio::test]
    async fn normalizes_host_and_rejects_bad_input() {
        let pool = fresh_test_pool().await;
        set(&pool, "  Bilibili.COM ", "video").await.unwrap();
        assert!(stored(&pool, "bilibili.com").await.is_some());

        for (host, cat) in [
            ("  ", "video"),
            ("x.com", ""),
            ("x.com", "no-such-category"),
        ] {
            let err = set(&pool, host, cat).await.unwrap_err();
            assert!(
                matches!(err, Error::InvalidInput(_)),
                "{host:?} {cat:?}: {err:?}"
            );
        }
        assert!(matches!(
            remove(&pool, " ").await.unwrap_err(),
            Error::InvalidInput(_)
        ));
    }

    /// 自己有规则用自己的；没有就用最近的父域名的；删掉的规则不算；都没有是 None。
    #[tokio::test]
    async fn category_of_uses_own_rule_then_nearest_parent() {
        let pool = fresh_test_pool().await;
        set(&pool, "github.com", "code").await.unwrap();
        set(&pool, "docs.github.com", "browse").await.unwrap();

        for (host, want) in [
            ("docs.github.com", Some("browse")),
            ("api.docs.github.com", Some("browse")),
            ("api.github.com", Some("code")),
            ("gitlab.com", None),
        ] {
            let got = category_of(&pool, host).await.unwrap();
            assert_eq!(got.as_deref(), want, "{host}");
        }

        remove(&pool, "docs.github.com").await.unwrap();
        let got = category_of(&pool, "docs.github.com").await.unwrap();
        assert_eq!(got.as_deref(), Some("code"));
    }
}
