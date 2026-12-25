//! 版本文件（ADR-0024）：别的设备的同步版本更新时本机停下，版本一致以后恢复；版本文件读不到时怎么办。

use std::sync::Arc;

use chrono::Local;

use super::fixtures::{
    count_for_device, insert_sealed, make_device, make_webdav_device, TestDevice,
};
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::FakeDav;

/// 把 `device_id` 在 Drive 上的版本文件换成给定的同步版本号和 app 版本。
async fn set_version_file(
    drive: &InMemoryDriveStore,
    device_id: &str,
    sync_version: u32,
    app_version: &str,
) {
    let body = serde_json::to_vec(&crate::sync::payload::VersionPayload {
        sync_version,
        app_version: app_version.into(),
    })
    .unwrap();
    drive
        .upsert_by_name(&format!("device.{device_id}.version.json"), &body)
        .await
        .unwrap();
}

/// 别的设备的同步版本号比本机大：本机不上传、不合并它的其他文件，提示要更新到它的版本。
/// 它的版本号和本机一样以后，本机自动恢复，等着的文件照常合并（ADR-0024）。
#[tokio::test]
async fn a_newer_peer_stops_sync_until_the_versions_match() {
    use crate::repo::sync::sync_versions::UpdateRequired;
    use crate::sync::payload::SYNC_VERSION;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(b.engine.status().await.update_required, None);

    set_version_file(&drive, "device-a", SYNC_VERSION + 1, "9.9.9").await;
    insert_sealed(&a, "AfterUpgrade", Local::now(), 60).await;
    a.engine.sync_now().await.unwrap();

    // 每轮先推后拉：B 在这一轮的拉取里才读到 A 的新版本，从下一轮起不上传
    b.engine.sync_now().await.unwrap();
    insert_sealed(&b, "WhileBehind", Local::now(), 60).await;
    b.engine.sync_now().await.unwrap();
    let status = b.engine.status().await;
    assert_eq!(
        status.update_required,
        Some(UpdateRequired {
            device_name: "device-a".into(),
            app_version: "9.9.9".into(),
        })
    );
    assert_eq!(count_for_device(&b, "device-a").await, 0, "落后时不合并");
    assert!(status.pending > 0, "落后时不上传");

    // 同样先推后拉：这一轮的拉取读到版本一致、合并等着的文件，下一轮上传
    set_version_file(&drive, "device-a", SYNC_VERSION, "0.14.0").await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(b.engine.status().await.update_required, None);
    assert_eq!(
        count_for_device(&b, "device-a").await,
        1,
        "恢复后合并等着的文件"
    );
    b.engine.sync_now().await.unwrap();
    assert_eq!(b.engine.status().await.pending, 0, "恢复后上传");
}

/// 开着加密，版本文件也是明文；内容没变就不重传（ADR-0024）。
#[tokio::test]
async fn the_version_file_is_plain_and_uploaded_once() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    a.engine
        .enable_encryption("version-file-passphrase".into())
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    let name = "device.device-a.version.json";
    let first = drive.find_by_name(name).await.unwrap().expect("已上传");
    let body = drive.download(&first.id).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<crate::sync::payload::VersionPayload>(&body).unwrap(),
        crate::sync::payload::VersionPayload::this_app()
    );

    a.engine.sync_now().await.unwrap();
    let again = drive.find_by_name(name).await.unwrap().unwrap();
    assert_eq!(again.modified_time, first.modified_time, "内容没变不重传");
}

/// WebDAV 上版本文件放在 `<id>/version.json`，别的设备拉到后记下它的版本（ADR-0024）。
#[tokio::test]
async fn webdav_peers_read_each_others_version_file() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    let b = make_webdav_device("webdav-b", dav.clone()).await;
    a.engine.sync_now().await.unwrap();
    assert!(dav.file("webdav-a/version.json").await.is_some());

    b.engine.sync_now().await.unwrap();
    let saved: i64 = b
        .pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_versions WHERE device_id = 'webdav-a'",
                [],
                |r| r.get(0),
            )
            .db()
        })
        .await
        .unwrap();
    assert_eq!(saved, 1);
}

