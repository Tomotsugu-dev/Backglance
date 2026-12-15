//! Determines which cloud files are dirty from a batch of outbox rows.

use std::collections::HashMap;

use serde_json::Value;

use crate::repo::outbox::OutboxEntity;
use crate::sync::engine::io::OutboxRow;
use crate::sync::file_name::FileKind;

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
pub(super) fn dirty_files(rows: &[OutboxRow]) -> (HashMap<FileKind, Vec<i64>>, Vec<i64>) {
    let mut files: HashMap<FileKind, Vec<i64>> = HashMap::new();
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
