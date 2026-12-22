//! 应用或网站设成隐私以后，每台设备上的数据都删掉，记忆库用不了时也一样。

use std::sync::Arc;

use chrono::Local;

use super::fixtures::{count_for_device, insert_sealed, make_device};
use crate::repo::sync::sync_cursor;
use crate::storage::SqliteResultExt;
use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;

/// 别的设备把应用设成隐私：这边合并到分组以后，删掉这个应用的数据。本机自己记的、从那边拉来的都删。
#[tokio::test]
async fn pull_purges_private_data_after_merging_groups() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let b = make_device("device-b", Arc::clone(&drive)).await;
    let captured = Local::now();
    insert_sealed(&a, "Tor", captured, 30).await;
    insert_sealed(&b, "Tor", captured, 30).await;
    insert_sealed(&b, "Code", captured, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    crate::repo::classification::categories::assign_app(&a.pool, "Tor", "private")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 0, "从 A 拉来的 Tor");
    assert_eq!(count_for_device(&b, "device-b").await, 1, "只剩 B 的 Code");
}

/// 这一轮只合并到分组文件、成员文件没变：分组改成隐私，照样删掉这个应用的数据。
#[tokio::test]
async fn pull_purges_private_data_after_merging_only_app_groups() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let b = make_device("device-b", Arc::clone(&drive)).await;
    let captured = Local::now();
    insert_sealed(&a, "Tor", captured, 30).await;
    insert_sealed(&b, "Tor", captured, 30).await;
    insert_sealed(&b, "Code", captured, 30).await;
    // A 先建好 Tor 的分组和成员。updated_at 是秒级、合并用严格 `>`：把分组的时间拨回过去，
    // 后面改分类时就不会和它落在同一秒
    crate::repo::classification::app_groups::ensure_group(&a.pool, "Tor")
        .await
        .unwrap();
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "UPDATE app_groups SET updated_at = '2026-01-01T00:00:00Z'
                  WHERE id = (SELECT group_id FROM app_group_members WHERE process_name = 'Tor')",
                [],
            )
            .db()
        })
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    crate::repo::classification::categories::assign_app(&a.pool, "Tor", "private")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    // B 这一轮要合并的只有分组文件：成员文件在 B 的游标之前
    let cursor = sync_cursor::read_or_epoch(&b.pool, "drive_files")
        .await
        .unwrap();
    let groups = drive
        .find_by_name("device.device-a.app_groups.json")
        .await
        .unwrap()
        .unwrap();
    let members = drive
        .find_by_name("device.device-a.app_group_members.json")
        .await
        .unwrap()
        .unwrap();
    assert!(groups.modified_time > cursor);
    assert!(members.modified_time <= cursor);
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 0, "从 A 拉来的 Tor");
    assert_eq!(count_for_device(&b, "device-b").await, 1, "只剩 B 的 Code");
}

/// 这一轮只合并到网站规则文件：网站设成隐私，照样删掉这个网站的数据。
#[tokio::test]
async fn pull_purges_private_data_after_merging_only_site_rules() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let b = make_device("device-b", Arc::clone(&drive)).await;
    // 先交换一次版本文件，下面 B 那一轮就只拉到网站规则
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let captured = Local::now();
    let visit = insert_sealed(&b, "Chrome", captured, 30).await;
    b.pool
        .0
        .call(move |conn| {
            conn.execute(
                "UPDATE activities SET url_host = 'example.com' WHERE id = ?1",
                [visit],
            )
            .db()
        })
        .await
        .unwrap();
    insert_sealed(&b, "Code", captured, 30).await;

    crate::repo::classification::site_rules::set(&a.pool, "example.com", "private")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    for name in [
        "device.device-a.app_groups.json",
        "device.device-a.app_group_members.json",
    ] {
        assert!(drive.find_by_name(name).await.unwrap().is_none(), "{name}");
    }
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-b").await, 1, "只剩 B 的 Code");
}

/// B 的记忆库迁移失败、已经关掉：A 把应用设成隐私，B 拉下来以后照样删掉这个应用的数据。
#[tokio::test]
async fn pull_deletes_private_data_when_the_memory_db_is_off() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let mut b = make_device("device-b", Arc::clone(&drive)).await;
    b.engine = Arc::new(SyncEngine::with_backend(
        b.pool.clone(),
        crate::memory::MemoryHandle::off_for_test().await,
        CloudBackend::from(DriveClient::with_fake_drive(
            Arc::clone(&drive),
            b.pool.clone(),
        )),
        "device-b".into(),
    ));
    let captured = Local::now();
    insert_sealed(&a, "Tor", captured, 30).await;
    insert_sealed(&b, "Tor", captured, 30).await;
    insert_sealed(&b, "Code", captured, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    crate::repo::classification::categories::assign_app(&a.pool, "Tor", "private")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 0, "从 A 拉来的 Tor");
    assert_eq!(count_for_device(&b, "device-b").await, 1, "只剩 B 的 Code");
}

/// B 的记忆库正在迁移：这一轮拉到 A 设的隐私规则，删除排在迁移后面；迁移失败了，照样删掉这个应用的数据。
#[tokio::test]
async fn pull_deletes_private_data_when_the_migration_fails_during_the_round() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let mut b = make_device("device-b", Arc::clone(&drive)).await;
    let captured = Local::now();
    insert_sealed(&a, "Tor", captured, 30).await;
    insert_sealed(&b, "Tor", captured, 30).await;
    insert_sealed(&b, "Code", captured, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    // B 重新启动，这次记忆库要迁移
    let (mem, fail_migration) = crate::memory::MemoryHandle::upgrading_for_test().await;
    b.engine = Arc::new(SyncEngine::with_backend(
        b.pool.clone(),
        mem,
        CloudBackend::from(DriveClient::with_fake_drive(
            Arc::clone(&drive),
            b.pool.clone(),
        )),
        "device-b".into(),
    ));
    crate::repo::classification::categories::assign_app(&a.pool, "Tor", "private")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    let mut round = std::pin::pin!(b.engine.sync_now());
    let waited = tokio::time::timeout(std::time::Duration::from_millis(500), &mut round).await;
    assert!(waited.is_err(), "删除应该排在迁移后面");
    fail_migration.send(()).unwrap();
    round.await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 0, "从 A 拉来的 Tor");
    assert_eq!(count_for_device(&b, "device-b").await, 1, "只剩 B 的 Code");
}

/// A 把应用设成隐私：A 删掉自己的数据并重传那天的文件，B 拉下来以后也删掉。两台设备上都没有了。
#[tokio::test]
async fn private_app_data_is_deleted_on_every_device() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let b = make_device("device-b", Arc::clone(&drive)).await;
    let captured = Local::now();
    insert_sealed(&a, "Tor", captured, 30).await;
    insert_sealed(&a, "Code", captured, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 2);

    crate::repo::classification::categories::assign_app(&a.pool, "Tor", "private")
        .await
        .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let capture = crate::capture::CaptureService::new(
        a.pool.clone(),
        crate::memory::MemoryHandle::default(),
        30,
        tx,
    );
    crate::privacy::purge_private_after_change(&a.pool, Some(&a.mem), &capture, &a.engine)
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&a, "device-a").await, 1, "A 只剩 Code");
    assert_eq!(count_for_device(&b, "device-a").await, 1, "B 上也只剩 Code");
}
