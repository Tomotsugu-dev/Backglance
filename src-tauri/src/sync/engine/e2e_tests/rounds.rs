//! 一轮同步：后台循环和「立即同步」各推什么、拉什么，出错时停不停。
//!
//! 后台循环一启动就跑第一轮，然后睡到下一个推送间隔（5 分钟）；恢复同步会叫醒它，测试用这个
//! 让它再跑一轮。

use std::sync::Arc;

use chrono::{Duration, Local};

use super::fixtures::{
    count_for_device, insert_sealed, make_device, make_webdav_device, publish_version_file,
    wait_until, wait_until_idle, TestDevice,
};
use crate::storage::SqliteResultExt;
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::{save_test_credentials, FakeDav};

/// 叫醒睡着的后台循环，让它马上再跑一轮。
async fn wake_the_loop(dev: &TestDevice) {
    dev.engine.set_sync_paused(false).await.unwrap();
}

/// 让 `dev` 记一条今天的活动并传上云，给别的设备拉。
async fn upload_an_activity(dev: &TestDevice) {
    insert_sealed(dev, "Chrome", Local::now(), 60).await;
    dev.engine.sync_now().await.unwrap();
}

/// 把本机的同步密钥换成解不开的内容：准备加密这一步会出错。
async fn make_the_sync_key_unreadable(dev: &TestDevice) {
    dev.engine
        .enable_encryption("unreadable-key-passphrase".into())
        .await
        .unwrap();
    dev.pool
        .0
        .call(|conn| {
            conn.execute(
                "UPDATE sync_encryption SET key_enc = zeroblob(60) WHERE id = 1",
                [],
            )
            .db()
        })
        .await
        .unwrap();
}

/// 改掉存着的 WebDAV 密码：`NULL` 是没登录，解不开的内容会让检查登录出错。
async fn set_webdav_password(dev: &TestDevice, sql_value: &'static str) {
    dev.pool
        .0
        .call(move |conn| {
            conn.execute(
                &format!("UPDATE auth_state SET webdav_password_enc = {sql_value} WHERE id = 1"),
                [],
            )
            .db()
        })
        .await
        .unwrap();
}

/// 后台循环一轮只推一批（200 行），剩下的留给下一轮；推完接着拉。
#[tokio::test]
async fn a_background_round_pushes_one_batch_then_pulls() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive).await;
    upload_an_activity(&b).await;
    let start = Local::now() - Duration::hours(1);
    for i in 0..250 {
        insert_sealed(&a, "Code", start + Duration::seconds(i), 1).await;
    }

    a.engine.start().await;
    wait_until("拉到 B 的活动", async || {
        count_for_device(&a, "device-b").await == 1
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;

    assert_eq!(a.engine.status().await.pending, 50);
}

/// 后台循环里推送失败，这一轮照常拉取，错误留在设备页上。
#[tokio::test]
async fn a_background_round_pulls_even_when_the_push_fails() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    upload_an_activity(&b).await;

    drive.fail_next_upserts(1);
    a.engine.start().await;
    wait_until("拉到 B 的活动", async || {
        count_for_device(&a, "device-b").await == 1
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;

    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[TRANSIENT] "), "{last_error}");
}

/// 后台循环里准备加密出错：这一轮不推也不拉，错误留在设备页上。
#[tokio::test]
async fn a_background_round_stops_when_the_sync_key_cannot_be_read() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    upload_an_activity(&b).await;
    make_the_sync_key_unreadable(&a).await;

    a.engine.start().await;
    wait_until("设备页上有错误", async || {
        a.engine.status().await.last_error.is_some()
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;

    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.contains("[SYNC_KEY_UNREADABLE]"), "{last_error}");
    let files = drive.list_appdata_files("").await.unwrap();
    assert!(
        files.iter().all(|f| !f.name.starts_with("device.device-a")),
        "不推"
    );
    assert_eq!(count_for_device(&a, "device-b").await, 0, "不拉");
}

/// 检查登录出错：这一轮不访问云端，设备页提示重新登录。「立即同步」还要把错误返回给界面。
#[tokio::test]
async fn a_sign_in_error_stops_the_round() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    set_webdav_password(&a, "zeroblob(60)").await;

    a.engine
        .sync_now()
        .await
        .expect_err("立即同步把错误返回给界面");
    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[CRED_EXPIRED] "), "{last_error}");

    a.engine.clear_last_error().await;
    a.engine.start().await;
    wait_until("设备页上有错误", async || {
        a.engine.status().await.last_error.is_some()
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;
    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[CRED_EXPIRED] "), "{last_error}");
    assert_eq!(dav.calls().await, vec![]);
}

/// 没登录时后台循环空转，不算拉过：登录以后的第一轮马上拉，不用等拉取间隔（5 分钟）。
#[tokio::test]
async fn the_first_background_round_after_signing_in_pulls() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    upload_an_activity(&b).await;
    set_webdav_password(&a, "NULL").await;
    let before = dav.calls().await.len();

    a.engine.start().await;
    // 等没登录的第一轮跑完、循环睡下
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(dav.calls().await.len(), before, "没登录，不访问云端");

    save_test_credentials(&a.pool, "me", "app-password").await;
    wake_the_loop(&a).await;
    wait_until("拉到 B 的活动", async || {
        count_for_device(&a, "device-b").await == 1
    })
    .await;
    a.engine.stop().await;
}

/// 后台循环刚拉过，没到拉取间隔（5 分钟）就被叫醒：这一轮只推不拉。
#[tokio::test]
async fn a_background_round_before_the_pull_interval_only_pushes() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive).await;
    upload_an_activity(&b).await;
    a.engine.start().await;
    wait_until("拉到 B 的第一条活动", async || {
        count_for_device(&a, "device-b").await == 1
    })
    .await;
    wait_until_idle(&a).await;

    upload_an_activity(&b).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    wake_the_loop(&a).await;
    wait_until("A 的活动传上去", async || {
        a.engine.status().await.pending == 0
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;

    assert_eq!(count_for_device(&a, "device-b").await, 1, "不拉第二条");
}

/// 后台循环拉取失败，错误留在设备页上；这也算拉过一次，没到拉取间隔就被叫醒不会再拉。
#[tokio::test]
async fn a_failed_background_pull_also_waits_for_the_pull_interval() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    upload_an_activity(&b).await;

    dav.fail_gets_under(Some(("manifest.device-b", 503))).await;
    a.engine.start().await;
    wait_until("设备页上有错误", async || {
        a.engine.status().await.last_error.is_some()
    })
    .await;
    wait_until_idle(&a).await;
    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[SERVER_BUSY] "), "{last_error}");

    dav.fail_gets_under(None).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    wake_the_loop(&a).await;
    wait_until("A 的活动传上去", async || {
        a.engine.status().await.pending == 0
    })
    .await;
    wait_until_idle(&a).await;
    a.engine.stop().await;

    assert_eq!(count_for_device(&a, "device-b").await, 0);
}

/// 「立即同步」一直推到没有待上传：积下的行比一轮能读的（200 行）多，也一次传完。
#[tokio::test]
async fn sync_now_pushes_until_nothing_is_left() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    let start = Local::now() - Duration::hours(1);
    for i in 0..450 {
        insert_sealed(&a, "Code", start + Duration::seconds(i), 1).await;
    }

    a.engine.sync_now().await.unwrap();

    assert_eq!(a.engine.status().await.pending, 0);
}

