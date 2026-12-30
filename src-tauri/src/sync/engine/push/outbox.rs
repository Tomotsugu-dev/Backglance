//! Outbox push: finds which cloud files are dirty from a batch of outbox rows,
//! uploads these files, then deletes their rows.

use std::collections::BTreeMap;

use serde_json::Value;

use super::PushRound;
use crate::error::{Error, Result};
use crate::repo::sync::outbox::{self, OutboxEntity, OutboxRow};
use crate::storage::utc_now_rfc3339;
use crate::sync::cloud::FailureKind;
use crate::sync::engine::enabled_datasets;
use crate::sync::file_name::FileKind;

const PUSH_BATCH_SIZE: usize = 200;

/// The round ends after this many files in a row fail to upload.
///
/// One failure may come from the file itself. Several in a row usually come from the server,
/// and more uploads only waste requests. For example, Nutstore answers 403 for every file
/// once the account has used up its traffic.
const MAX_CONSECUTIVE_FAILURES: usize = 3;

impl PushRound<'_> {
    /// Reads a batch of due outbox rows, uploads each dirty file, and returns
    /// the number of rows removed (uploaded or dropped). If any file fails,
    /// succeeded rows are still deleted and the last error is returned.
    pub(super) async fn push_outbox(&self) -> Result<usize> {
        let inner = self.inner;
        let cloud = self.cloud;
        // When screen memory sync is on but the memory database cannot be used, keep the memory
        // rows in the outbox until the database works again. Do not read them now: they would fill
        // the batch and hold back the other rows
        let keep_memory = self.settings.sync_screen_memory && self.mem.is_none();
        let rows = outbox::read_due(&inner.pool, PUSH_BATCH_SIZE, keep_memory).await?;
        if rows.is_empty() {
            return Ok(0);
        }

        let (mut files, mut dropped_ids) = dirty_files(&rows);
        let enabled = enabled_datasets(&self.settings, self.mem.is_some());
        files.retain(|kind, ids| {
            let on = enabled.contains(&kind.dataset());
            if !on {
                dropped_ids.append(ids);
            }
            on
        });
        // Drop the rows that will not be uploaded: rows nothing recognizes, and rows of
        // a dataset that is switched off. Kept, they would be read again every round,
        // take places in each batch, and keep "pending" on the Devices page from going
        // down.
        if !dropped_ids.is_empty() {
            outbox::delete(&inner.pool, &dropped_ids).await?;
        }
        let dropped = dropped_ids.len();
        if files.is_empty() {
            return Ok(dropped);
        }

        if inner.self_id.is_empty() {
            log::debug!("sync push skipped: self_id is empty (device not initialized)");
            return Ok(dropped);
        }
        let mut uploaded = 0;
        let mut failed_ids: Vec<i64> = Vec::new();
        let mut last_err: Option<Error> = None;
        let mut consecutive_failures = 0;

        for (kind, ids) in files {
            let name = self.file_name(&kind);
            let content = match self.build_content(&kind).await {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("failed to build or seal {}: {e}", name);
                    failed_ids.extend(&ids);
                    last_err = Some(e);
                    continue;
                }
            };
            let upsert_res = cloud.upsert_by_name(&name, &content).await;
            match upsert_res {
                Ok(_) => {
                    // Delete the rows of each file right after its upload, not after
                    // the whole batch: the re-upload progress is counted from the
                    // rows left, and if the app quits halfway, the files already
                    // uploaded are not uploaded again.
                    outbox::delete(&inner.pool, &ids).await?;
                    uploaded += ids.len();
                    consecutive_failures = 0;
                }
                Err(e) => {
                    log::warn!("failed to upload {}: {e}", name);
                    failed_ids.extend(&ids);
                    consecutive_failures += 1;
                    // A failure the user has to fix (out of space, expired account,
                    // invalid credential) stops the other files too: end the round
                    // here instead of sending requests that will fail. So does a
                    // server that asks us to slow down (ServerBusy).
                    let stop = cloud.failure_kind(&e) != FailureKind::Transient
                        || consecutive_failures == MAX_CONSECUTIVE_FAILURES;
                    last_err = Some(e);
                    if stop {
                        break;
                    }
                }
            }
        }

        if uploaded > 0 {
            let mut s = inner.status.write().await;
            s.last_pushed_at = Some(utc_now_rfc3339());
            s.last_error = None;
        }

        if let Some(e) = last_err {
            // Only a Transient failure counts one more failure on these rows and
            // delays their next try. Any other failure leaves the rows as they
            // are: once the problem is fixed, the next round uploads them.
            if cloud.failure_kind(&e) == FailureKind::Transient {
                outbox::bump_retry(&inner.pool, &failed_ids, &e.to_string()).await?;
            }
            return Err(e);
        }

        log::info!("sync push done, dequeued {uploaded} outbox rows");
        Ok(uploaded + dropped)
    }
}

