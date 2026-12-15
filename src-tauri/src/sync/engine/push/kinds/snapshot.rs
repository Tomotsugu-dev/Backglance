//! Shared helper for whole-table snapshot sync files (such as categories,
//! super-categories, site rules, app groups, and app icons), where a single
//! cloud file holds every row of a table as a JSON array.

use crate::error::Result;
use crate::storage::{DbPool, SqliteResultExt};

/// Executes the parameterless query `sql` against `pool`, maps each SQLite row
/// to a payload `T` with `map`, and serializes the resulting rows as a JSON
/// array (`Vec<u8>`).
pub(super) async fn build_table_rows<T, F>(pool: &DbPool, sql: &str, map: F) -> Result<Vec<u8>>
where
    T: serde::Serialize + Send + 'static,
    F: Fn(&rusqlite::Row) -> rusqlite::Result<T> + Send + Sync + 'static,
{
    // Own the SQL string so it can move into the `'static` database closure.
    let sql = sql.to_string();
    let rows: Vec<T> = pool
        .0
        .call(move |conn| {
            let mut stmt = conn.prepare(&sql).db()?;
            let rows = stmt
                .query_map([], |r| map(r))
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(rows)
        })
        .await?;
    Ok(serde_json::to_vec(&rows)?)
}
