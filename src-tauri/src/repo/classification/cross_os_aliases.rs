//! App aliases: one app can show up under several process names (its name on
//! another platform, helper processes), and each name gets its own group by
//! default, so stats show several apps. This module keeps a process name →
//! canonical name table so every name of an app lands in the same group.
//!
//! Data lives in `src-tauri/data/cross_os_app_aliases.json`, hand-maintained
//! and compiled into the binary.
//!
//! Two entry points:
//!   - `app_groups::ensure_group`: checks the table when a process name first
//!     appears and, on a hit, files it straight into the canonical group;
//!   - `pair_existing`: runs once at startup and moves members that existed
//!     before the table did.

use rusqlite::OptionalExtension;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::error::Result;
use crate::repo::classification::categories::PRIVATE_CATEGORY_ID;
use crate::repo::classification::site_rules::move_browser_rules;
use crate::repo::sync::outbox::{enqueue, OutboxEntity, OutboxOp};
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};

const ALIASES_JSON: &str = include_str!("../../../data/cross_os_app_aliases.json");

#[derive(Deserialize)]
struct RawAliases {
    aliases: Vec<RawAlias>,
}

#[derive(Deserialize)]
struct RawAlias {
    canonical: String,
    names: Vec<String>,
}

/// Hand-maintained table of common apps' process names, compiled into the
/// binary: every name an app runs under (other platforms, helper processes)
/// maps to one canonical name. Checked when a process name first shows up;
/// on a hit it joins the canonical group instead of getting its own.
/// Key: process name lowercased. Value: canonical name, used as the group id.
fn aliases() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        let parsed: RawAliases = match serde_json::from_str(ALIASES_JSON) {
            Ok(p) => p,
            Err(e) => {
                log::error!("cross_os_app_aliases.json failed to parse (skipped): {e}");
                return HashMap::new();
            }
        };
        let mut map = HashMap::new();
        for entry in parsed.aliases {
            for name in entry.names {
                map.insert(name.to_lowercase(), entry.canonical.clone());
            }
        }
        map
    })
}

/// Look up the canonical name for a process name; `None` if the table has no
/// entry. Case-insensitive (`"chrome.exe"` and `"Chrome.exe"` are the same).
pub fn lookup_canonical(process_name: &str) -> Option<&'static str> {
    aliases()
        .get(&process_name.to_lowercase())
        .map(|s| s.as_str())
}

/// Moves existing solo-group processes that match the alias table into their canonical groups,
/// returning the number of moved members.
///
/// The alias table normally applies when a process first appears, so members created before an
/// entry was added remain in solo groups until this startup pass runs.
///
/// Leaves a member alone when it is already in its canonical group, when the user moved it into
/// another group, or when its solo group is in the Private category. Pairing a Private member
/// would give it the canonical group's category, and its activity would be recorded again.
/// Per-member errors are logged without aborting the batch.
pub async fn pair_existing(pool: &DbPool) -> Result<u64> {
    let members: Vec<(String, String)> = pool
        .0
        .call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT process_name, group_id FROM app_group_members
                     WHERE deleted_at IS NULL",
                )
                .db()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.db()?);
            }
            Ok(out)
        })
        .await?;

    let mut merged = 0u64;
    for (process_name, group_id) in members {
        let Some(canonical) = lookup_canonical(&process_name) else {
            continue;
        };
        if group_id == canonical {
            // Already in the canonical group, however it got there. Without this check,
            // a process whose name is its own canonical would be re-paired on every start.
            continue;
        }
        if group_id != process_name {
            // The user moved it into a group of their own; leave it alone.
            continue;
        }
        match pair_one(pool, &process_name, canonical).await {
            Ok(true) => merged += 1,
            Ok(false) => {}
            // One failure must not stop the batch; log it and move on.
            Err(e) => log::warn!(
                "cross_os pair 失败 process_name={process_name} canonical={canonical}: {e}"
            ),
        }
    }
    Ok(merged)
}

