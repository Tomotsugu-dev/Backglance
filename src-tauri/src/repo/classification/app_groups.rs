//! App groups: one or more process names folded into what the user sees as one
//! app, with the category attached to the group. The pairing page's merge /
//! unmerge / rename / delete and group creation during capture all go through
//! here.
//!
//! Two tables (columns in docs/design/database.md):
//!   app_groups          —— the group itself: id, display name, category
//!   app_group_members   —— process name → group id
//! Both sync across devices and soft-delete.
//!
//! Invariants:
//!   - a process name that has been captured and not deleted has a live member
//!     row;
//!   - group ids are not generated, they are the process name (or the canonical
//!     name for apps in the alias table). Two devices that see the same app
//!     arrive at the same id, which is what lets sync merge them into one row;
//!   - the category lives only in app_groups.category_id.

// TODO(sync): route every write through a `with_tx` helper, then a `write` that
// executes and enqueues as one step (`write_local` for tables that must not
// sync). Closes the row-written-but-not-enqueued gap most write paths still
// have, and lets the hand-built outbox payloads go. Own branch; ADR first.

use std::cmp::Reverse;
use std::collections::HashMap;

use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::error::{Error, Result};
use crate::repo::classification::categories::PRIVATE_CATEGORY_ID;
use crate::repo::classification::site_rules::{copy_browser_rules, move_browser_rules};
use crate::repo::classification::sql::FROM_MEMBER_GROUP;
use crate::repo::sync::outbox::{enqueue, OutboxEntity, OutboxOp};
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};

/// Stores a user-selected “Uncategorized” as `none`, distinct from `NULL` awaiting backfill.
pub const UNCATEGORIZED_BY_USER: &str = "none";

/// One logical app as the frontend sees it: the `app_groups` row plus its
/// members (assembled by [`list_groups`], not a column).
///
/// A group exists because one app shows up under several process names —
/// `Google Chrome` on macOS, `chrome.exe` on Windows, both just "Chrome" to the
/// user — so display name and category live here, not on the process name.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppGroup {
    /// The unique ID of the group (initially equal to the first process_name; remains unchanged after merges)
    pub id: String,
    /// Display name for the group (e.g., "VsCode")
    pub display_name: String,
    /// The category ID of the group (None = unclassified)
    pub category_id: Option<String>,
    /// Apps in the group Vec<AppGroupMember>(process_name + recent_secs + last_device_id)
    pub members: Vec<AppGroupMember>,
}

/// Details of a single process_name member within a group.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppGroupMember {
    pub process_name: String,
    /// The total duration (in seconds) of this member over the past 7 days,
    /// aggregated by process_name and summed across devices
    pub recent_secs: i64,
    /// The device ID where this member was last seen
    /// (take the one with the latest ended_at); UI uses it for column display
    pub last_device_id: Option<String>,
}

/// Data source for the app pairing table on the "Assign apps" page: returns
/// every live app group with its id, display name, category and process-name
/// members (one group per app, spanning its process names across platforms —
/// see [`AppGroup`]).
///
/// Each member carries two derived values: seconds of activity in the last 7
/// days summed across all devices (an activity signal for sorting and display,
/// not a usage statistic), and the id of the device that most recently
/// reported it (over all history, used to pick the device column it is drawn
/// in). Groups are ordered by their largest 7-day figure, descending; members
/// whose group no longer exists are dropped.
pub async fn list_groups(pool: &DbPool) -> Result<Vec<AppGroup>> {
    let groups = pool
        .0
        .call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT g.id, g.display_name, g.category_id
                     FROM app_groups g
                     WHERE g.deleted_at IS NULL",
                )
                .db()?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        // The UI treats only null as unassigned.
                        r.get::<_, Option<String>>(2)?
                            .filter(|c| c != UNCATEGORIZED_BY_USER),
                    ))
                })
                .db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.db()?);
            }

            // One row per live member: process_name and group_id come straight from
            // app_group_members; two more columns are derived from activities.
            //   recent_secs    — seconds this process was active in the last 7 days,
            //                    summed across ALL devices; 0 when there is none.
            //   last_device_id — device_id (an id, not a display name) of the most
            //                    recent activity over ALL history; NULL if the process
            //                    has no activity yet. The pairing table places the
            //                    member in that device's column, so a 7-day window
            //                    would leave long-idle apps with no column to land in.
            let mut mstmt = conn
                .prepare(
                    "SELECT m.process_name, m.group_id,
                            COALESCE(s.total_secs, 0)   AS recent_secs,
                            (SELECT a2.device_id
                               FROM activities a2
                               WHERE a2.process_name = m.process_name
                               ORDER BY datetime(a2.ended_at) DESC LIMIT 1) AS last_device_id
                     FROM app_group_members m
                     LEFT JOIN (
                       SELECT a.process_name,
                              SUM(a.duration_secs) AS total_secs
                       FROM activities a
                       WHERE a.local_date >= date('now','localtime','-7 days')
                       GROUP BY a.process_name
                     ) s ON s.process_name = m.process_name
                     WHERE m.deleted_at IS NULL",
                )
                .db()?;
            let mit = mstmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,         // process_name
                        r.get::<_, String>(1)?,         // group_id
                        r.get::<_, i64>(2)?,            // recent_secs
                        r.get::<_, Option<String>>(3)?, // last_device_id
                    ))
                })
                .db()?;
            let mut members: Vec<(String, String, i64, Option<String>)> = Vec::new();
            for r in mit {
                members.push(r.db()?);
            }
            Ok((out, members))
        })
        .await?;

    let (group_rows, member_rows) = groups;

    let mut groups: Vec<AppGroup> = group_rows
        .into_iter()
        .map(|(id, display_name, category_id)| AppGroup {
            id,
            display_name,
            category_id,
            members: Vec::new(), // Needed to be filled later with actual members
        })
        .collect();

    let mut groups_hash_map: HashMap<String, usize> = HashMap::new();
    for (idx, group) in groups.iter().enumerate() {
        groups_hash_map.insert(group.id.clone(), idx);
    }
    // Push members into their respective groups
    for (process_name, group_id, recent_secs, last_device_id) in member_rows {
        if let Some(&idx) = groups_hash_map.get(&group_id) {
            groups[idx].members.push(AppGroupMember {
                process_name,
                recent_secs,
                last_device_id,
            });
        }
        // A member whose group is missing is dropped silently (FK makes this
        // near-impossible; the test pins the behaviour).
    }

    // Most recently active groups first: by each group's largest recent_secs, descending.
    groups.sort_by_cached_key(|g| {
        Reverse(g.members.iter().map(|m| m.recent_secs).max().unwrap_or(0))
    });

    Ok(groups)
}