async fn has_site_rule(pool: &DbPool, host: &str) -> bool {
    let host = host.to_string();
    let n: i64 = pool
        .0
        .call(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM site_rules WHERE host = ?1",
                [host],
                |r| r.get(0),
            )
            .db()
        })
        .await
        .unwrap();
    n > 0
}

/// 版本文件这一轮没下载到：本机不知道对方是不是更新了，这一轮不合并它的文件；
/// 下一轮读到版本，才知道自己落后（ADR-0024）。
#[tokio::test]
async fn a_version_file_that_fails_to_download_stops_merging_for_the_round() {
    use crate::sync::payload::SYNC_VERSION;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    set_version_file(&drive, "device-a", SYNC_VERSION + 1, "9.9.9").await;
    insert_sealed(&a, "AfterUpgrade", Local::now(), 60).await;
    a.engine.sync_now().await.unwrap();

    drive
        .fail_next_download_of("device.device-a.version.json")
        .await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        0,
        "版本没读到，不合并"
    );

    b.engine.sync_now().await.unwrap();
    assert!(b.engine.status().await.update_required.is_some());
    assert_eq!(count_for_device(&b, "device-a").await, 0);
}

/// 版本文件下载到了却合并失败：这一轮哪个数据集的数据文件都不合并，下一轮版本合并了再合并（ADR-0024）。
#[tokio::test]
async fn a_version_file_that_fails_to_merge_stops_merging_for_the_round() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 60).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    // B 记不下别的设备的版本：合并版本文件时写 sync_versions 失败
    b.pool
        .0
        .call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER sync_versions_fail BEFORE INSERT ON sync_versions
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .db()
        })
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        0,
        "版本没合并，不合并"
    );
    assert!(
        !has_site_rule(&b.pool, "example.com").await,
        "别的流也不合并"
    );

    b.pool
        .0
        .call(|conn| conn.execute_batch("DROP TRIGGER sync_versions_fail").db())
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
    assert!(has_site_rule(&b.pool, "example.com").await);
}

/// WebDAV 上 A 的同步版本更新：B 不合并它的文件，也不能记成合并过了；版本一致以后补上（ADR-0024）。
#[tokio::test]
async fn webdav_a_newer_peer_stops_merging_until_the_versions_match() {
    use crate::sync::payload::{VersionPayload, SYNC_VERSION};

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    let b = make_webdav_device("webdav-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();

    let version_file = |sync_version| {
        serde_json::to_vec(&VersionPayload {
            sync_version,
            app_version: "9.9.9".into(),
        })
        .unwrap()
    };
    dav.seed_file("webdav-a/version.json", &version_file(SYNC_VERSION + 1))
        .await;
    for _ in 0..3 {
        b.engine.sync_now().await.unwrap();
    }
    assert!(b.engine.status().await.update_required.is_some());
    assert_eq!(count_for_device(&b, "webdav-a").await, 0, "落后时不合并");

    // A 又推了一次，只传了版本文件
    dav.seed_file("webdav-a/version.json", &version_file(SYNC_VERSION))
        .await;
    let path = "manifest.webdav-a.json";
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&dav.file(path).await.unwrap()).unwrap();
    manifest["files"]["version.json"] = 2.into();
    dav.seed_file(path, manifest.to_string().as_bytes()).await;
    b.engine.sync_now().await.unwrap();
    assert!(b.engine.status().await.update_required.is_none());
    assert_eq!(count_for_device(&b, "webdav-a").await, 1, "补上等着的文件");
}

/// WebDAV 上版本文件这一轮回 503：网站规则这些别的流也不合并，下一轮读到版本再合并（ADR-0024）。
#[tokio::test]
async fn a_busy_version_file_stops_every_stream_for_the_round() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    let b = make_webdav_device("webdav-b", dav.clone()).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    dav.fail_gets_under(Some(("webdav-a/version.json", 503)))
        .await;
    b.engine.sync_now().await.unwrap();
    assert!(
        !has_site_rule(&b.pool, "example.com").await,
        "版本没读到，别的流也不合并"
    );

    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert!(has_site_rule(&b.pool, "example.com").await);
}

