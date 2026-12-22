//! 开启加密或换口令后全量重传，设备页上的重传进度怎么走、什么时候清掉。

use std::sync::Arc;

use chrono::Local;

use super::fixtures::{
    insert_sealed, make_device, make_the_icons_file_fail_to_build, outbox_entities, wait_until,
    wait_until_idle, TestDevice,
};
use crate::sync::cloud::drive::InMemoryDriveStore;

/// 开启加密后的全量重传结束，进度就清掉：之后再记一条活动，设备页不会又冒出重传进度。
/// 重传由「立即同步」或后台循环完成，都一样。
#[tokio::test]
async fn the_reupload_progress_does_not_come_back() {
    for by_loop in [false, true] {
        let drive = Arc::new(InMemoryDriveStore::new());
        let a = make_device("device-a", drive).await;
        insert_sealed(&a, "Code", Local::now(), 30).await;
        a.engine
            .enable_encryption("reupload-progress-passphrase".into())
            .await
            .unwrap();
        assert!(a.engine.status().await.encryption.reupload.is_some());

        if by_loop {
            a.engine.start().await;
            wait_until("重传结束", async || {
                a.engine.status().await.pending == 0
            })
            .await;
            wait_until_idle(&a).await;
            a.engine.stop().await;
        } else {
            a.engine.sync_now().await.unwrap();
        }

        insert_sealed(&a, "Code", Local::now(), 30).await;
        assert!(
            a.engine.status().await.encryption.reupload.is_none(),
            "by_loop = {by_loop}"
        );
    }
}

/// 设备页上的重传进度：（传完的，总数）。没有重传时是 `None`。
async fn reupload_progress(dev: &TestDevice) -> Option<(u64, u64)> {
    let progress = dev.engine.status().await.encryption.reupload?;
    Some((progress.done, progress.total))
}

/// 开启加密再同步，只有图标文件传不上去：进度停在 6/8，剩下的两行都是图标文件的。
async fn reupload_all_but_the_icons(dev: &TestDevice) {
    make_the_icons_file_fail_to_build(dev).await;
    dev.engine
        .enable_encryption("reupload-progress-passphrase".into())
        .await
        .unwrap();
    dev.engine
        .sync_now()
        .await
        .expect_err("图标文件生成不了，这一轮报错");
    assert_eq!(reupload_progress(dev).await, Some((6, 8)));
}

/// 每传完一个文件，进度就走一格，不等整批传完。
#[tokio::test]
async fn the_reupload_progress_moves_file_by_file() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    a.engine
        .enable_encryption("reupload-progress-passphrase".into())
        .await
        .unwrap();

    // 版本文件，加 3 个重传的文件
    drive.allow_upserts(4);
    let engine = Arc::clone(&a.engine);
    let sync = tokio::spawn(async move { engine.sync_now().await });
    wait_until("云上有 4 个文件", async || {
        drive.list_appdata_files("").await.unwrap().len() == 4
    })
    .await;
    wait_until("进度走到 3/7", async || {
        reupload_progress(&a).await == Some((3, 7))
    })
    .await;

    drive.allow_upserts(100);
    sync.await.unwrap().unwrap();
    assert_eq!(reupload_progress(&a).await, None);
}

/// 重传到一半时记下新的活动：进度不倒退。
#[tokio::test]
async fn new_activity_does_not_move_the_reupload_progress() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    reupload_all_but_the_icons(&a).await;

    insert_sealed(&a, "Code", Local::now(), 30).await;

    assert_eq!(reupload_progress(&a).await, Some((6, 8)));
}

/// 要重传的都传完了，进度就清掉；重传期间记下的活动还没传，不用等它。
#[tokio::test]
async fn the_reupload_progress_ends_while_new_activity_waits() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    // 先让后台循环跑完第一轮睡下，开启加密只叫醒它一次：重传正好占一轮
    a.engine.start().await;
    wait_until("第一轮传完版本文件", async || {
        drive.list_appdata_files("").await.unwrap().len() == 1
    })
    .await;
    wait_until_idle(&a).await;

    // 版本文件，加第一个重传的文件：停在这里时，这一批的行已经读出来了
    drive.allow_upserts(2);
    a.engine
        .enable_encryption("reupload-progress-passphrase".into())
        .await
        .unwrap();
    wait_until("重传开始", async || {
        drive.list_appdata_files("").await.unwrap().len() == 2
    })
    .await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    drive.allow_upserts(100);
    wait_until_idle(&a).await;
    a.engine.stop().await;

    assert_eq!(
        outbox_entities(&a.pool).await,
        vec!["activity"],
        "只剩新的活动"
    );
    assert_eq!(reupload_progress(&a).await, None);
}

/// 重传到一半又换口令：全部文件从头再传，进度回到 0；上次剩下的两行也算进总数。
#[tokio::test]
async fn changing_the_passphrase_restarts_the_reupload_progress() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    reupload_all_but_the_icons(&a).await;

    a.engine
        .enable_encryption("another-passphrase".into())
        .await
        .unwrap();

    assert_eq!(reupload_progress(&a).await, Some((0, 9)));
}
