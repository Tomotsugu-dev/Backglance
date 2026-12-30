//! 一轮 push：传哪些文件、哪些没变不重传，一个文件出错时别的文件照不照传，旧文件什么时候清理。
//!
//! 直接调 `PushRound::run` 的用例要看它的返回值，或者这一轮不能跑 pull。

use std::sync::Arc;

use chrono::{DateTime, Duration, Local};

use super::fixtures::{
    count_for_device, enable_ai_summaries_sync, enable_optional_sync, enqueue_entity, gets_since,
    insert_sealed, insert_two_memory_sessions, make_device, make_the_icons_file_fail_to_build,
    make_webdav_device, outbox_count, outbox_entities, publish_version_file, wait_until,
    TestDevice,
};
use crate::repo::sync::outbox::enqueue_every_file;
use crate::repo::sync::sync_cursor;
use crate::storage::SqliteResultExt;
use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
use crate::sync::cloud::webdav::FakeDav;
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;
use crate::sync::file_name::Dataset;

/// 某台设备某天的活动日文件在 Drive 上的名字。
fn drive_day_file(device_id: &str, day: DateTime<Local>) -> String {
    format!(
        "device.{device_id}.activities.{}.ndjson",
        day.format("%Y-%m-%d")
    )
}

/// 正在上传今天的文件时又记下一条活动：这一轮传的内容里没有它，下一轮要再传一次。
#[tokio::test]
async fn a_change_made_during_an_upload_goes_out_next_round() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    publish_version_file(&a).await;
    let now = Local::now();
    insert_sealed(&a, "Code", now, 30).await;

    // 停在上传今天的文件这一步：内容已经生成，还没传上去
    drive.allow_upserts(0);
    let engine = Arc::clone(&a.engine);
    let push = tokio::spawn(async move {
        super::super::push::PushRound::run(&engine.inner, &engine.cloud(), None).await
    });
    wait_until("上传卡在半路", async || drive.waiting_upserts() == 1).await;
    insert_sealed(&a, "Chrome", now, 60).await;
    drive.allow_upserts(100);
    push.await.unwrap().unwrap();

    assert_eq!(a.engine.status().await.pending, 1, "途中的改动还等着上传");
    a.engine.sync_now().await.unwrap();
    let files = drive.list_appdata_files("").await.unwrap();
    let today = files
        .iter()
        .find(|f| f.name == drive_day_file("device-a", now))
        .unwrap();
    let body = String::from_utf8(drive.download(&today.id).await.unwrap()).unwrap();
    assert!(body.contains("Chrome"), "{body}");
}

/// 用了很久才连云端：每天都有几百次改动，连接时全部文件排队，后台一轮就传完。
#[tokio::test]
async fn months_of_changes_upload_in_one_round() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let now = Local::now();
    for day in 0..120 {
        for _ in 0..5 {
            insert_sealed(&a, "Code", now - Duration::days(day), 1).await;
        }
    }
    a.pool
        .0
        .call(|conn| enqueue_every_file(conn, "device-a").db())
        .await
        .unwrap();
    assert_eq!(a.engine.status().await.pending, 127, "120 天，加 7 张整表");

    super::super::push::PushRound::run(&a.engine.inner, &a.engine.cloud(), None)
        .await
        .unwrap();

    assert_eq!(a.engine.status().await.pending, 0);
    let files = drive.list_appdata_files("").await.unwrap();
    let days = files.iter().filter(|f| f.name.contains(".activities."));
    assert_eq!(days.count(), 120);
}

/// 一轮 push 返回出队的行数：传上去的加上丢掉的。两天的活动各一行，认不出的一行丢掉。
#[tokio::test]
async fn a_push_round_returns_the_rows_it_uploaded_and_dropped() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    let now = Local::now();
    insert_sealed(&a, "Code", now, 30).await;
    insert_sealed(&a, "Chrome", now - Duration::days(1), 60).await;
    enqueue_entity(&a, "no_such_entity", "1").await;

    let removed = super::super::push::PushRound::run(&a.engine.inner, &a.engine.cloud(), None)
        .await
        .unwrap();

    assert_eq!(removed, 3);
    assert_eq!(outbox_count(&a.pool).await, 0);
}