/// 版本文件 404（已经不在了）不算没读到：别的文件照常合并，不会因为一个不在的文件一直停着。
#[tokio::test]
async fn a_missing_version_file_does_not_stop_merging() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    let b = make_webdav_device("webdav-b", dav.clone()).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    dav.fail_gets_under(Some(("webdav-a/version.json", 404)))
        .await;
    b.engine.sync_now().await.unwrap();
    assert!(has_site_rule(&b.pool, "example.com").await);
}

async fn register_self(dev: &TestDevice) {
    crate::repo::sync::devices::upsert_self(
        &dev.pool,
        dev.self_id.clone(),
        dev.self_id.clone(),
        "#000000".into(),
        "Monitor".into(),
        "mac".into(),
    )
    .await
    .unwrap();
}

/// 把本机弄回「0.13.x 拉过一轮、刚升级」的样子：Core 的游标已经越过别的设备的版本文件，
/// 本机却没记下任何版本，也没有读版本文件的进度。
async fn forget_versions_like_0_13(dev: &TestDevice) {
    dev.pool
        .0
        .call(|conn| {
            conn.execute_batch(
                "DELETE FROM sync_versions;
                 DELETE FROM sync_cursor WHERE entity LIKE '%pull.version';
                 UPDATE sync_cursor SET last_pulled_at = json_remove(last_pulled_at, '$.version')
                  WHERE entity LIKE 'webdav.%peer.%';",
            )
            .db()
        })
        .await
        .unwrap();
}

/// 0.13.x 时游标越过了别的设备的版本文件。升级以后照样读到它，
/// 不会把同一个同步版本的设备一直标成「需要更新」（ADR-0024）。
async fn exercise_version_read_after_upgrade(a: &TestDevice, b: &TestDevice) {
    register_self(a).await;
    register_self(b).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    forget_versions_like_0_13(b).await;

    b.engine.sync_now().await.unwrap();
    let a_card = crate::repo::sync::devices::list_all(&b.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.device_id == a.self_id)
        .expect("有 A 的卡片");
    assert!(!a_card.outdated, "A 和本机是同一个同步版本");
}

#[tokio::test]
async fn a_version_file_passed_before_the_upgrade_is_read_on_drive() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive).await;
    exercise_version_read_after_upgrade(&a, &b).await;
}

#[tokio::test]
async fn a_version_file_passed_before_the_upgrade_is_read_on_webdav() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    let b = make_webdav_device("webdav-b", dav).await;
    exercise_version_read_after_upgrade(&a, &b).await;
}

/// 本机落后时不传别的文件，版本文件照传：云上的没了、本机也没记下传过，这一轮补传（ADR-0024）。
#[tokio::test]
async fn a_device_that_is_behind_still_uploads_its_version_file() {
    use crate::sync::payload::SYNC_VERSION;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    set_version_file(&drive, "device-a", SYNC_VERSION + 1, "9.9.9").await;
    b.engine.sync_now().await.unwrap();
    assert!(b.engine.status().await.update_required.is_some());

    let name = "device.device-b.version.json";
    let file = drive.find_by_name(name).await.unwrap().unwrap();
    drive.delete(&file.id).await.unwrap();
    let fingerprint = b.engine.cloud().version_fingerprint_name();
    b.pool
        .0
        .call(move |conn| {
            conn.execute("DELETE FROM sync_cursor WHERE entity = ?1", [fingerprint])
                .db()
        })
        .await
        .unwrap();
    insert_sealed(&b, "WhileBehind", Local::now(), 60).await;
    b.engine.sync_now().await.unwrap();

    assert!(drive.find_by_name(name).await.unwrap().is_some());
    assert_eq!(b.engine.status().await.pending, 1, "别的文件不传");
}