/// Soft-deletes an app group together with all its active members and enqueues
/// each row, so other devices apply the same deletion. Activity rows are untouched.
///
/// "Soft" means `deleted_at` is set and the row stays: sync carries deletions as
/// tombstoned upserts, so a physically removed row could never reach other
/// devices. The tombstones still hold `display_name` and `category_id`.
///
/// Only [`crate::repo::purge::purge`] calls this, as its last step after the app's
/// activities, screenshots and OCR text were physically removed.
///
/// This clears history, not settings: when the app is captured again, [`ensure_group`] uses the
/// rows left here to put it back in its old group. Its category, per-browser website rules,
/// manual merges and splits are all kept.
///
/// Idempotent: a repeat call matches zero rows and enqueues nothing. Members,
/// group and their outbox rows commit in one transaction.
pub async fn purge_with_members(pool: &DbPool, group_id: &str) -> Result<()> {
    let id = group_id.to_string();
    let updated_at = utc_now_rfc3339();
    pool.0
        .call(move |conn| {
            // 1. List all active members of the group
            let members: Vec<String> = {
                let mut stmt = conn
                    .prepare(
                        "SELECT process_name FROM app_group_members
                         WHERE group_id = ?1 AND deleted_at IS NULL",
                    )
                    .db()?;
                let rows = stmt
                    .query_map(rusqlite::params![id], |r| r.get::<_, String>(0))
                    .db()?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.db()?);
                }
                out
            };

            // 2. Delete each member softly, and enqueue to outbox so that
            //    the remote LWW also sees the deletion.
            //    `WHERE deleted_at IS NULL` ensures that if N=0 (already soft-deleted),
            //    it won't be enqueued again.
            let tx = conn.transaction().db()?;
            for m in &members {
                let n = tx
                    .execute(
                        "UPDATE app_group_members SET deleted_at = ?1, updated_at = ?1
                         WHERE process_name = ?2 AND deleted_at IS NULL",
                        rusqlite::params![updated_at, m],
                    )
                    .db()?;
                if n > 0 {
                    enqueue(
                        &tx,
                        OutboxOp::Upsert,
                        OutboxEntity::AppGroupMember,
                        m,
                        &serde_json::json!({ "processName": m }).to_string(),
                    )
                    .db()?;
                }
            }

            // 3. Soft-delete the group and enqueue to outbox.
            let n = tx
                .execute(
                    "UPDATE app_groups SET deleted_at = ?1, updated_at = ?1
                     WHERE id = ?2 AND deleted_at IS NULL",
                    rusqlite::params![updated_at, id],
                )
                .db()?;
            if n > 0 {
                enqueue(
                    &tx,
                    OutboxOp::Upsert,
                    OutboxEntity::AppGroup,
                    &id,
                    &serde_json::json!({ "groupId": id }).to_string(),
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Returns the all active process names in a group.
pub(crate) async fn active_member_names(pool: &DbPool, group_id: &str) -> Result<Vec<String>> {
    let id = group_id.to_string();
    let names = pool
        .0
        .call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT process_name FROM app_group_members
                     WHERE group_id = ?1 AND deleted_at IS NULL",
                )
                .db()?;
            let rows = stmt
                .query_map(rusqlite::params![id], |r| r.get::<_, String>(0))
                .db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.db()?);
            }
            Ok(out)
        })
        .await?;
    Ok(names)
}