/// 后台循环睡着的时候不占着同步：「立即同步」马上能跑。
#[tokio::test]
async fn sync_now_runs_while_the_loop_sleeps() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.start().await;
    wait_until("后台循环推完", async || {
        a.engine.status().await.pending == 0
    })
    .await;
    wait_until_idle(&a).await;

    tokio::time::timeout(std::time::Duration::from_secs(5), a.engine.sync_now())
        .await
        .expect("不用等后台循环醒来")
        .unwrap();
    a.engine.stop().await;
}

/// 已有一轮在跑时，「立即同步」直接拒绝，不排队；那一轮结束以后又能用。
#[tokio::test]
async fn sync_now_is_refused_while_a_round_is_running() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    // 占着锁，第一次「立即同步」就停在半路
    let paused = a.engine.pause_flushes().await;
    let engine = Arc::clone(&a.engine);
    let first = tokio::spawn(async move { engine.sync_now().await });
    wait_until("第一次同步开始", async || {
        a.engine.status().await.sync_in_flight
    })
    .await;

    let err = tokio::time::timeout(std::time::Duration::from_secs(5), a.engine.sync_now())
        .await
        .expect("直接拒绝，不排队")
        .unwrap_err();
    assert!(
        matches!(err, crate::error::Error::InvalidInput(_)),
        "{err:?}"
    );

    drop(paused);
    first.await.unwrap().unwrap();
    a.engine.sync_now().await.unwrap();
}

/// 「立即同步」推送失败就停下，不拉取。
#[tokio::test]
async fn sync_now_does_not_pull_after_a_failed_push() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    upload_an_activity(&b).await;

    drive.fail_next_upserts(1);
    a.engine.sync_now().await.expect_err("推送失败");

    assert_eq!(count_for_device(&a, "device-b").await, 0);
}

/// 「立即同步」拉取失败：错误留在设备页上，也返回给界面。
#[tokio::test]
async fn sync_now_reports_a_failed_pull() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    upload_an_activity(&b).await;

    dav.fail_gets_under(Some(("manifest.device-b", 503))).await;
    a.engine.sync_now().await.expect_err("拉取失败");

    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[SERVER_BUSY] "), "{last_error}");
}

/// 「立即同步」开始时清掉上次的错误，没有东西要传也清。
#[tokio::test]
async fn sync_now_clears_the_last_error() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    publish_version_file(&a).await;
    a.engine.inner.status.write().await.last_error = Some("[SERVER_BUSY] 503".into());

    a.engine.sync_now().await.unwrap();

    assert_eq!(a.engine.status().await.last_error, None);
}

/// 没登录时「立即同步」什么也不做，不算失败。
#[tokio::test]
async fn sync_now_does_nothing_when_signed_out() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    set_webdav_password(&a, "NULL").await;
    insert_sealed(&a, "Code", Local::now(), 30).await;

    a.engine.sync_now().await.unwrap();

    assert_eq!(dav.calls().await, vec![]);
    let status = a.engine.status().await;
    assert_eq!(status.pending, 1);
    assert_eq!(status.last_error, None);
}