/// 本机的屏幕记忆会话全没了：指纹算出来是空的，这一轮不传记忆文件，记下的指纹也不动。
#[tokio::test]
async fn push_keeps_the_memory_fingerprint_when_no_own_session_is_left() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    enable_optional_sync(&a).await;
    insert_two_memory_sessions(&a).await;
    a.engine.sync_now().await.unwrap();
    let fingerprint = a.engine.cloud().push_fingerprint_name(Dataset::Memory);
    assert_eq!(
        sync_cursor::read_or_epoch(&a.pool, &fingerprint)
            .await
            .unwrap(),
        "t3"
    );
    let name = "device.device-a.memory.2026-07-05.ndjson";
    let uploaded = drive.find_by_name(name).await.unwrap().expect("已上传");

    a.mem
        .0
        .call(|conn| conn.execute("DELETE FROM text_sessions", []).db())
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    assert_eq!(
        sync_cursor::read_or_epoch(&a.pool, &fingerprint)
            .await
            .unwrap(),
        "t3",
        "指纹不动"
    );
    let after = drive.find_by_name(name).await.unwrap().unwrap();
    assert_eq!(after.modified_time, uploaded.modified_time, "不传记忆文件");
}

/// 往记忆库插一条这台设备自己的会话。
async fn insert_memory_session(dev: &TestDevice, local_date: &str, ended_ts: &str, guid: &str) {
    let row = [local_date, ended_ts, guid].map(str::to_string);
    dev.mem
        .0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO text_sessions(local_date, started_ts, ended_ts, app_id, title, text, guid)
                 VALUES (?1, 't0', ?2, 'code', '甲', '文字', ?3)",
                rusqlite::params_from_iter(row),
            )
            .db()
        })
        .await
        .unwrap();
}

/// 云端文件的修改时间：重传一次就变一次。
async fn uploaded_at(drive: &InMemoryDriveStore, name: &str) -> String {
    drive
        .find_by_name(name)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{name} 应在云端"))
        .modified_time
}

/// 三个可选数据集都传过一次，之后没有新数据：指纹没变，下一轮都不重传。
#[tokio::test]
async fn push_skips_the_optional_files_when_nothing_changed() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    queue_an_ai_summary_and_an_activity(&a).await;
    enable_optional_sync(&a).await;
    crate::ai::features::chat::store::create_conversation(&a.mem, "测试会话")
        .await
        .unwrap();
    insert_memory_session(&a, "2026-07-05", "t1", "g1").await;
    let names = [
        "device.device-a.ai_summaries.json",
        "device.device-a.chat.json",
        "device.device-a.memory.2026-07-05.ndjson",
    ];
    let cloud = a.engine.cloud();

    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    let mut first = Vec::new();
    for name in names {
        first.push(uploaded_at(&drive, name).await);
    }
    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();

    for (name, first) in names.into_iter().zip(first) {
        assert_eq!(uploaded_at(&drive, name).await, first, "{name} 不重传");
    }
}

/// 屏幕记忆一天一个文件：新会话在 07-06，只重传 07-06，07-05 不动。
#[tokio::test]
async fn push_uploads_only_the_memory_days_that_changed() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    enable_optional_sync(&a).await;
    insert_memory_session(&a, "2026-07-05", "t1", "g1").await;
    insert_memory_session(&a, "2026-07-06", "t2", "g2").await;
    let cloud = a.engine.cloud();
    let day_5 = "device.device-a.memory.2026-07-05.ndjson";
    let day_6 = "device.device-a.memory.2026-07-06.ndjson";

    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    let (first_5, first_6) = (
        uploaded_at(&drive, day_5).await,
        uploaded_at(&drive, day_6).await,
    );
    insert_memory_session(&a, "2026-07-06", "t3", "g3").await;
    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();

    assert_eq!(uploaded_at(&drive, day_5).await, first_5, "07-05 不重传");
    assert_ne!(uploaded_at(&drive, day_6).await, first_6, "07-06 重传");
}

/// 有一天的 `local_date` 不是日期：只跳过这一天，别的天照常上传，指纹照样记下。
#[tokio::test]
async fn push_skips_a_memory_day_that_is_not_a_date() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    enable_optional_sync(&a).await;
    // 按日期排，坏的一天排在前面：它要是让推送停下，后面那天就传不上去
    insert_memory_session(&a, "2026-07", "t1", "g1").await;
    insert_memory_session(&a, "2026-07-05", "t2", "g2").await;
    let cloud = a.engine.cloud();

    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();

    uploaded_at(&drive, "device.device-a.memory.2026-07-05.ndjson").await;
    let fingerprint = cloud.push_fingerprint_name(Dataset::Memory);
    assert_eq!(
        sync_cursor::read_or_epoch(&a.pool, &fingerprint)
            .await
            .unwrap(),
        "t2"
    );
}