/// Backend of the pairing page's drag: make `source_process_name` a member of
/// `target_group_id`. The member row's `group_id` changes, and the website rules
/// of the old group go along ([`move_browser_rules`]). Activities are untouched,
/// and the source's old solo group stays as a live empty group (`unmerge` puts
/// the process back).
/// Target missing or deleted → `InvalidInput`; already a member → no-op
/// (idempotent); member row missing or tombstoned → created / revived. The
/// change is queued for sync.
pub async fn merge(pool: &DbPool, source_process_name: &str, target_group_id: &str) -> Result<()> {
    let src = source_process_name.to_string();
    let tgt = target_group_id.to_string();
    let updated_at = utc_now_rfc3339();

    let outcome: std::result::Result<(), &'static str> = pool
        .0
        .call(move |conn| {
            let tgt_exists: bool = conn
                .query_row(
                    "SELECT 1 FROM app_groups WHERE id = ?1 AND deleted_at IS NULL",
                    rusqlite::params![tgt],
                    |_| Ok(true),
                )
                .optional()
                .db()?
                .unwrap_or(false);
            if !tgt_exists {
                return Ok(Err("target group does not exist or was deleted"));
            }

            // If the source process is already in the target group, no-op.
            let cur_group_id: Option<String> = conn
                .query_row(
                    "SELECT group_id FROM app_group_members
                     WHERE process_name = ?1 AND deleted_at IS NULL",
                    rusqlite::params![src],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .db()?;
            if cur_group_id.as_deref() == Some(tgt.as_str()) {
                return Ok(Ok(()));
            }

            // Move `src` into the target group and record the change for sync.
            // The write is a single upsert covering three states of `src`: no row
            // → insert; live in another group → repoint; tombstoned → repoint and
            // revive (reached when the pairing page is stale, or a peer's
            // tombstone was just pulled).
            let tx = conn.transaction().db()?;
            tx.execute(
                "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                 VALUES(?, ?, ?, NULL)
                 ON CONFLICT(process_name) DO UPDATE SET
                   group_id   = excluded.group_id,
                   updated_at = excluded.updated_at,
                   deleted_at = NULL",
                rusqlite::params![src, tgt, updated_at],
            )
            .db()?;

            enqueue(
                &tx,
                OutboxOp::Upsert,
                OutboxEntity::AppGroupMember,
                &src,
                &serde_json::json!({ "processName": src }).to_string(),
            )
            .db()?;

            // Carry over per-browser website rules from the previous group.
            if let Some(cur) = &cur_group_id {
                move_browser_rules(&tx, cur, &tgt, &updated_at).db()?;
            }

            tx.commit().db()?;

            Ok(Ok(()))
        })
        .await?;
    outcome.map_err(Error::InvalidInput)
}

/// Removes `process_name` from its current app group and moves it into its own
/// single-member group (ID from [`split_group_id`]).
///
/// The restored group inherits the category and website rules of the group it
/// came from, and is revived if it was soft-deleted. Does nothing if the process
/// has no active membership.
///
/// A group's anchor member (`group_id == process_name` or [`split_group_id`])
/// cannot be unmerged because it is already in its own group; unmerge the other
/// members instead, or move it into another group.
pub async fn unmerge(pool: &DbPool, process_name: &str) -> Result<()> {
    let p = process_name.to_string();
    let split_id = split_group_id(process_name);
    let updated_at = utc_now_rfc3339();

    let result = pool
        .0
        .call(move |conn| {
            // Current group and its category; the category seeds the restored solo
            // group so unmerging does not lose it.
            let cur: Option<(String, Option<String>)> = conn
                .query_row(
                    &format!(
                        "SELECT g.id, g.category_id
                         {FROM_MEMBER_GROUP}
                         WHERE gm.process_name = ?1 AND gm.deleted_at IS NULL"
                    ),
                    rusqlite::params![p],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()
                .db()?;
            let Some((cur_group, cur_cat)) = cur else {
                return Ok(Ok(()));
            };
            if cur_group == p || cur_group == split_id {
                return Ok(Err(
                    "cannot unmerge the process the group is named after; unmerge the other members, or move it into another group",
                ));
            }

            let tx = conn.transaction().db()?;
            restore_solo_group(&tx, &p, &split_id, cur_cat.as_deref(), &updated_at)?;
            copy_browser_rules(&tx, &cur_group, &split_id, &updated_at).db()?;
            tx.commit().db()?;
            Ok(Ok(()))
        })
        .await?;
    result.map_err(Error::InvalidInput)
}

/// Returns the single-member group ID that `process_name` moves into when split
/// out of its current group.
///
/// - If the process is in the cross-OS alias table
///   ([`lookup_canonical`](super::cross_os_aliases::lookup_canonical) returns `Some`),
///   returns `"{process_name}#split"` to distinguish it from its default group ID
///   (`process_name`). Startup [`pair_existing`](super::cross_os_aliases::pair_existing)
///   only merges default groups, so this prevents manually split processes from
///   being re-merged on restart.
/// - Otherwise returns `process_name`, reusing the empty original group left
///   behind on merge and avoiding duplicate groups with the same name.
fn split_group_id(process_name: &str) -> String {
    if super::cross_os_aliases::lookup_canonical(process_name).is_some() {
        format!("{process_name}#split")
    } else {
        process_name.to_string()
    }
}

/// Restores single-member group `group_id` and repoints `process_name` to it.
///
/// If the group does not exist, creates it with `process_name` as its default
/// display name. If it already exists, including as a soft-deleted row, keeps
/// its user-defined display name and updates only its category, timestamp, and
/// deletion state.
///
/// Both the group and member changes are queued for sync. Takes a transaction
/// rather than a connection so both rows and their outbox entries commit
/// atomically.
fn restore_solo_group(
    tx: &rusqlite::Transaction<'_>,
    process_name: &str,
    group_id: &str,
    category_id: Option<&str>,
    updated_at: &str,
) -> rusqlite::Result<()> {
    // `WHERE` on the conflict branch: a live group that already carries this
    // category is left alone, so its `updated_at` is not bumped for nothing.
    let n = tx.execute(
        "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
         VALUES(?, ?, ?, ?, NULL)
         ON CONFLICT(id) DO UPDATE SET
           category_id  = excluded.category_id,
           updated_at   = excluded.updated_at,
           deleted_at   = NULL
         WHERE app_groups.deleted_at IS NOT NULL
            OR app_groups.category_id IS NOT excluded.category_id",
        rusqlite::params![group_id, process_name, category_id, updated_at],
    )?;
    if n > 0 {
        enqueue(
            tx,
            OutboxOp::Upsert,
            OutboxEntity::AppGroup,
            group_id,
            &serde_json::json!({ "groupId": group_id }).to_string(),
        )?;
    }

    let n = tx.execute(
        "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
         VALUES(?, ?, ?, NULL)
         ON CONFLICT(process_name) DO UPDATE SET
           group_id   = excluded.group_id,
           updated_at = excluded.updated_at,
           deleted_at = NULL
         WHERE app_group_members.deleted_at IS NOT NULL
            OR app_group_members.group_id IS NOT excluded.group_id",
        rusqlite::params![process_name, group_id, updated_at],
    )?;
    if n > 0 {
        enqueue(
            tx,
            OutboxOp::Upsert,
            OutboxEntity::AppGroupMember,
            process_name,
            &serde_json::json!({ "processName": process_name }).to_string(),
        )?;
    }

    Ok(())
}

/// Renames a group: only its display name and timestamp change; category and
/// members are untouched. The change is queued for sync.
pub async fn rename(pool: &DbPool, group_id: &str, new_name: &str) -> Result<()> {
    let id = group_id.to_string();
    let name = new_name.to_string();
    let updated_at = utc_now_rfc3339();

    pool.0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            // `display_name IS NOT ?2` makes renaming to the current name a no-op.
            // `updated_at` arbitrates last-write-wins, so it has to mean "the content
            // changed", not "the row was written": bumping it for an unchanged name
            // would win the comparison against a peer that really did rename it.
            let n = tx
                .execute(
                    "UPDATE app_groups SET display_name = ?2, updated_at = ?3
                     WHERE id = ?1 AND display_name IS NOT ?2",
                    rusqlite::params![id, name, updated_at],
                )
                .db()?;
            if n > 0 {
                enqueue(
                    &tx,
                    OutboxOp::Upsert,
                    OutboxEntity::AppGroup,
                    &id,
                    &serde_json::json!({ "groupId": id }).to_string(),
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Backend of the category picker: set a group's category, `None` to clear it.
/// Only `app_groups.category_id` changes — the source of truth for classification;
/// stats pick it up through the member → group chain. Unknown or tombstoned
/// category ids are rejected with `InvalidInput`. The change is queued for sync.
pub async fn assign_category(
    pool: &DbPool,
    group_id: &str,
    category_id: Option<String>,
) -> Result<()> {
    let id = group_id.to_string();
    // "Unassigned" is stored as none; see [`UNCATEGORIZED_BY_USER`].
    let cat = category_id.unwrap_or_else(|| UNCATEGORIZED_BY_USER.to_string());
    let now = utc_now_rfc3339();

    // No foreign key on `app_groups.category_id`, so check the id here.
    if cat != UNCATEGORIZED_BY_USER {
        let c = cat.clone();
        let exists = pool
            .0
            .call(move |conn| {
                conn.query_row(
                    "SELECT 1 FROM categories WHERE id = ?1 AND deleted_at IS NULL",
                    rusqlite::params![c],
                    |_| Ok(()),
                )
                .optional()
                .db()
            })
            .await?
            .is_some();
        if !exists {
            return Err(Error::InvalidInput(
                "category does not exist or was deleted",
            ));
        }
    }

    pool.0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            // `category_id IS NOT ?2` makes re-assigning the same category a no-op,
            // clearing an already-cleared one included — `IS NOT` is NULL-safe, `!=`
            // is not. See `rename` for why an unchanged write must not bump
            // `updated_at`.
            let n = tx
                .execute(
                    "UPDATE app_groups SET category_id = ?2, updated_at = ?3
                     WHERE id = ?1 AND category_id IS NOT ?2",
                    rusqlite::params![id, cat, now],
                )
                .db()?;
            if n > 0 {
                enqueue(
                    &tx,
                    OutboxOp::Upsert,
                    OutboxEntity::AppGroup,
                    &id,
                    &serde_json::json!({ "groupId": id }).to_string(),
                )
                .db()?;
            }

            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Per-process entry point for category assignment: makes sure the process has
/// a group, then assigns the category to that group, so every member of the
/// group (its names on other platforms included) follows. Used by the
/// `assign_app_to_category` command.
pub async fn assign_category_for_process(
    pool: &DbPool,
    process_name: &str,
    category_id: Option<String>,
) -> Result<()> {
    ensure_group(pool, process_name).await?;
    let group_id = group_id_for(pool, process_name).await?;
    let Some(gid) = group_id else { return Ok(()) };
    assign_category(pool, &gid, category_id).await
}

/// The group `process_name` currently belongs to (live row); `None` if it has none.
pub async fn group_id_for(pool: &DbPool, process_name: &str) -> Result<Option<String>> {
    let p = process_name.to_string();
    let id = pool
        .0
        .call(move |conn| {
            let r = conn
                .query_row(
                    "SELECT group_id FROM app_group_members
                     WHERE process_name = ?1 AND deleted_at IS NULL",
                    rusqlite::params![p],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .db()?;
            Ok(r)
        })
        .await?;
    Ok(id)
}

/// Ensures `process_name` belongs to an active app group (no-op for empty or `"Unknown"`).
///
/// Categories live on app groups, so every process needs a group first:
/// - **Already in a group**: returns immediately without writing.
/// - **First seen**: goes into its default group. This is the shared group from the cross-OS
///   alias table when listed (e.g. `chrome.exe` → `Google Chrome`), otherwise a group of its own
///   named `process_name`.
/// - **Seen again after its data was deleted (soft-deleted)**: goes back to the group it was in
///   before, which keeps merges, splits, privacy and website rules. The only exception is an app
///   that was in a group of its own (not merged, not split) and not Private: it goes into its
///   default group. This way, a process newly added to the alias table is paired at once, and a
///   Private app is never moved into an alias group that is not Private.
///
/// When it writes, it creates a missing group with its built-in category, or revives a
/// soft-deleted group with its name and category unchanged, and queues the changes for sync.
pub async fn ensure_group(pool: &DbPool, process_name: &str) -> Result<()> {
    let p: String = process_name.to_string();
    if p.is_empty() || p == "Unknown" {
        return Ok(());
    }
    let now = utc_now_rfc3339();
    // Map cross-OS process aliases to one canonical group ID (e.g. `chrome.exe` -> `Google Chrome`).
    let canonical = super::cross_os_aliases::lookup_canonical(&p);
    let default_group = canonical.map(String::from).unwrap_or_else(|| p.clone());
    let display_name = canonical.unwrap_or(&p).to_string();
    // Built-in default category, applied only if the group is newly inserted below.
    let builtin_cat = super::builtin_categories::match_builtin_category(canonical.unwrap_or(&p));

    pool.0
        .call(move |conn| {
            let exists: bool = conn
                .query_row(
                    "SELECT 1 FROM app_group_members
                     WHERE process_name = ?1 AND deleted_at IS NULL",
                    rusqlite::params![p],
                    |_| Ok(true),
                )
                .optional()
                .db()?
                .unwrap_or(false);
            if exists {
                return Ok(());
            }
            let tx = conn.transaction().db()?;
            // Active members returned above, so a row found here was soft-deleted when the app's
            // data was deleted. Read the group it was in, and whether that group is Private.
            let before_delete: Option<(String, bool)> = tx
                .query_row(
                    "SELECT g.id, g.category_id IS ?2
                       FROM app_group_members m
                       JOIN app_groups g ON g.id = m.group_id
                      WHERE m.process_name = ?1",
                    rusqlite::params![p, PRIVATE_CATEGORY_ID],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .db()?;
            let group_id = match before_delete {
                // The group ID differs from the process name: the app was merged into another
                // group, paired with its alias group, or split out by hand (`#split`). It goes
                // back there, so its grouping and website rules are kept.
                Some((group, _)) if group != p => group,
                // The app was in a group of its own, set as Private: it also goes back. If the
                // process was added to the alias table later, the alias group may not be Private,
                // and the app would be recorded again.
                Some((group, true)) => group,
                // First seen, or in a group of its own that was not Private: the default group
                // (the alias group when listed, otherwise its own).
                _ => default_group,
            };
            // If the group exists, only revive a tombstone; leave name and category
            // alone, the user may have changed them.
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
                rusqlite::params![group_id, display_name, builtin_cat, now],
            )
            .db()?;
            enqueue(
                &tx,
                OutboxOp::Upsert,
                OutboxEntity::AppGroup,
                &group_id,
                &serde_json::json!({ "groupId": group_id }).to_string(),
            )
            .db()?;

            tx.execute(
                "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                 VALUES(?, ?, ?, NULL)
                 ON CONFLICT(process_name) DO UPDATE SET
                   group_id   = excluded.group_id,
                   updated_at = excluded.updated_at,
                   deleted_at = NULL",
                rusqlite::params![p, group_id, now],
            )
            .db()?;
            enqueue(
                &tx,
                OutboxOp::Upsert,
                OutboxEntity::AppGroupMember,
                &p,
                &serde_json::json!({ "processName": p }).to_string(),
            )
            .db()?;
            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::storage::SqliteResultExt;

    /// 测 [`purge_with_members`]：
    /// - 组 + 所有活着的成员全部软删；
    /// - 组和每个成员各入一条 outbox，对端才能拉到同样的删除；
    /// - 幂等：再调一次 outbox 不再增长。
    #[tokio::test]
    async fn purge_with_members_soft_deletes_group_members() {
        let pool = fresh_test_pool().await;
        seed_vscode_group(&pool).await;

        purge_with_members(&pool, "vscode").await.unwrap();

        // 组 + 两成员都被软删
        assert!(group_deleted(&pool, "vscode").await, "组本身应被软删");
        assert!(member_deleted(&pool, "Code").await, "成员 Code 应被软删");
        assert!(
            member_deleted(&pool, "Code.exe").await,
            "成员 Code.exe 应被软删"
        );

        // outbox：1 条 group + 2 条 member
        let outbox_after = outbox_summary(&pool).await;
        assert!(
            outbox_after.group_count == 1,
            "至少应有 1 条 app_group outbox"
        );
        assert_eq!(
            outbox_after.member_count, 2,
            "应有 2 条 app_group_member outbox"
        );

        // 幂等：再调一次，outbox 不应再增长
        let before = outbox_total(&pool).await;
        purge_with_members(&pool, "vscode").await.unwrap();
        let after = outbox_total(&pool).await;
        assert_eq!(before, after, "幂等：第二次调用不该写新 outbox");
    }

    async fn seed_vscode_group(pool: &DbPool) {
        pool.0
            .call(|conn| {
                let now = "2026-05-15T10:00:00Z";
                // 用裸 INSERT 绕开 ensure_group 的 cross_os_alias 规范化逻辑，
                // 测试想要的就是 group_id="vscode" + 两个 member。
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES('vscode', 'vscode', 'code', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('Code', 'vscode', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('Code.exe', 'vscode', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn group_deleted(pool: &DbPool, id: &str) -> bool {
        let id = id.to_string();
        pool.0
            .call(move |conn| {
                let v: Option<String> = conn
                    .query_row(
                        "SELECT deleted_at FROM app_groups WHERE id = ?1",
                        rusqlite::params![id],
                        |r| r.get(0),
                    )
                    .db()?;
                Ok(v.is_some())
            })
            .await
            .unwrap()
    }

    async fn member_deleted(pool: &DbPool, process_name: &str) -> bool {
        let pn = process_name.to_string();
        pool.0
            .call(move |conn| {
                let v: Option<String> = conn
                    .query_row(
                        "SELECT deleted_at FROM app_group_members WHERE process_name = ?1",
                        rusqlite::params![pn],
                        |r| r.get(0),
                    )
                    .db()?;
                Ok(v.is_some())
            })
            .await
            .unwrap()
    }

    struct OutboxSummary {
        group_count: i64,
        member_count: i64,
    }

    async fn outbox_summary(pool: &DbPool) -> OutboxSummary {
        pool.0
            .call(|conn| {
                let g: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM outbox_writes WHERE entity = 'app_group'",
                        [],
                        |r| r.get(0),
                    )
                    .db()?;
                let m: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM outbox_writes WHERE entity = 'app_group_member'",
                        [],
                        |r| r.get(0),
                    )
                    .db()?;
                Ok(OutboxSummary {
                    group_count: g,
                    member_count: m,
                })
            })
            .await
            .unwrap()
    }

    async fn outbox_total(pool: &DbPool) -> i64 {
        pool.0
            .call(|conn| {
                let n: i64 = conn
                    .query_row("SELECT COUNT(*) FROM outbox_writes", [], |r| r.get(0))
                    .db()?;
                Ok(n)
            })
            .await
            .unwrap()
    }

    /// 读某成员当前 active 的 group_id（deleted_at IS NULL）；无 active 行返回 None。
    async fn active_group_of(pool: &DbPool, process_name: &str) -> Option<String> {
        let pn = process_name.to_string();
        pool.0
            .call(move |conn| {
                let v = conn
                    .query_row(
                        "SELECT group_id FROM app_group_members
                         WHERE process_name = ?1 AND deleted_at IS NULL",
                        rusqlite::params![pn],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .db()?;
                Ok(v)
            })
            .await
            .unwrap()
    }

    /// 读 app_groups 一行的 (display_name, category_id, 是否软删)。
    async fn group_state(pool: &DbPool, id: &str) -> Option<(String, Option<String>, bool)> {
        let id = id.to_string();
        pool.0
            .call(move |conn| {
                let v = conn
                    .query_row(
                        "SELECT display_name, category_id, deleted_at IS NOT NULL
                         FROM app_groups WHERE id = ?1",
                        rusqlite::params![id],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, bool>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .db()?;
                Ok(v)
            })
            .await
            .unwrap()
    }

    /// 测 [`merge`]：
    /// - 成员改指向目标组，且只入一条 member outbox；
    /// - 已在目标组时再 merge 是纯 no-op，outbox 不增长；
    /// - 目标组已软删 → `InvalidInput`，成员留在原地。
    #[tokio::test]
    async fn merge_repoints_member_and_enqueues_outbox() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                let now = "2026-05-15T10:00:00Z";
                // 目标组 vscode；源 chrome.exe 在自己的单成员组里；
                // dead 是一个已软删的组，用来测「目标不存在」的拒绝。
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES('vscode', 'vscode', 'NULL', ?1, NULL),
                           ('dead',   'dead',   'NULL',  ?1, ?1),
                           ('chrome.exe', 'chrome.exe', 'NULL', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('chrome.exe', 'chrome.exe', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        merge(&pool, "chrome.exe", "vscode").await.unwrap();

        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some("vscode"),
            "merge 后成员应指向目标组"
        );
        // 裸 INSERT seed 不产生 outbox，所以这里的计数就是 merge 一次的净产出。
        let ob = outbox_summary(&pool).await;
        assert_eq!(
            ob.member_count, 1,
            "merge 应写 1 条 app_group_member outbox"
        );

        // 幂等：已经在目标组，再 merge 一次应是纯 no-op（不写 DB 也不写 outbox）
        let before = outbox_total(&pool).await;
        merge(&pool, "chrome.exe", "vscode").await.unwrap();
        assert_eq!(
            outbox_total(&pool).await,
            before,
            "同组重复 merge 不应产生新 outbox"
        );

        // 软删的目标组视同不存在：拒绝并且成员不动
        let err = merge(&pool, "chrome.exe", "dead").await.unwrap_err();
        assert!(
            matches!(err, Error::InvalidInput(_)),
            "目标组软删应返回 InvalidInput，实际: {err:?}"
        );
        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some("vscode"),
            "merge 失败后成员应停留在原组"
        );
    }

    /// 测 [`unmerge`] → [`restore_solo_group`]：
    /// - 单成员组已软删 → ON CONFLICT 复活，但**不**覆盖用户改过的 display_name
    /// - 复活时 category 跟随「拆出前所在组」的分类（用户拆开后分类不丢）
    /// - 单成员组从未存在 → 新建，display_name = process_name
    /// - 组和成员各入一条 outbox
    #[tokio::test]
    async fn unmerge_revives_solo_group_keeping_display_name_and_carrying_category() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                let now = "2026-05-15T10:00:00Z";
                // vscode 组（分类 code）里有 3 个成员；其中 Code.exe 以前拆出来过的组
                // 之前被软删过，且用户改过名（"我的编辑器"）、挂过旧分类 old-cat ——
                // 复活时名字必须保住，分类必须换成现组的 code。
                // Code.exe 在别名表里，拆出来的组 id 带 #split。
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES('vscode',         'vscode',     'code',    ?1, NULL),
                           ('Code.exe#split', '我的编辑器', 'old-cat', ?1, ?1)",
                    rusqlite::params![now],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('Code',     'vscode', ?1, NULL),
                           ('Code.exe', 'vscode', ?1, NULL),
                           ('OtherApp', 'vscode', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        // 1) 复活软删组的路径
        unmerge(&pool, "Code.exe").await.unwrap();

        let (name, cat, deleted) = group_state(&pool, "Code.exe#split").await.unwrap();
        assert!(!deleted, "软删的单成员组应被复活");
        assert_eq!(name, "我的编辑器", "复活不应覆盖用户改过的 display_name");
        assert_eq!(
            cat.as_deref(),
            Some("code"),
            "复活组应携带拆出前所在组（vscode）的分类，而非残留的 old-cat"
        );
        assert_eq!(
            active_group_of(&pool, "Code.exe").await.as_deref(),
            Some("Code.exe#split"),
            "成员应回到自己的单成员组"
        );
        let ob = outbox_summary(&pool).await;
        assert_eq!(ob.group_count, 1, "复活组应写 1 条 app_group outbox");
        assert_eq!(ob.member_count, 1, "成员改指向应写 1 条 member outbox");

        // 2) 单成员组从未存在 → 全新 INSERT，display_name 用 process_name 本身
        unmerge(&pool, "OtherApp").await.unwrap();
        let (name, cat, deleted) = group_state(&pool, "OtherApp").await.unwrap();
        assert!(!deleted);
        assert_eq!(
            name, "OtherApp",
            "新建单成员组 display_name 应为 process_name"
        );
        assert_eq!(cat.as_deref(), Some("code"), "新建组同样携带原组分类");
        assert_eq!(
            active_group_of(&pool, "OtherApp").await.as_deref(),
            Some("OtherApp")
        );

        // 3) 边界：process_name 没有 active member 行 → 静默 no-op，不写 outbox
        let before = outbox_total(&pool).await;
        unmerge(&pool, "从未出现过的进程").await.unwrap();
        assert_eq!(
            outbox_total(&pool).await,
            before,
            "未知 process_name 的 unmerge 应是 no-op"
        );
    }

    /// 还在用的浏览器规则，写成「网站 浏览器 分类」。
    async fn browser_rules(pool: &DbPool) -> Vec<String> {
        pool.0
            .call(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT host || ' ' || browser || ' ' || category_id FROM site_rules
                          WHERE browser <> '' AND deleted_at IS NULL ORDER BY 1",
                    )
                    .db()?;
                let rows = stmt
                    .query_map([], |r| r.get(0))
                    .db()?
                    .collect::<rusqlite::Result<Vec<String>>>()
                    .db()?;
                Ok(rows)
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

    async fn set_browser_rules(pool: &DbPool, rules: &[(&str, &str, &str)]) {
        for (host, browser, category) in rules {
            crate::repo::classification::site_rules::set_for_browser(pool, host, browser, category)
                .await
                .unwrap();
        }
    }

    /// 合并：原来那个浏览器的规则搬到目标组，同一网站两边都有时用目标组的；
    /// 目标组删掉过的规则不算有。搬动要同步，重复合并不再写。
    #[tokio::test]
    async fn merge_moves_browser_rules_and_keeps_the_targets() {
        let pool = fresh_test_pool().await;
        for app in ["MyBrowser", "Firefox"] {
            ensure_group(&pool, app).await.unwrap();
        }
        set_browser_rules(
            &pool,
            &[
                ("bank.example", "MyBrowser", "private"),
                ("google.com", "MyBrowser", "video"),
                ("google.com", "Firefox", "code"),
                ("github.com", "MyBrowser", "code"),
                ("github.com", "Firefox", "talk"),
            ],
        )
        .await;
        crate::repo::classification::site_rules::remove_for_browser(&pool, "github.com", "Firefox")
            .await
            .unwrap();
        let before = rule_outbox_count(&pool).await;

        merge(&pool, "MyBrowser", "Firefox").await.unwrap();

        assert_eq!(
            browser_rules(&pool).await,
            [
                "bank.example Firefox private",
                "github.com Firefox code",
                "google.com Firefox code",
            ]
        );
        let after = rule_outbox_count(&pool).await;
        assert!(after > before, "搬动要同步");
        merge(&pool, "MyBrowser", "Firefox").await.unwrap();
        assert_eq!(rule_outbox_count(&pool).await, after);
    }

    /// 原来的组还有别的成员：规则复制到目标组，原来的组自己的留着。
    #[tokio::test]
    async fn merge_keeps_the_rules_of_a_group_that_still_has_members() {
        let pool = fresh_test_pool().await;
        for app in ["chrome.exe", "Google Chrome", "Firefox"] {
            ensure_group(&pool, app).await.unwrap();
        }
        set_browser_rules(&pool, &[("google.com", "Google Chrome", "video")]).await;

        merge(&pool, "chrome.exe", "Firefox").await.unwrap();

        assert_eq!(
            browser_rules(&pool).await,
            ["google.com Firefox video", "google.com Google Chrome video"]
        );
    }

    /// 拆分：拆出来的浏览器复制一份规则，原来的组自己的留着。
    #[tokio::test]
    async fn unmerge_copies_browser_rules() {
        let pool = fresh_test_pool().await;
        for app in ["chrome.exe", "Google Chrome"] {
            ensure_group(&pool, app).await.unwrap();
        }
        set_browser_rules(&pool, &[("bank.example", "Google Chrome", "private")]).await;

        unmerge(&pool, "chrome.exe").await.unwrap();

        assert_eq!(
            browser_rules(&pool).await,
            [
                "bank.example Google Chrome private",
                "bank.example chrome.exe#split private",
            ]
        );
    }

    /// 测 [`list_groups`] 组装逻辑：
    /// - 成员指向软删组（组 SELECT 过滤掉了）→ 该成员静默丢弃，不 panic 不串组
    /// - recent_secs 只算近 7 天窗口，且跨设备按 process_name 求和
    /// - 组间排序按「组内最大 recent_secs」降序（不是求和、不是首成员）
    /// - last_device_id 取全历史 ended_at 最大的那条活动的设备
    #[tokio::test]
    async fn list_groups_drops_orphan_members_and_sorts_by_max_recent_secs() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                let now = "2026-05-15T10:00:00Z";
                // 组插入顺序故意与期望输出相反（beta 在前），排错了就会暴露。
                // zombie 是软删组：ghost 成员指向它 → list_groups 的组列表里没有它。
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES('beta',   'beta',   NULL, ?1, NULL),
                           ('alpha',  'alpha',  NULL, ?1, NULL),
                           ('empty',  'empty',  NULL, ?1, NULL),
                           ('zombie', 'zombie', NULL, ?1, ?1)",
                    rusqlite::params![now],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('b1',    'beta',   ?1, NULL),
                           ('a1',    'alpha',  ?1, NULL),
                           ('a2',    'alpha',  ?1, NULL),
                           ('ghost', 'zombie', ?1, NULL)",
                    rusqlite::params![now],
                )
                .db()?;
                // 活动数据（duration 单位秒）：
                //   a1: 60(mac, 2h前结束) + 40(win, 1h前结束) → recent 100，last_device=win
                //   a2: 200(mac) + 300(win) → 跨设备求和 500 → alpha 组内最大值
                //   b1: 300(今天) + 9999(30 天前，窗口外必须排除；若被计入 beta 会错排第一)
                //   ghost: 77777 → 即使很大也该整个被丢弃
                // 注意 alpha 的最大值来自第二个成员 a2 —— 若实现错拿首成员排序会暴露。
                conn.execute_batch(
                    "INSERT INTO activities(started_at, ended_at, duration_secs, local_date,
                                            local_hour, process_name, category_id, device_id)
                     VALUES
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-3 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        60, date('now','localtime'), 9, 'a1', 'work', 'mac'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 hours'),
                        40, date('now','localtime'), 10, 'a1', 'work', 'win'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-3 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        200, date('now','localtime'), 9, 'a2', 'work', 'mac'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 hours'),
                        300, date('now','localtime'), 10, 'a2', 'work', 'win'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 hours'),
                        300, date('now','localtime'), 10, 'b1', 'work', 'mac'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-30 days'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-30 days'),
                        9999, date('now','localtime','-30 days'), 10, 'b1', 'work', 'old-box'),
                       (strftime('%Y-%m-%dT%H:%M:%SZ','now','-2 hours'),
                        strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 hours'),
                        77777, date('now','localtime'), 10, 'ghost', 'work', 'mac');",
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        let groups = list_groups(&pool).await.unwrap();

        // 排序：alpha(max=500) > beta(max=300) > empty(max=0)；zombie 不出现
        let order: Vec<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(
            order,
            vec!["alpha", "beta", "empty"],
            "应按组内最大 recent_secs 降序，且软删组不出现"
        );

        // ghost 指向软删组 → 任何组里都不该出现（静默丢弃，而不是挂错组）
        assert!(
            groups
                .iter()
                .flat_map(|g| &g.members)
                .all(|m| m.process_name != "ghost"),
            "指向软删组的成员应被丢弃"
        );

        let alpha = &groups[0];
        let a1 = alpha
            .members
            .iter()
            .find(|m| m.process_name == "a1")
            .expect("alpha 应含成员 a1");
        let a2 = alpha
            .members
            .iter()
            .find(|m| m.process_name == "a2")
            .expect("alpha 应含成员 a2");
        assert_eq!(a1.recent_secs, 100, "a1 = 60 + 40");
        assert_eq!(a2.recent_secs, 500, "a2 跨设备求和 = 200 + 300");
        assert_eq!(
            a1.last_device_id.as_deref(),
            Some("win"),
            "last_device_id 应取 ended_at 最大那条活动的设备"
        );

        let beta = &groups[1];
        assert_eq!(beta.members.len(), 1);
        assert_eq!(
            beta.members[0].recent_secs, 300,
            "30 天前的 9999 秒在 7 天窗口外，必须被排除"
        );

        // 空组：members 为空但组仍在列表里（排最后）
        assert!(groups[2].members.is_empty(), "empty 组应无成员但仍返回");
    }

    /// 测 [`assign_category`] 的分类校验：分类不存在 → 返回 Err，
    /// 组的分类保持原值，outbox 不增长。
    #[tokio::test]
    async fn assign_category_rejects_unknown_category() {
        let pool = fresh_test_pool().await;
        seed_vscode_group(&pool).await;
        let outbox_before = outbox_total(&pool).await;

        let res = assign_category(&pool, "vscode", Some("no-such-cat".to_string())).await;
        assert!(
            matches!(res, Err(Error::InvalidInput(_))),
            "不存在的分类应让 assign_category 返回 InvalidInput，实际: {res:?}"
        );

        let group_cat: Option<String> = pool
            .0
            .call(|conn| {
                let c = conn
                    .query_row(
                        "SELECT category_id FROM app_groups WHERE id = 'vscode'",
                        [],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .db()?;
                Ok(c)
            })
            .await
            .unwrap();
        assert_eq!(
            group_cat.as_deref(),
            Some("code"),
            "回滚后组的 category_id 应保持原值"
        );
        assert_eq!(
            outbox_total(&pool).await,
            outbox_before,
            "回滚后 outbox 不应有新增行"
        );
    }

    /// 测 [`assign_category`] 的成功路径：设分类、清分类各改一次组行，
    /// 各入一条组 outbox。
    #[tokio::test]
    async fn assign_category_sets_and_clears_group_category() {
        let pool = fresh_test_pool().await;
        seed_vscode_group(&pool).await;

        assign_category(&pool, "vscode", Some("browse".to_string()))
            .await
            .unwrap();
        let (_, cat, deleted) = group_state(&pool, "vscode").await.unwrap();
        assert_eq!(cat.as_deref(), Some("browse"), "分类应改为 browse");
        assert!(!deleted);
        assert_eq!(
            outbox_summary(&pool).await.group_count,
            1,
            "设分类应入 1 条组 outbox"
        );

        assign_category(&pool, "vscode", None).await.unwrap();
        let (_, cat, _) = group_state(&pool, "vscode").await.unwrap();
        assert_eq!(
            cat.as_deref(),
            Some(UNCATEGORIZED_BY_USER),
            "选未分类应存成 none"
        );
        assert_eq!(
            outbox_summary(&pool).await.group_count,
            2,
            "清分类应再入 1 条组 outbox"
        );
    }

    /// 用户把按预设进了「游戏」的 Steam 改成未分类，
    /// 重启时的补分类不能再把它放回「游戏」。
    #[tokio::test]
    async fn backfill_keeps_uncategorized_chosen_by_user() {
        let pool = fresh_test_pool().await;
        seed_steam_in_game(&pool).await;

        assign_category(&pool, "steam", None).await.unwrap();
        let chosen = group_state(&pool, "steam").await.unwrap().1;

        let filled =
            crate::repo::classification::builtin_categories::backfill_builtin_categories(&pool)
                .await
                .unwrap();

        assert_eq!(filled, 0, "用户选的未分类不应被补分类");
        assert_eq!(
            group_state(&pool, "steam").await.unwrap().1,
            chosen,
            "补分类后应保持用户选的未分类"
        );
    }

    /// 规则指向的分类不在库里时（被用户删了，或迁移时因同名没建），
    /// 补分类跳过这个组，其他组照常补，整轮不报错。
    #[tokio::test]
    async fn backfill_skips_groups_whose_category_is_missing() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                // Figma → design（已软删）；Word → office（整行不存在）；Steam → game（还在）。
                conn.execute_batch(
                    "UPDATE categories SET deleted_at = '2026-05-15T10:00:00Z' WHERE id = 'design';
                     DELETE FROM categories WHERE id = 'office';
                     INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at) VALUES
                       ('figma', 'Figma', NULL, '2026-05-15T10:00:00Z', NULL),
                       ('word', 'Microsoft Word', NULL, '2026-05-15T10:00:00Z', NULL),
                       ('steam', 'Steam', NULL, '2026-05-15T10:00:00Z', NULL);",
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        let filled =
            crate::repo::classification::builtin_categories::backfill_builtin_categories(&pool)
                .await
                .unwrap();

        assert_eq!(filled, 1, "只有 Steam 能补上");
        assert_eq!(
            group_state(&pool, "steam").await.unwrap().1.as_deref(),
            Some("game"),
            "Steam 应补成 game"
        );
        assert_eq!(
            group_state(&pool, "figma").await.unwrap().1,
            None,
            "design 已删，Figma 不补"
        );
        assert_eq!(
            group_state(&pool, "word").await.unwrap().1,
            None,
            "office 不存在，Word 不补"
        );
    }

    /// 规则指向的分类已删除时，新建的组分类留空，以后还能被补分类处理。
    #[tokio::test]
    async fn ensure_group_leaves_category_empty_when_rule_category_is_deleted() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute(
                    "UPDATE categories SET deleted_at = '2026-05-15T10:00:00Z' WHERE id = 'design'",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        ensure_group(&pool, "Figma").await.unwrap();

        assert_eq!(
            group_state(&pool, "Figma").await.unwrap().1,
            None,
            "design 已删，Figma 的分类应留空"
        );
    }

    /// 用户选的未分类在库里是 none，返回给界面的是空值，前端只认 null。
    #[tokio::test]
    async fn list_groups_returns_user_uncategorized_as_none_value() {
        let pool = fresh_test_pool().await;
        seed_steam_in_game(&pool).await;
        assign_category(&pool, "steam", None).await.unwrap();

        let groups = list_groups(&pool).await.unwrap();
        let steam = groups.iter().find(|g| g.id == "steam").unwrap();
        assert_eq!(steam.category_id, None, "none 应返回成空值");
    }

    /// 造一个按预设进了「游戏」的 Steam 组（显示名能命中内置规则）。
    async fn seed_steam_in_game(pool: &DbPool) {
        pool.0
            .call(|conn| {
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES('steam', 'Steam', 'game', '2026-05-15T10:00:00Z', NULL)",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// 测 [`rename`]：只改显示名，分类不动，入 1 条组 outbox。
    #[tokio::test]
    async fn rename_updates_display_name_only() {
        let pool = fresh_test_pool().await;
        seed_vscode_group(&pool).await;

        rename(&pool, "vscode", "VS Code").await.unwrap();

        let (name, cat, deleted) = group_state(&pool, "vscode").await.unwrap();
        assert_eq!(name, "VS Code");
        assert_eq!(cat.as_deref(), Some("code"), "改名不该动分类");
        assert!(!deleted);
        assert_eq!(
            outbox_summary(&pool).await.group_count,
            1,
            "改名应入 1 条组 outbox"
        );
    }

    /// 测 [`unmerge`] 拒绝组名来源的那个成员：它要回的单成员组就是当前这个组，
    /// 没有落脚点。返回 `InvalidInput`，一行不动、outbox 不增长。
    #[tokio::test]
    async fn unmerge_rejects_the_member_the_group_is_named_after() {
        let pool = fresh_test_pool().await;
        seed_vscode_group(&pool).await;
        // seed 的组里没有和组同名的成员，补一个，它就是组名的来源
        pool.0
            .call(|conn| {
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                     VALUES('vscode', 'vscode', '2026-05-15T10:00:00Z', NULL)",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
        let before = outbox_total(&pool).await;

        let err = unmerge(&pool, "vscode").await.unwrap_err();
        assert!(
            matches!(err, Error::InvalidInput(_)),
            "组名来源的成员不能拆出，应返回 InvalidInput，实际: {err:?}"
        );

        for m in ["vscode", "Code", "Code.exe"] {
            assert_eq!(
                active_group_of(&pool, m).await.as_deref(),
                Some("vscode"),
                "拒绝后三个成员都应留在原组（尤其不能重演旧的「解散」行为）"
            );
        }
        assert_eq!(outbox_total(&pool).await, before, "拒绝不该写任何 outbox");
    }

    /// 已经拆出来的进程再点拆分：它就是自己那个组的来源，同样拒绝，不再建新组。
    #[tokio::test]
    async fn unmerge_rejects_a_process_already_split_out() {
        let pool = fresh_test_pool().await;
        for app in ["Google Chrome", "chrome.exe"] {
            ensure_group(&pool, app).await.unwrap();
        }
        unmerge(&pool, "chrome.exe").await.unwrap();
        let split = active_group_of(&pool, "chrome.exe").await.unwrap();
        let before = outbox_total(&pool).await;

        let err = unmerge(&pool, "chrome.exe").await.unwrap_err();

        assert!(matches!(err, Error::InvalidInput(_)), "实际: {err:?}");
        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some(split.as_str())
        );
        assert_eq!(outbox_total(&pool).await, before, "拒绝不该写任何 outbox");
    }

    // ───────────── ensure_group:抓屏入口 ─────────────

    /// 测 [`ensure_group`]：抓屏每 tick 调一次的入口，覆盖它的四条路径。
    /// - 陌生进程名 → 建组 + 成员，各入一条 outbox；
    /// - 再调一次 → 快速出口，零写入；
    /// - 成员被软删后再调 → 复活（删过的应用再被抓到会重新出现，出处就是这里）；
    /// - 别名表命中 → 组 id 用 canonical 名，分类按内置规则填上。
    #[tokio::test]
    async fn ensure_group_creates_revives_and_is_idempotent() {
        let pool = fresh_test_pool().await;

        // 1) 陌生进程名（别名表与内置规则都没有）→ 新建
        ensure_group(&pool, "UnlistedApp").await.unwrap();
        assert_eq!(
            group_state(&pool, "UnlistedApp").await.unwrap(),
            ("UnlistedApp".to_string(), None, false),
            "新建组的显示名用进程名本身，无内置分类命中时分类为空"
        );
        assert_eq!(
            active_group_of(&pool, "UnlistedApp").await.as_deref(),
            Some("UnlistedApp")
        );
        let ob = outbox_summary(&pool).await;
        assert_eq!(ob.group_count, 1, "建组应入 1 条组 outbox");
        assert_eq!(ob.member_count, 1, "建成员应入 1 条成员 outbox");

        // 2) 幂等：已有活着的成员行 → 快速出口，不写库不入队
        let before = outbox_total(&pool).await;
        ensure_group(&pool, "UnlistedApp").await.unwrap();
        assert_eq!(
            outbox_total(&pool).await,
            before,
            "已存在时应直接返回，不产生新 outbox"
        );

        // 3) 删过之后再被抓到 → 复活
        purge_with_members(&pool, "UnlistedApp").await.unwrap();
        assert!(
            group_deleted(&pool, "UnlistedApp").await && member_deleted(&pool, "UnlistedApp").await
        );
        let before = outbox_total(&pool).await;
        ensure_group(&pool, "UnlistedApp").await.unwrap();
        assert!(!group_deleted(&pool, "UnlistedApp").await, "组应被复活");
        assert_eq!(
            active_group_of(&pool, "UnlistedApp").await.as_deref(),
            Some("UnlistedApp"),
            "成员行应被复活并指回自己的组"
        );
        assert_eq!(
            outbox_total(&pool).await - before,
            2,
            "复活应入组 + 成员各一条 outbox"
        );

        // 4) 别名表命中 → 组 id 是 canonical 名，不是进程名本身；
        //    分类按 canonical 名查内置规则
        ensure_group(&pool, "chrome.exe").await.unwrap();
        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some("Google Chrome"),
            "别名应直接进 canonical 组"
        );
        let (name, cat, _) = group_state(&pool, "Google Chrome").await.unwrap();
        assert_eq!(name, "Google Chrome", "组的显示名用 canonical 名");
        assert_eq!(
            cat.as_deref(),
            Some("browse"),
            "内置分类按 canonical 名查，别名也能拿到"
        );
    }

    /// 别名表还没收录 `chrome.exe` 时留下的数据：它自己一组，分类是 `category`，已经删除。
    async fn seed_deleted_solo_chrome(pool: &DbPool, category: &'static str) {
        pool.0
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at)
                     VALUES('chrome.exe', 'chrome.exe', ?1, '2026-05-15T10:00:00Z')",
                    [category],
                )
                .db()?;
                conn.execute(
                    "INSERT INTO app_group_members(process_name, group_id, updated_at)
                     VALUES('chrome.exe', 'chrome.exe', '2026-05-15T10:00:00Z')",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
        purge_with_members(pool, "chrome.exe").await.unwrap();
    }

    /// 单独一组、设成隐私的应用，后来才被别名表收录：删除后再出现，回到自己的隐私组，
    /// 不进别名组。和启动时的配对一致：配对也不动隐私的应用。
    #[tokio::test]
    async fn ensure_group_returns_a_private_solo_app_to_its_own_group() {
        let pool = fresh_test_pool().await;
        seed_deleted_solo_chrome(&pool, "private").await;

        ensure_group(&pool, "chrome.exe").await.unwrap();

        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some("chrome.exe")
        );
    }

    /// 同上，但不是隐私的：直接进别名组，不用等下次启动配对。
    #[tokio::test]
    async fn ensure_group_pairs_a_deleted_solo_app_with_its_alias_group() {
        let pool = fresh_test_pool().await;
        seed_deleted_solo_chrome(&pool, "browse").await;

        ensure_group(&pool, "chrome.exe").await.unwrap();

        assert_eq!(
            active_group_of(&pool, "chrome.exe").await.as_deref(),
            Some("Google Chrome")
        );
    }
}