/// Identifies which cloud files are marked dirty by `rows` (local data has
/// changed, while the cloud file has not been updated yet). Multiple rows
/// pointing to the same file are collapsed into a single entry.
///
/// Returns `(files, unknown_ids)`:
/// - `files`: each dirty [`FileKind`] mapped to the outbox row IDs that marked it.
/// - `unknown_ids`: row IDs that cannot be mapped to any file.
///
/// Callers must delete `unknown_ids` from `sync_outbox`. Batches are read from
/// the lowest `id` with a fixed limit, so leaving unmapped rows behind would
/// read them first every round and crowd out later rows.
fn dirty_files(rows: &[OutboxRow]) -> (BTreeMap<FileKind, Vec<i64>>, Vec<i64>) {
    // Files upload in the order of this map. A `HashMap` has a different order on
    // every run, so a failure could not be reproduced.
    let mut files: BTreeMap<FileKind, Vec<i64>> = BTreeMap::new();
    let mut unknown_ids: Vec<i64> = Vec::new();
    for row in rows {
        match from_outbox(row) {
            Some(kind) => files.entry(kind).or_default().push(row.id),
            None => unknown_ids.push(row.id),
        }
    }
    (files, unknown_ids)
}

/// Returns the file that `row` marks dirty, or `None` when its entity is
/// unknown or an activity or memory row has no usable `localDate`.
fn from_outbox(row: &OutboxRow) -> Option<FileKind> {
    let Some(entity) = OutboxEntity::parse(&row.entity) else {
        log::warn!("outbox row {} entity 未知: {}", row.id, row.entity);
        return None;
    };
    let kind = match entity {
        OutboxEntity::Activity => FileKind::Activities(local_date(row)?),
        OutboxEntity::Memory => FileKind::Memory(local_date(row)?),
        OutboxEntity::Category => FileKind::Categories,
        OutboxEntity::SuperCategory => FileKind::SuperCategories,
        OutboxEntity::SiteRule => FileKind::SiteRules,
        OutboxEntity::Device => FileKind::DeviceMeta,
        OutboxEntity::AppIcon => FileKind::AppIcons,
        OutboxEntity::AppGroup => FileKind::AppGroups,
        OutboxEntity::AppGroupMember => FileKind::AppGroupMembers,
    };
    Some(kind)
}

/// Reads which day a day-file row points to: the `localDate` in its payload.
fn local_date(row: &OutboxRow) -> Option<chrono::NaiveDate> {
    let date = serde_json::from_str::<Value>(&row.payload)
        .ok()
        .and_then(|p| p.get("localDate")?.as_str()?.parse().ok());
    if date.is_none() {
        log::warn!("outbox row {} has no usable localDate", row.id);
    }
    date
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测 [`dirty_files`]：同一 local_date 的 5 条 outbox 应塌成 1 个
    /// `FileKind::Activities(date)` 键，5 个 row id 全部进 value。
    /// 防"push 把同一天 ndjson 重写 5 次"的回归（早期 bug 引起 Drive quota 抖动）。
    #[test]
    fn dirty_files_collapses_same_local_date() {
        let make_row = |id: i64, date: &str| OutboxRow {
            id,
            entity: "activity".into(),
            payload: serde_json::json!({ "localDate": date }).to_string(),
        };
        let rows = vec![
            make_row(1, "2026-05-15"),
            make_row(2, "2026-05-15"),
            make_row(3, "2026-05-15"),
            make_row(4, "2026-05-15"),
            make_row(5, "2026-05-15"),
        ];
        let (files, unknown_ids) = dirty_files(&rows);

        assert_eq!(files.len(), 1, "5 行同一 local_date 应只产生 1 个 FileKind");
        assert!(unknown_ids.is_empty(), "合法行不应进 unknown_ids");
        let ids = files
            .get(&FileKind::Activities("2026-05-15".parse().unwrap()))
            .expect("Activities key should exist");
        let mut ids = ids.clone();
        ids.sort();
        assert_eq!(
            ids,
            vec![1, 2, 3, 4, 5],
            "所有 5 个 outbox row id 都应进入 value"
        );
    }

    /// 不同 local_date 的 outbox 行应进入不同的 FileKind 桶。
    #[test]
    fn dirty_files_splits_different_local_dates() {
        let make_row = |id: i64, date: &str| OutboxRow {
            id,
            entity: "activity".into(),
            payload: serde_json::json!({ "localDate": date }).to_string(),
        };
        let rows = vec![
            make_row(1, "2026-05-15"),
            make_row(2, "2026-05-16"),
            make_row(3, "2026-05-15"),
        ];
        let (files, unknown_ids) = dirty_files(&rows);
        assert_eq!(files.len(), 2);
        assert!(unknown_ids.is_empty(), "合法行不应进 unknown_ids");
        let mut d1 = files
            .get(&FileKind::Activities("2026-05-15".parse().unwrap()))
            .unwrap()
            .clone();
        d1.sort();
        assert_eq!(d1, vec![1, 3]);
        let d2 = files
            .get(&FileKind::Activities("2026-05-16".parse().unwrap()))
            .unwrap()
            .clone();
        assert_eq!(d2, vec![2]);
    }

    /// 每种 outbox 行都要找得到它要重写的文件。找不到的行会被当成认不出的删掉，改动就丢了。
    #[test]
    fn every_outbox_entity_maps_to_a_file_kind() {
        for entity in OutboxEntity::ALL {
            let row = OutboxRow {
                id: 1,
                entity: entity.as_str().into(),
                payload: serde_json::json!({ "localDate": "2026-05-15" }).to_string(),
            };
            assert!(from_outbox(&row).is_some(), "{entity:?} 没有对应的文件");
        }
    }

    #[test]
    fn dirty_files_routes_super_category() {
        let rows = vec![OutboxRow {
            id: 1,
            entity: "super_category".into(),
            payload: "{}".into(),
        }];
        let (files, bad) = dirty_files(&rows);
        assert!(bad.is_empty());
        assert_eq!(files.get(&FileKind::SuperCategories), Some(&vec![1]));
    }
}