/// 一轮 push 传上去了活动、图标文件生成不了：这一轮报错，manifest 文件照样写，
/// 别的设备马上拉得到这一轮传上去的活动。
#[tokio::test]
async fn webdav_a_failed_push_round_still_writes_the_manifest() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    make_the_icons_file_fail_to_build(&a).await;

    a.engine
        .sync_now()
        .await
        .expect_err("图标文件生成不了，这一轮报错");
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 1);
}

/// 这一轮失败，随后写 manifest 文件也失败：报出来、记下来的都是这一轮的错。
#[tokio::test]
async fn webdav_a_failed_push_round_reports_its_own_error_over_the_manifest_error() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    make_the_icons_file_fail_to_build(&a).await;
    // 写 manifest 文件前要先读本机原来的那份
    dav.fail_gets_under(Some(("manifest.device-a.json", 500)))
        .await;

    let err = a.engine.sync_now().await.expect_err("这一轮报错");

    assert!(
        gets_since(&dav, 0)
            .await
            .contains(&"manifest.device-a.json".to_string()),
        "写 manifest 文件也试过了"
    );
    assert!(err.to_string().contains("app_icons"), "{err}");
    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.contains("app_icons"), "{last_error}");
}

/// ADR-0003 / ADR-0004: a device that upgrades from a version which still
/// published `app_categories.json` and `process_paths.json` deletes its own
/// copies on the first push after launch. Other devices' copies stay: each
/// device cleans up its own once it upgrades.
#[tokio::test]
async fn first_push_deletes_own_legacy_cloud_files() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    for name in [
        "device.device-a.app_categories.json",
        "device.device-a.process_paths.json",
        "device.device-b.app_categories.json",
        "device.device-b.process_paths.json",
    ] {
        drive.upsert_by_name(name, b"[]").await.unwrap();
    }

    a.engine.sync_now().await.expect("A sync 应成功");

    let mut names: Vec<String> = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "device.device-a.version.json".to_string(),
            "device.device-b.app_categories.json".to_string(),
            "device.device-b.process_paths.json".to_string(),
        ],
        "本机的两份旧文件应被删掉,别的设备的不能动"
    );
}

/// 清理旧文件每次启动只成功一次：之后云上又出现本机的旧文件，这次启动不再删；重启以后才删。
#[tokio::test]
async fn legacy_cloud_files_are_cleaned_up_once_per_launch() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let mut a = make_device("device-a", drive.clone()).await;
    a.engine.sync_now().await.unwrap();

    let legacy = "device.device-a.app_categories.json";
    drive.upsert_by_name(legacy, b"[]").await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert!(
        drive.find_by_name(legacy).await.unwrap().is_some(),
        "这次启动已经清理过"
    );

    // 在同一个数据库上重新建引擎，相当于重启
    a.engine = Arc::new(SyncEngine::with_backend(
        a.pool.clone(),
        crate::memory::MemoryHandle::new(Some(a.mem.clone()), Default::default()),
        CloudBackend::from(DriveClient::with_fake_drive(
            Arc::clone(&drive),
            a.pool.clone(),
        )),
        "device-a".into(),
    ));
    a.engine.sync_now().await.unwrap();
    assert!(drive.find_by_name(legacy).await.unwrap().is_none());
}

/// 清理旧文件失败（列文件时出错）：这一轮照常上传，下一轮再清理。
#[tokio::test]
async fn a_failed_legacy_cleanup_does_not_stop_the_push_and_runs_again() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let legacy = "device.device-a.process_paths.json";
    drive.upsert_by_name(legacy, b"{}").await.unwrap();
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;
    let cloud = a.engine.cloud();

    drive.fail_next_list();
    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .expect("清理失败不影响上传");
    assert!(drive.find_by_name(legacy).await.unwrap().is_some());
    let day_file = drive_day_file("device-a", today);
    assert!(drive.find_by_name(&day_file).await.unwrap().is_some());
    assert_eq!(outbox_count(&a.pool).await, 0);

    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(
        drive.find_by_name(legacy).await.unwrap().is_none(),
        "上一轮失败了，这一轮再清理"
    );
}

/// 版本文件传不上去：这一轮到此为止，报出上传的错，outbox 的文件一个都不传。
#[tokio::test]
async fn a_failed_version_upload_ends_the_push_round() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;

    drive.fail_next_upserts(1);
    let err = a
        .engine
        .sync_now()
        .await
        .expect_err("版本文件传不上去，这一轮报错");

    assert!(
        matches!(err, crate::error::Error::DriveHttp { status: 500, .. }),
        "{err:?}"
    );
    assert_eq!(outbox_count(&a.pool).await, 1);
    assert!(drive.list_appdata_files("").await.unwrap().is_empty());
}