/// Moves one process from its solo group into its canonical group, returning `true` if moved.
///
/// Performs these writes in one transaction, all queued for sync: creates or revives the
/// canonical group, reassigns the member, moves its website rules along, and tombstones the
/// old solo group if it is empty. A live canonical group keeps its name and category.
///
/// Re-checks inside the transaction that the member is still in a solo group that is not
/// Private, so a change made in between, or a repeated call, is never overwritten.
async fn pair_one(pool: &DbPool, process_name: &str, canonical: &str) -> Result<bool> {
    let pn = process_name.to_string();
    let canon = canonical.to_string();
    let updated_at = utc_now_rfc3339();
    // Category for the canonical group if it gets created here; an existing
    // group keeps its own.
    let builtin_cat = super::builtin_categories::match_builtin_category(canonical);

    let moved = pool
        .0
        .call(move |conn| {
            // Step 0: re-check inside the transaction that the member is still in its solo group
            // and fetch its category; capture or sync may have changed it since `pair_existing`
            // read the list.
            let tx = conn.transaction().db()?;
            let current: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT m.group_id, g.category_id
                       FROM app_group_members m
                       LEFT JOIN app_groups g ON g.id = m.group_id AND g.deleted_at IS NULL
                      WHERE m.process_name = ?1 AND m.deleted_at IS NULL",
                    rusqlite::params![pn],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .db()?;
            let Some((_, category)) = current.filter(|(gid, _)| *gid == pn) else {
                // No longer in its solo group (already paired, moved by the user,
                // or tombstoned): nothing to pair.
                return Ok(false);
            };
            if category.as_deref() == Some(PRIVATE_CATEGORY_ID) {
                // See `pair_existing` for why Private members are skipped.
                return Ok(false);
            }

            // Step 1: create the canonical group, or revive it if tombstoned; a live one
            // is left alone so the user's rename and category survive.
            // A rule's category that no longer exists is stored as NULL, so the
            // backfill can still fill it later.
            tx.execute(
                "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                 VALUES(?1, ?2,
                        (SELECT id FROM categories WHERE id = ?3 AND deleted_at IS NULL),
                        ?4, NULL)
                 ON CONFLICT(id) DO UPDATE SET
                   deleted_at = NULL,
                   updated_at = excluded.updated_at
                 WHERE app_groups.deleted_at IS NOT NULL",
                rusqlite::params![canon, canon, builtin_cat, updated_at],
            )
            .db()?;
            enqueue(
                &tx,
                OutboxOp::Upsert,
                OutboxEntity::AppGroup,
                &canon,
                &serde_json::json!({ "groupId": canon }).to_string(),
            )
            .db()?;

            // Step 2: point the member at the canonical group.
            tx.execute(
                "UPDATE app_group_members SET group_id = ?2, updated_at = ?3, deleted_at = NULL
                 WHERE process_name = ?1",
                rusqlite::params![pn, canon, updated_at],
            )
            .db()?;
            enqueue(
                &tx,
                OutboxOp::Upsert,
                OutboxEntity::AppGroupMember,
                &pn,
                &serde_json::json!({ "processName": pn }).to_string(),
            )
            .db()?;
            move_browser_rules(&tx, &pn, &canon, &updated_at).db()?;

            // Step 3: tombstone the member's old solo group if nothing else is left in
            // it; if other members remain (the user dragged them in), it stays.
            let has_other_members: bool = tx
                .query_row(
                    "SELECT 1 FROM app_group_members
                     WHERE group_id = ?1 AND deleted_at IS NULL",
                    rusqlite::params![pn],
                    |_| Ok(true),
                )
                .optional()
                .db()?
                .unwrap_or(false);
            if !has_other_members {
                let n = tx
                    .execute(
                        "UPDATE app_groups SET deleted_at = ?1, updated_at = ?1
                         WHERE id = ?2 AND deleted_at IS NULL",
                        rusqlite::params![updated_at, pn],
                    )
                    .db()?;
                if n > 0 {
                    enqueue(
                        &tx,
                        OutboxOp::Upsert,
                        OutboxEntity::AppGroup,
                        &pn,
                        &serde_json::json!({ "groupId": pn }).to_string(),
                    )
                    .db()?;
                }
            }
            tx.commit().db()?;
            Ok(true)
        })
        .await?;
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::storage::SqliteResultExt;

    #[test]
    fn linux_window_classes_share_the_canonical_app() {
        assert_eq!(lookup_canonical("google-chrome"), Some("Google Chrome"));
        assert_eq!(lookup_canonical("Google-chrome"), Some("Google Chrome"));
        assert_eq!(lookup_canonical("microsoft-edge"), Some("Microsoft Edge"));
        assert_eq!(lookup_canonical("brave-browser"), Some("Brave Browser"));
        assert_eq!(lookup_canonical("org.mozilla.firefox"), Some("Firefox"));
        assert_eq!(lookup_canonical("jetbrains-idea"), Some("IntelliJ IDEA"));
        assert_eq!(lookup_canonical("jetbrains-pycharm-ce"), Some("PyCharm"));
        assert_eq!(lookup_canonical("TelegramDesktop"), Some("Telegram"));
        assert_eq!(lookup_canonical("md.obsidian.Obsidian"), Some("Obsidian"));
        assert_eq!(lookup_canonical("thunderbird-default"), Some("Thunderbird"));
        // 分类按 canonical 查，所以 Linux 类名进了别名表就会用上已有的内置分类
        assert_eq!(
            crate::repo::classification::builtin_categories::match_builtin_category(
                "Google Chrome"
            ),
            Some("browse")
        );
    }

    #[test]
    fn gecko_browser_aliases_map_to_canonical_browse_apps() {
        for (raw, canonical) in [
            ("firefox-esr", "Firefox"),
            ("zen", "Zen Browser"),
            ("zen.exe", "Zen Browser"),
            ("zen-browser", "Zen Browser"),
            ("app.zen_browser.zen", "Zen Browser"),
            ("librewolf.exe", "LibreWolf"),
            ("io.gitlab.librewolf-community", "LibreWolf"),
            ("waterfox.exe", "Waterfox"),
            ("net.waterfox.waterfox", "Waterfox"),
            ("floorp.exe", "Floorp"),
            ("one.ablaze.floorp", "Floorp"),
            ("tor browser.exe", "Tor Browser"),
        ] {
            assert_eq!(lookup_canonical(raw), Some(canonical), "{raw}");
            assert_eq!(
                crate::repo::classification::builtin_categories::match_builtin_category(canonical),
                Some("browse"),
                "canonical {canonical} must match browse"
            );
        }
    }

    /// 测 [`pair_existing`]：把两个跨 OS 别名（默认 solo 组）合并到 canonical 组。
    /// 别名表已嵌入二进制：`Code` 和 `Code.exe` 都映射到 `"Visual Studio Code"`。
    #[tokio::test]
    async fn pair_existing_merges_aliases_into_canonical_group() {
        let pool = fresh_test_pool().await;
        seed_solo_groups(&pool, &[("Code", "Code"), ("Code.exe", "Code.exe")]).await;
        // sanity 检查别名表确实命中
        assert_eq!(lookup_canonical("Code"), Some("Visual Studio Code"));
        assert_eq!(lookup_canonical("Code.exe"), Some("Visual Studio Code"));

        let merged = pair_existing(&pool).await.unwrap();
        assert_eq!(merged, 2, "两条别名都应被合并到 canonical");

        let canon_id = group_id_of_member(&pool, "Code").await.unwrap();
        assert_eq!(canon_id, "Visual Studio Code");
        let canon_id2 = group_id_of_member(&pool, "Code.exe").await.unwrap();
        assert_eq!(canon_id2, "Visual Studio Code");

        // canonical 组存在且 active
        assert!(group_active(&pool, "Visual Studio Code").await);
        // 原 solo 组都被软删
        assert!(!group_active(&pool, "Code").await);
        assert!(!group_active(&pool, "Code.exe").await);

        // 幂等：再跑一次发现 member.group_id 已是 canonical → 全部跳过
        let merged2 = pair_existing(&pool).await.unwrap();
        assert_eq!(merged2, 0);
    }

    /// 用户改过组结构（拖到自定义组）的成员不该被强拉回 canonical。
    #[tokio::test]
    async fn pair_existing_respects_user_custom_grouping() {
        let pool = fresh_test_pool().await;
        // "Code" 在自定义组 "my-tools" 里（不等于 process_name 也不等于 canonical）
        seed_solo_groups(&pool, &[("my-tools", "my-tools")]).await;
        seed_member(&pool, "Code", "my-tools").await;

        let merged = pair_existing(&pool).await.unwrap();
        assert_eq!(merged, 0, "用户手动配过的成员不该被强拉到 canonical");

        let still_custom = group_id_of_member(&pool, "Code").await.unwrap();
        assert_eq!(still_custom, "my-tools");
    }

    /// 规则指向的分类已删除时，配对新建的 canonical 组分类留空。
    #[tokio::test]
    async fn pair_existing_leaves_category_empty_when_rule_category_is_deleted() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute(
                    "UPDATE categories SET deleted_at = '2026-05-15T10:00:00Z' WHERE id = 'code'",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
        seed_solo_groups(&pool, &[("Code.exe", "Code.exe")]).await;

        pair_existing(&pool).await.unwrap();

        let cat: Option<String> = pool
            .0
            .call(|conn| {
                conn.query_row(
                    "SELECT category_id FROM app_groups WHERE id = 'Visual Studio Code'",
                    [],
                    |r| r.get(0),
                )
                .db()
            })
            .await
            .unwrap();
        assert_eq!(cat, None, "code 已删，canonical 组的分类应留空");
    }

    /// Private solo processes are skipped during startup pairing so recording stays disabled.
    #[tokio::test]
    async fn pair_existing_leaves_private_processes_alone() {
        let pool = fresh_test_pool().await;
        seed_group(&pool, "Code.exe", Some(PRIVATE_CATEGORY_ID)).await;
        seed_member(&pool, "Code.exe", "Code.exe").await;

        let merged = pair_existing(&pool).await.unwrap();

        assert_eq!(merged, 0);
        assert_eq!(
            category_of(&pool, "Code.exe").await.as_deref(),
            Some("private")
        );
    }

    /// Even when a non-private canonical group already exists, a private solo process is left alone.
    #[tokio::test]
    async fn pair_existing_leaves_private_processes_alone_when_the_app_group_exists() {
        let pool = fresh_test_pool().await;
        seed_group(&pool, "Visual Studio Code", Some("code")).await;
        seed_member(&pool, "Code", "Visual Studio Code").await;
        seed_group(&pool, "Code.exe", Some(PRIVATE_CATEGORY_ID)).await;
        seed_member(&pool, "Code.exe", "Code.exe").await;

        pair_existing(&pool).await.unwrap();

        assert_eq!(
            category_of(&pool, "Code.exe").await.as_deref(),
            Some("private")
        );
        assert_eq!(category_of(&pool, "Code").await.as_deref(), Some("code"));
    }

    /// Non-private categories are still replaced by the canonical group's category upon pairing.
    #[tokio::test]
    async fn pair_existing_replaces_categories_other_than_private() {
        let pool = fresh_test_pool().await;
        seed_group(&pool, "Code.exe", Some("browse")).await;
        seed_member(&pool, "Code.exe", "Code.exe").await;

        let merged = pair_existing(&pool).await.unwrap();

        assert_eq!(merged, 1);
        assert_eq!(
            category_of(&pool, "Code.exe").await.as_deref(),
            Some("code")
        );
    }

    /// 启动时自动配对也带走浏览器规则：在单独的组里设过的隐私网站，配对以后还是隐私。
    #[tokio::test]
    async fn pair_existing_moves_browser_rules() {
        let pool = fresh_test_pool().await;
        seed_group(&pool, "chrome.exe", Some("browse")).await;
        seed_member(&pool, "chrome.exe", "chrome.exe").await;
        crate::repo::classification::site_rules::set_for_browser(
            &pool,
            "bank.example",
            "chrome.exe",
            "private",
        )
        .await
        .unwrap();

        assert_eq!(pair_existing(&pool).await.unwrap(), 1);

        assert_eq!(
            group_id_of_member(&pool, "chrome.exe").await.as_deref(),
            Some("Google Chrome")
        );
        let private = crate::repo::classification::categories::is_private(
            &pool,
            "chrome.exe",
            Some("bank.example"),
        )
        .await
        .unwrap();
        assert!(private);
    }

    // 用户在「归类应用」里把 chrome.exe 从 Google Chrome 组拆出来以后，启动配对不能再把它合回去。
    // 拆出来的组跟从没配对过的默认组要分得开（TODO：重启会撤销用户的拆分）。

    /// 把 chrome.exe 和 Google Chrome 放进同一组，再像用户那样把 chrome.exe 拆出来。
    async fn seed_chrome_split_by_user(pool: &DbPool) {
        seed_group(pool, "Google Chrome", Some("browse")).await;
        seed_member(pool, "Google Chrome", "Google Chrome").await;
        seed_member(pool, "chrome.exe", "Google Chrome").await;
        crate::repo::classification::app_groups::unmerge(pool, "chrome.exe")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn pair_existing_keeps_a_split_made_by_the_user() {
        let pool = fresh_test_pool().await;
        seed_chrome_split_by_user(&pool).await;
        let split = group_id_of_member(&pool, "chrome.exe").await.unwrap();
        assert_ne!(split, "Google Chrome", "拆分本身要成功");

        assert_eq!(pair_existing(&pool).await.unwrap(), 0);

        assert_eq!(
            group_id_of_member(&pool, "chrome.exe").await.as_deref(),
            Some(split.as_str())
        );
        assert_eq!(
            group_id_of_member(&pool, "Google Chrome").await.as_deref(),
            Some("Google Chrome")
        );
    }

    /// 拆出来的组单独设了隐私网站，Google Chrome 组对同一网站有普通规则：
    /// 重启以后 chrome.exe 上这个网站还得是隐私。
    #[tokio::test]
    async fn pair_existing_keeps_private_sites_of_a_split() {
        let pool = fresh_test_pool().await;
        seed_chrome_split_by_user(&pool).await;
        let split = group_id_of_member(&pool, "chrome.exe").await.unwrap();
        crate::repo::classification::site_rules::set_for_browser(
            &pool,
            "bank.example",
            &split,
            "private",
        )
        .await
        .unwrap();
        crate::repo::classification::site_rules::set_for_browser(
            &pool,
            "bank.example",
            "Google Chrome",
            "code",
        )
        .await
        .unwrap();

        pair_existing(&pool).await.unwrap();

        let private = crate::repo::classification::categories::is_private(
            &pool,
            "chrome.exe",
            Some("bank.example"),
        )
        .await
        .unwrap();
        assert!(private, "chrome.exe 上的隐私网站不能因为重启失效");
    }

    /// 拆出来的组单独设了隐私网站，Google Chrome 组对这个网站没有规则：
    /// 重启以后隐私不能扩大到 Google Chrome 组（扩大以后清理会删掉 Mac 上的历史）。
    #[tokio::test]
    async fn pair_existing_does_not_spread_private_sites_of_a_split() {
        let pool = fresh_test_pool().await;
        seed_chrome_split_by_user(&pool).await;
        let split = group_id_of_member(&pool, "chrome.exe").await.unwrap();
        crate::repo::classification::site_rules::set_for_browser(
            &pool,
            "bank.example",
            &split,
            "private",
        )
        .await
        .unwrap();

        pair_existing(&pool).await.unwrap();

        let private = crate::repo::classification::categories::is_private(
            &pool,
            "Google Chrome",
            Some("bank.example"),
        )
        .await
        .unwrap();
        assert!(!private, "隐私不能扩大到用户没设过的 Google Chrome");
    }

    async fn seed_group(pool: &DbPool, id: &str, category: Option<&str>) {
        let id = id.to_string();
        let category = category.map(str::to_string);
        pool.0
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES(?1, ?1, ?2, '2026-05-15T10:00:00Z', NULL)",
                    rusqlite::params![id, category],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Returns the effective category ID for `process_name` using the same classification path as capture.
    async fn category_of(pool: &DbPool, process_name: &str) -> Option<String> {
        crate::repo::classification::categories::classify(pool, process_name, None)
            .await
            .unwrap()
            .map(|c| c.id)
    }

    async fn seed_solo_groups(pool: &DbPool, groups: &[(&str, &str)]) {
        let groups: Vec<(String, String)> = groups
            .iter()
            .map(|(id, pn)| (id.to_string(), pn.to_string()))
            .collect();
        pool.0
            .call(move |conn| {
                let now = "2026-05-15T10:00:00Z";
                for (id, _pn) in &groups {
                    conn.execute(
                        "INSERT OR IGNORE INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                         VALUES(?1, ?1, NULL, ?2, NULL)",
                        rusqlite::params![id, now],
                    )
                    .db()?;
                }
                // solo 组：每条 (process_name, group_id=process_name) 一行 member
                for (id, pn) in &groups {
                    if id == pn {
                        conn.execute(
                            "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                             VALUES(?1, ?1, ?2, NULL)",
                            rusqlite::params![pn, now],
                        )
                        .db()?;
                    }
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn seed_member(pool: &DbPool, process_name: &str, group_id: &str) {
        let pn = process_name.to_string();
        let gid = group_id.to_string();
        pool.0
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES(?1, ?2, '2026-05-15T10:00:00Z', NULL)",
                    rusqlite::params![pn, gid],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn group_id_of_member(pool: &DbPool, process_name: &str) -> Option<String> {
        let pn = process_name.to_string();
        pool.0
            .call(move |conn| {
                let r: Option<String> = conn
                    .query_row(
                        "SELECT group_id FROM app_group_members
                         WHERE process_name = ?1 AND deleted_at IS NULL",
                        rusqlite::params![pn],
                        |r| r.get(0),
                    )
                    .optional()
                    .db()?;
                Ok(r)
            })
            .await
            .unwrap()
    }

    async fn group_active(pool: &DbPool, id: &str) -> bool {
        let id = id.to_string();
        pool.0
            .call(move |conn| {
                let r: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM app_groups WHERE id = ?1 AND deleted_at IS NULL",
                        rusqlite::params![id],
                        |r| r.get(0),
                    )
                    .optional()
                    .db()?;
                Ok(r.is_some())
            })
            .await
            .unwrap()
    }
}
