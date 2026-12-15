//! Outbox + sync_cursor 的低层 SQL 操作。push/pull 路径共用。

use rusqlite::OptionalExtension;

use crate::error::Result;
use crate::storage::{DbPool, SqliteResultExt};

/// A missing row is a cursor that has not started yet: 1970. Any other failure
/// is an error; read as 1970, it would make pull merge every cloud file again.
pub(super) async fn read_cursor(pool: &DbPool, entity: &str) -> Result<String> {
    let entity = entity.to_string();
    let cursor: Option<String> = pool
        .0
        .call(move |conn| {
            conn.query_row(
                "SELECT last_pulled_at FROM sync_cursor WHERE entity = ?",
                [&entity],
                |r| r.get(0),
            )
            .optional()
            .db()
        })
        .await?;
    Ok(cursor.unwrap_or_else(|| "1970-01-01T00:00:00Z".into()))
}

pub(super) async fn write_cursor(pool: &DbPool, entity: &str, value: &str) -> Result<()> {
    let entity = entity.to_string();
    let value = value.to_string();
    pool.0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO sync_cursor(entity, last_pulled_at) VALUES(?, ?)
                 ON CONFLICT(entity) DO UPDATE SET last_pulled_at = excluded.last_pulled_at",
                rusqlite::params![entity, value],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::fresh_test_pool;

    /// `read_cursor` 在 sync_cursor 表无对应行时返回 epoch 默认值。
    #[tokio::test]
    async fn read_cursor_defaults_to_epoch_when_missing() {
        let pool = fresh_test_pool().await;
        let cursor = read_cursor(&pool, "drive_files").await.unwrap();
        assert_eq!(cursor, "1970-01-01T00:00:00Z");
    }

    /// 读游标时数据库出错要报错，不能当成「没有游标」从 1970 开始：那样下一轮会把云上
    /// 的文件全部重新合并，清空过的数据会跟着回来。
    #[tokio::test]
    async fn read_cursor_reports_a_database_error() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute("DROP TABLE sync_cursor", []).db()?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(read_cursor(&pool, "drive_files").await.is_err());
    }

    /// `write_cursor` UPSERT：第二次写覆盖第一次的值。
    #[tokio::test]
    async fn write_cursor_upserts_value() {
        let pool = fresh_test_pool().await;
        write_cursor(&pool, "drive_files", "2026-05-15T10:00:00Z")
            .await
            .unwrap();
        assert_eq!(
            read_cursor(&pool, "drive_files").await.unwrap(),
            "2026-05-15T10:00:00Z"
        );
        write_cursor(&pool, "drive_files", "2026-05-16T11:00:00Z")
            .await
            .unwrap();
        assert_eq!(
            read_cursor(&pool, "drive_files").await.unwrap(),
            "2026-05-16T11:00:00Z"
        );
    }
}