/// 设置读不出来：push 报错，待上传的行留着（pull 这时按默认值走，见
/// `pull_uses_default_settings_when_settings_cannot_be_read`）。
#[tokio::test]
async fn push_fails_when_settings_cannot_be_read() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;
    a.pool
        .0
        .call(|conn| conn.execute("DELETE FROM settings_store", []).db())
        .await
        .unwrap();

    a.engine
        .sync_now()
        .await
        .expect_err("读不出设置，push 报错");

    assert_eq!(outbox_count(&a.pool).await, 1);
    assert!(drive
        .find_by_name(&drive_day_file("device-a", captured))
        .await
        .unwrap()
        .is_none());
}

/// 先把版本文件传掉，再打开 AI 总结同步、写一段日报、记一条活动，返回活动的时间。
/// 下一轮第一个上传的是 AI 总结文件。
async fn queue_an_ai_summary_and_an_activity(dev: &TestDevice) -> DateTime<Local> {
    publish_version_file(dev).await;
    enable_ai_summaries_sync(dev).await;
    dev.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-07-05',0,'上午',9,12,'日报','m','ok',NULL,
                         '2026-07-05T10:00:00Z')",
                [],
            )
            .db()
        })
        .await
        .unwrap();
    let captured = Local::now();
    insert_sealed(dev, "Code", captured, 30).await;
    captured
}

/// AI 总结传不上去只记日志：同一轮 outbox 的文件照常上传，这一轮算成功。
#[tokio::test]
async fn a_failed_optional_dataset_does_not_stop_the_outbox_files() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let captured = queue_an_ai_summary_and_an_activity(&a).await;

    drive.fail_next_upserts(1);
    super::super::push::PushRound::run(&a.engine.inner, &a.engine.cloud(), None)
        .await
        .expect("这一轮算成功");

    assert!(
        drive
            .find_by_name("device.device-a.ai_summaries.json")
            .await
            .unwrap()
            .is_none(),
        "失败的是 AI 总结文件"
    );
    assert!(drive
        .find_by_name(&drive_day_file("device-a", captured))
        .await
        .unwrap()
        .is_some());
    assert_eq!(outbox_count(&a.pool).await, 0);
}

/// AI 总结传不上去就不记指纹：下一轮重传。
#[tokio::test]
async fn a_failed_ai_summaries_upload_is_retried_next_round() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    queue_an_ai_summary_and_an_activity(&a).await;
    let name = "device.device-a.ai_summaries.json";
    let cloud = a.engine.cloud();

    drive.fail_next_upserts(1);
    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(drive.find_by_name(name).await.unwrap().is_none());

    super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(drive.find_by_name(name).await.unwrap().is_some());
}

/// 一个文件生成不了（图标文件）：只跳过它，它的行留在 outbox，这一轮报错；
/// 同一批别的文件照常上传，它们的行删掉。
#[tokio::test]
async fn a_file_that_cannot_be_built_does_not_stop_the_other_files() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    make_the_icons_file_fail_to_build(&a).await;
    let now = Local::now();
    let days: Vec<DateTime<Local>> = (0..4).map(|n| now - Duration::days(n)).collect();
    let cloud = a.engine.cloud();

    // 文件的顺序每轮都不一样。图标文件排在最后时，看不出它挡没挡住别的文件，所以跑十轮
    for _ in 0..10 {
        // 图标那一行失败后要等重试，拨回过去
        a.pool
            .0
            .call(|conn| {
                conn.execute(
                    "UPDATE sync_outbox SET next_retry_at = '1970-01-01T00:00:00+00:00'",
                    [],
                )
                .db()
            })
            .await
            .unwrap();
        for day in &days {
            insert_sealed(&a, "Code", *day, 30).await;
        }

        let err = super::super::push::PushRound::run(&a.engine.inner, &cloud, None)
            .await
            .expect_err("图标文件生成不了，这一轮报错");

        assert!(err.to_string().contains("app_icons"), "{err}");
        assert_eq!(outbox_entities(&a.pool).await, vec!["app_icon"]);
    }
    for day in &days {
        assert!(drive
            .find_by_name(&drive_day_file("device-a", *day))
            .await
            .unwrap()
            .is_some());
    }
}
