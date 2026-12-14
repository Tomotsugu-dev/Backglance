//! Shared last-write-wins (LWW) merge helpers: parsing payload rows, comparing
//! `updated_at` timestamps, and applying records in per-row transactions.

use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::storage::{DbPool, SqliteResultExt};

/// Deserializes a JSON-array sync file into rows of `T`.
///
/// Returns an error if the top-level body is not a JSON array. Individual
/// elements that fail to deserialize into `T` are logged and permanently
/// dropped so one bad row cannot stall the whole file.
pub(super) fn parse_rows<T: serde::de::DeserializeOwned>(
    kind: &'static str,
    body: &[u8],
) -> Result<Vec<T>> {
    let arr: Vec<Value> =
        serde_json::from_slice(body).map_err(|e| Error::SyncParse { kind, source: e })?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, v) in arr.into_iter().enumerate() {
        match serde_json::from_value::<T>(v) {
            Ok(row) => out.push(row),
            Err(e) => log::warn!("{kind}: row {idx} dropped, does not parse: {e}"),
        }
    }
    Ok(out)
}

/// Returns `true` if no local row exists or `new` is strictly newer than the
/// local `updated_at` returned by `select_updated_at_sql`.
///
/// Timestamps are fixed-format UTC RFC3339 strings, so lexicographical
/// comparison matches chronological order. Ties favor the local row (`>`) so
/// two peers do not overwrite each other in circles.
pub(super) fn is_remote_newer<P: rusqlite::Params>(
    conn: &rusqlite::Connection,
    select_updated_at_sql: &str,
    key: P,
    new: &str,
) -> rusqlite::Result<bool> {
    let cur: Option<String> = conn
        .query_row(select_updated_at_sql, key, |r| r.get(0))
        .optional()?;
    Ok(match cur {
        None => true,
        Some(c) => new > c.as_str(),
    })
}

/// Parses a JSON-array payload via [`parse_rows`] and applies each row in its
/// own SQLite transaction.
///
/// Running one transaction per row ensures a partial failure leaves nothing
/// committed; otherwise `updated_at` could advance while related writes fail,
/// causing later pulls to skip the row permanently. Timestamp comparison
/// (last-write-wins) is up to `apply` (typically via [`is_remote_newer`]).
///
/// Rows for which `pk_for_log` returns `None` are skipped. `apply` must be
/// `Copy + Send + Sync + 'static` because it is sent to the database thread
/// once per row.
pub(super) async fn merge_lww_simple<T, F>(
    pool: &DbPool,
    entity: &'static str,
    body: &[u8],
    pk_for_log: impl Fn(&T) -> Option<String>,
    apply: F,
) -> Result<()>
where
    T: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(&rusqlite::Transaction, T) -> rusqlite::Result<()> + Send + Sync + Copy + 'static,
{
    let rows: Vec<T> = parse_rows(entity, body)?;
    for row in rows {
        let Some(label) = pk_for_log(&row) else {
            continue;
        };
        let res = pool
            .0
            .call(move |conn| {
                let tx = conn.transaction().db()?;
                apply(&tx, row).db()?;
                tx.commit().db()
            })
            .await;
        if let Err(e) = res {
            log::warn!("{entity} {label}: merge failed: {e}");
        }
    }
    Ok(())
}
