//! `sync_cursor` 表：按名字存同步进度，包括拉取游标、推送指纹和 WebDAV 书签。

use rusqlite::OptionalExtension;

use crate::error::Result;
use crate::storage::{DbPool, SqliteResultExt};

/// Return the `last_pulled_at` value associated with the given key from the `sync_cursor` table.
/// Returns `None` if the key does not exist.
pub async fn read(pool: &DbPool, key: &str) -> Result<Option<String>> {
    let key = key.to_string();
    Ok(pool
        .0
        .call(move |conn| {
            conn.query_row(
                "SELECT last_pulled_at FROM sync_cursor WHERE entity = ?1",
                [&key],
                |r| r.get(0),
            )
            .optional()
            .db()
        })
        .await?)
}

/// A missing row is a cursor that has not started yet: 1970. Any other failure
/// is an error; read as 1970, it would make pull merge every cloud file again.
pub async fn read_or_epoch(pool: &DbPool, key: &str) -> Result<String> {
    let value = read(pool, key).await?;
    Ok(value.unwrap_or_else(|| "1970-01-01T00:00:00Z".into()))
}

/// Writes the given value associated with the given key to the `sync_cursor` table.
/// If the key already exists, its value is updated.
pub async fn write(pool: &DbPool, key: &str, value: &str) -> Result<()> {
    let key = key.to_string();
    let value = value.to_string();
    pool.0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO sync_cursor(entity, last_pulled_at) VALUES(?1, ?2)
                 ON CONFLICT(entity) DO UPDATE SET last_pulled_at = excluded.last_pulled_at",
                rusqlite::params![key, value],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Writes (or updates) `key` and deletes all rows whose key starts with `obsolete_prefix` in a
/// single transaction.
pub async fn write_and_delete_prefix(
    pool: &DbPool,
    key: &str,
    value: &str,
    obsolete_prefix: &str,
) -> Result<()> {
    let key = key.to_string();
    let value = value.to_string();
    let prefix = obsolete_prefix.to_string();
    pool.0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            tx.execute(
                "INSERT INTO sync_cursor(entity, last_pulled_at) VALUES(?1, ?2)
                 ON CONFLICT(entity) DO UPDATE SET last_pulled_at = excluded.last_pulled_at",
                rusqlite::params![key, value],
            )
            .db()?;
            // Use `substr` for literal prefix matching so `_` or `%` in `obsolete_prefix` are not
            // interpreted as `LIKE` wildcards.
            tx.execute(
                "DELETE FROM sync_cursor WHERE substr(entity, 1, length(?1)) = ?1",
                [&prefix],
            )
            .db()?;
            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// 删掉这个名字的一行。本来就没有也算成功。
pub async fn delete(pool: &DbPool, key: &str) -> Result<()> {
    let key = key.to_string();
    pool.0
        .call(move |conn| {
            conn.execute("DELETE FROM sync_cursor WHERE entity = ?1", [&key])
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

    /// 没有这一行：`read` 返回 `None`，`read_or_epoch` 返回 1970 年。
    #[tokio::test]
    async fn a_missing_row_reads_as_none_or_epoch() {
        let pool = fresh_test_pool().await;
        assert_eq!(read(&pool, "drive_files").await.unwrap(), None);
        let cursor = read_or_epoch(&pool, "drive_files").await.unwrap();
        assert_eq!(cursor, "1970-01-01T00:00:00Z");
    }

    /// 读游标时数据库出错要报错，不能当成「没有游标」从 1970 开始：那样下一轮会把云上
    /// 的文件全部重新合并，清空过的数据会跟着回来。
    #[tokio::test]
    async fn read_or_epoch_reports_a_database_error() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute("DROP TABLE sync_cursor", []).db()?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(read_or_epoch(&pool, "drive_files").await.is_err());
    }

    /// `write` UPSERT：第二次写覆盖第一次的值。
    #[tokio::test]
    async fn write_upserts_value() {
        let pool = fresh_test_pool().await;
        write(&pool, "drive_files", "2026-05-15T10:00:00Z")
            .await
            .unwrap();
        assert_eq!(
            read_or_epoch(&pool, "drive_files").await.unwrap(),
            "2026-05-15T10:00:00Z"
        );
        write(&pool, "drive_files", "2026-05-16T11:00:00Z")
            .await
            .unwrap();
        assert_eq!(
            read_or_epoch(&pool, "drive_files").await.unwrap(),
            "2026-05-16T11:00:00Z"
        );
    }

    /// `write_and_delete_prefix` 写一行、删掉这个前缀的行；别的服务器的行还在。
    #[tokio::test]
    async fn write_and_delete_prefix_keeps_other_servers() {
        let pool = fresh_test_pool().await;
        for name in [
            "webdav.a.pull.core",
            "webdav.a.pull.chat",
            "webdav.b.pull.core",
        ] {
            write(&pool, name, "x").await.unwrap();
        }
        write_and_delete_prefix(&pool, "webdav.a.peer.1", "{}", "webdav.a.pull.")
            .await
            .unwrap();
        for (name, expected) in [
            ("webdav.a.peer.1", Some("{}")),
            ("webdav.a.pull.core", None),
            ("webdav.a.pull.chat", None),
            ("webdav.b.pull.core", Some("x")),
        ] {
            let value = read(&pool, name).await.unwrap();
            assert_eq!(value.as_deref(), expected, "{name}");
        }
    }

    /// `delete` 只删这个名字的一行，别的行还在；再删一次也不报错。
    #[tokio::test]
    async fn delete_removes_only_the_given_row() {
        let pool = fresh_test_pool().await;
        write(&pool, "push.chat", "a").await.unwrap();
        write(&pool, "push.memory", "b").await.unwrap();
        delete(&pool, "push.chat").await.unwrap();
        delete(&pool, "push.chat").await.unwrap();
        assert_eq!(read(&pool, "push.chat").await.unwrap(), None);
        let kept = read(&pool, "push.memory").await.unwrap();
        assert_eq!(kept.as_deref(), Some("b"));
    }
}
