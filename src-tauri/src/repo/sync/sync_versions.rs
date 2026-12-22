//! 别的设备上传的同步版本（ADR-0024）：本机据此判断自己是不是落后了。

use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::error::Result;
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::payload::{VersionPayload, SYNC_VERSION};

/// 本机落后时要更新到的版本：同步版本号最大的那台设备的名字和 app 版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRequired {
    pub device_name: String,
    pub app_version: String,
}

/// 记下 `device_id` 上传的版本文件，覆盖它之前的记录。
pub async fn save(pool: &DbPool, device_id: &str, version: VersionPayload) -> Result<()> {
    let device_id = device_id.to_string();
    pool.0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO sync_versions (device_id, sync_version, app_version)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(device_id) DO UPDATE SET
                   sync_version = excluded.sync_version,
                   app_version  = excluded.app_version",
                rusqlite::params![device_id, version.sync_version, version.app_version],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// 本机落后时返回要更新到的版本，不落后返回 `None`。
///
/// 已移除的设备不算，这样用户移除一台不再用的新版本设备，本机就能接着同步。
/// 本机没有设备信息的设备照样算（比如它开着加密、本机解不开它的设备信息），名字用设备 id。
pub async fn update_required(pool: &DbPool) -> Result<Option<UpdateRequired>> {
    let found = pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT COALESCE(d.display_name, v.device_id), v.app_version
                 FROM sync_versions v
                 LEFT JOIN devices d ON d.device_id = v.device_id
                 WHERE v.sync_version > ?1 AND d.deleted_at IS NULL
                 ORDER BY v.sync_version DESC, v.device_id
                 LIMIT 1",
                [SYNC_VERSION],
                |r| {
                    Ok(UpdateRequired {
                        device_name: r.get(0)?,
                        app_version: r.get(1)?,
                    })
                },
            )
            .optional()
            .db()
        })
        .await?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::sync::devices;
    use crate::repo::test_util::fresh_test_pool;

    fn version(sync_version: u32, app_version: &str) -> VersionPayload {
        VersionPayload {
            sync_version,
            app_version: app_version.into(),
        }
    }

    async fn add_device(pool: &DbPool, id: &str, name: &str, deleted: bool) {
        let (id, name) = (id.to_string(), name.to_string());
        pool.0
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO devices (device_id, display_name, deleted_at)
                     VALUES (?1, ?2, CASE WHEN ?3 THEN '2026-12-01T00:00:00Z' END)",
                    rusqlite::params![id, name, deleted],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// 别的设备的同步版本号不比本机大：不用更新。
    #[tokio::test]
    async fn peers_not_newer_require_nothing() {
        let pool = fresh_test_pool().await;
        add_device(&pool, "same", "Same", false).await;
        add_device(&pool, "older", "Older", false).await;
        save(&pool, "same", version(SYNC_VERSION, "0.14.0"))
            .await
            .unwrap();
        save(&pool, "older", version(SYNC_VERSION - 1, "0.13.9"))
            .await
            .unwrap();
        assert_eq!(update_required(&pool).await.unwrap(), None);
    }

    /// 有设备比本机新：返回同步版本号最大的那台的名字和 app 版本。
    #[tokio::test]
    async fn the_newest_peer_names_the_version_to_update_to() {
        let pool = fresh_test_pool().await;
        add_device(&pool, "a", "Laptop", false).await;
        add_device(&pool, "b", "Desktop", false).await;
        save(&pool, "a", version(SYNC_VERSION + 1, "0.15.0"))
            .await
            .unwrap();
        save(&pool, "b", version(SYNC_VERSION + 2, "0.16.0"))
            .await
            .unwrap();
        assert_eq!(
            update_required(&pool).await.unwrap(),
            Some(UpdateRequired {
                device_name: "Desktop".into(),
                app_version: "0.16.0".into(),
            })
        );
    }

    /// 已移除的新版本设备不算：移除它以后本机接着同步。
    #[tokio::test]
    async fn a_removed_peer_does_not_count() {
        let pool = fresh_test_pool().await;
        add_device(&pool, "gone", "Old laptop", true).await;
        save(&pool, "gone", version(SYNC_VERSION + 1, "0.15.0"))
            .await
            .unwrap();
        assert_eq!(update_required(&pool).await.unwrap(), None);
    }

    /// 本机没有它的设备信息（比如它开着加密）也算，名字用设备 id。
    #[tokio::test]
    async fn a_peer_without_device_info_counts_by_its_id() {
        let pool = fresh_test_pool().await;
        save(&pool, "abc", version(SYNC_VERSION + 1, "0.15.0"))
            .await
            .unwrap();
        assert_eq!(
            update_required(&pool).await.unwrap(),
            Some(UpdateRequired {
                device_name: "abc".into(),
                app_version: "0.15.0".into(),
            })
        );
    }

    /// 设备卡片：比本机旧、没有版本文件的都标「需要更新」；一样新的和本机不标。
    #[tokio::test]
    async fn device_list_marks_peers_that_are_older_or_have_no_version() {
        let pool = fresh_test_pool().await;
        add_device(&pool, "same", "Same", false).await;
        add_device(&pool, "older", "Older", false).await;
        add_device(&pool, "none", "None", false).await;
        save(&pool, "same", version(SYNC_VERSION, "0.14.0"))
            .await
            .unwrap();
        save(&pool, "older", version(SYNC_VERSION - 1, "0.13.9"))
            .await
            .unwrap();
        devices::upsert_self(
            &pool,
            "me".into(),
            "Me".into(),
            "#000000".into(),
            "Monitor".into(),
            "mac".into(),
        )
        .await
        .unwrap();

        let outdated: Vec<(String, bool)> = devices::list_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|d| (d.device_id, d.outdated))
            .collect();
        for (id, expected) in [
            ("me", false),
            ("same", false),
            ("older", true),
            ("none", true),
        ] {
            assert!(
                outdated.contains(&(id.to_string(), expected)),
                "{id}: {outdated:?}"
            );
        }
    }
}
