//! 用 WebDAV 同步（ADR-0007、ADR-0008）：只下载改过的文件，下载失败的补上，换到 WebDAV 后重传。
//!
//! 几台设备共用一个假 WebDAV 服务器，引擎走真的 push / pull；pull 靠 manifest 文件找改动。

use std::sync::Arc;

use chrono::{DateTime, Duration, Local};
use rusqlite::OptionalExtension;

use super::fixtures::{
    count_for_device, enable_ai_summaries_sync, gets_since, insert_sealed, make_device,
    make_webdav_device, publish_version_file, sum_secs_for_device, webdav_day_file, TestDevice,
};
use crate::repo::sync::sync_cursor;
use crate::storage::SqliteResultExt;
use crate::sync::backend_switch::{switch_backend, NewBackend};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::{Call, FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;
use crate::sync::file_name::Dataset;

/// A push 3 行 → B pull 到 3 行；云上是 A 的日文件加根目录的 manifest 文件。
#[tokio::test]
async fn webdav_cross_device_push_pull_basic() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;

    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;
    insert_sealed(&a, "Chrome", captured, 60).await;
    insert_sealed(&a, "Slack", captured, 45).await;
    a.engine.sync_now().await.expect("A sync_now");
    b.engine.sync_now().await.expect("B sync_now");

    assert_eq!(count_for_device(&b, "device-a").await, 3);
    assert_eq!(sum_secs_for_device(&b, "device-a").await, 135);
    assert_eq!(count_for_device(&a, "device-b").await, 0);
    assert!(dav
        .file(&webdav_day_file("device-a", captured))
        .await
        .is_some());
    assert!(dav.file("manifest.device-a.json").await.is_some());
}

/// 合并完、进度也记下之后，什么都没变的一轮只发一个 PROPFIND（ADR-0008）：
/// push 没东西不发请求，pull 看 manifest 文件的时间没变就不 GET。
#[tokio::test]
async fn webdav_idle_round_sends_one_propfind() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap(); // 报出、合并
    b.engine.sync_now().await.unwrap(); // 游标过了 manifest 时间：记下进度

    let before = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
    assert_eq!(count_for_device(&b, "device-a").await, 1);
}

/// A 两个日文件只改了一个：B 只 GET manifest 文件和改了的那个。
#[tokio::test]
async fn webdav_pulls_only_the_files_that_changed() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let today = Local::now();
    let yesterday = today - Duration::days(1);
    insert_sealed(&a, "Code", yesterday, 30).await;
    insert_sealed(&a, "Code", today, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    insert_sealed(&a, "Chrome", today, 60).await;
    a.engine.sync_now().await.unwrap();
    let before = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();

    assert_eq!(
        gets_since(&dav, before).await,
        vec![
            "manifest.device-a.json".to_string(),
            webdav_day_file("device-a", today)
        ]
    );
    assert_eq!(count_for_device(&b, "device-a").await, 3);
}

/// A 的两版 manifest 文件在服务器上只差一秒：B 合并了第一版以后，第二版照样合并。
/// 游标要是不退一秒，第二版会被当成合并过的。
#[tokio::test]
async fn webdav_a_version_one_second_later_is_still_merged() {
    async fn core_cursor(dev: &TestDevice) -> DateTime<chrono::FixedOffset> {
        let name = dev.engine.cloud().pull_cursor_name(Dataset::Core);
        let cursor = sync_cursor::read_or_epoch(&dev.pool, &name).await.unwrap();
        DateTime::parse_from_rfc3339(&cursor).unwrap()
    }

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    publish_version_file(&b).await;
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let first = core_cursor(&b).await;

    // 时钟走一秒就按住：A 第二轮写的文件全落在第一版 manifest 之后的那一秒里
    dav.seed_file("tick", b"").await;
    dav.hold_clock(true).await;
    insert_sealed(&a, "Chrome", today, 60).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 2);
    assert_eq!(core_cursor(&b).await - first, Duration::seconds(1));
}

/// 下载失败的文件下一轮重试：失败的那几轮不能把进度记过去（ADR-0008 Pull 一节）。
#[tokio::test]
async fn webdav_a_failed_download_is_retried() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;
    a.engine.sync_now().await.unwrap();

    // 服务器上 A 的日文件暂时读不到：B 连着两轮下载失败
    let day = webdav_day_file("device-a", captured);
    let body = dav.take_file(&day).await.unwrap();
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 0);

    // 文件回来了，下一轮补上
    dav.seed_file(&day, &body).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
}

/// A 推上去昨天、今天两个日文件，返回服务器、B 和这两个文件的路径。
///
/// 同一份清单里的文件都报清单的时间，清单按路径排序，所以列表里昨天的在今天前面。
async fn webdav_peer_with_two_day_files() -> (Arc<FakeDav>, TestDevice, String, String) {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let today = Local::now();
    let yesterday = today - Duration::days(1);
    insert_sealed(&a, "Code", yesterday, 30).await;
    insert_sealed(&a, "Code", today, 30).await;
    a.engine.sync_now().await.unwrap();
    (
        dav,
        b,
        webdav_day_file("device-a", yesterday),
        webdav_day_file("device-a", today),
    )
}

/// 调用记录里第 `from` 条往后、A 的日文件的 GET 路径。
async fn day_file_gets_since(dav: &FakeDav, from: usize) -> Vec<String> {
    gets_since(dav, from)
        .await
        .into_iter()
        .filter(|path| path.starts_with("device-a/activities/"))
        .collect()
}

/// 同一时间的两个文件，前一个合并了、后一个下载失败：游标不能记到这个时间，下一轮重下后一个。
#[tokio::test]
async fn webdav_cursor_stays_before_a_failed_file_with_the_same_time() {
    let (dav, b, yesterday, today) = webdav_peer_with_two_day_files().await;

    dav.fail_gets_under(Some((today.as_str(), 500))).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        day_file_gets_since(&dav, from).await,
        vec![yesterday, today]
    );
    assert_eq!(count_for_device(&b, "device-a").await, 1, "昨天的合并了");
    let core_cursor = b.engine.cloud().pull_cursor_name(Dataset::Core);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &core_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z",
        "合并了的昨天和失败的今天同一时间：游标不动"
    );

    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        2,
        "下一轮补上今天的"
    );
}

/// 服务器忙（503）：这个数据集排在后面的文件这一轮不再下载，下一轮补上。
#[tokio::test]
async fn webdav_a_busy_server_stops_the_rest_of_the_dataset() {
    let (dav, b, yesterday, _today) = webdav_peer_with_two_day_files().await;

    dav.fail_gets_under(Some((yesterday.as_str(), 503))).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(day_file_gets_since(&dav, from).await, vec![yesterday]);
    assert_eq!(count_for_device(&b, "device-a").await, 0);

    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 2);
}

/// 别的下载失败（500）只跳过这一个文件：这个数据集排在后面的文件这一轮照常下载、合并。
#[tokio::test]
async fn webdav_a_failed_download_does_not_stop_the_rest_of_the_dataset() {
    let (dav, b, yesterday, today) = webdav_peer_with_two_day_files().await;

    dav.fail_gets_under(Some((yesterday.as_str(), 500))).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        day_file_gets_since(&dav, from).await,
        vec![yesterday, today]
    );
    assert_eq!(count_for_device(&b, "device-a").await, 1, "今天的合并了");

    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        2,
        "下一轮补上昨天的"
    );
}

/// 旧版本留下的书签照用：没有新文件就不下载，A 改了一个文件就只下载那一个。
#[tokio::test]
async fn webdav_bookmarks_from_older_versions_still_work() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let today = Local::now();
    for d in 0..3 {
        insert_sealed(&a, "Code", today - Duration::days(d), 30).await;
    }
    a.engine.sync_now().await.unwrap();

    // 0.14.3 写的书签：第 1 次推送的都合并过了
    let time = dav.modified_time_of("manifest.device-a.json").await;
    let merged = serde_json::json!({ "processed": 1, "manifest_time": time });
    let bookmarks = serde_json::json!({
        "version": merged, "core": merged, "site_rules": merged, "super_categories": merged,
    });
    sync_cursor::write(&b.pool, "webdav.fake.peer.device-a", &bookmarks.to_string())
        .await
        .unwrap();

    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    let gets = gets_since(&dav, from).await;
    assert!(
        gets.iter().all(|path| !path.contains("device-a")),
        "{gets:?}"
    );

    insert_sealed(&a, "Chrome", today, 30).await;
    a.engine.sync_now().await.unwrap();
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        gets_since(&dav, from).await,
        vec![
            "manifest.device-a.json".to_string(),
            webdav_day_file("device-a", today)
        ]
    );
}

/// A 改了文件，清单的时间却和 B 记下的一样：B 这一轮看不出来，A 下次推送时一起补上。
#[tokio::test]
async fn webdav_a_change_hidden_by_the_same_time_arrives_with_the_next_push() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let manifest = "manifest.device-a.json";
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let recorded = dav.modified_time_of(manifest).await;

    insert_sealed(&a, "Code", today - Duration::days(1), 30).await;
    a.engine.sync_now().await.unwrap();
    dav.set_modified_time_of(manifest, &recorded).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1, "这一轮看不出来");

    insert_sealed(&a, "Code", today - Duration::days(2), 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);
}

/// 应用组文件这一轮下载失败，它的成员文件下载成功：下一轮两个都补上，成员不丢。
#[tokio::test]
async fn webdav_a_member_file_waits_for_its_group_file() {
    let dav = Arc::new(FakeDav::new());
    let b = make_webdav_device("device-b", dav.clone()).await;
    let groups = serde_json::json!([{
        "id": "grp-fk", "displayName": "FK 组", "categoryId": null,
        "updatedAt": "2026-05-15T09:00:04Z", "deletedAt": null,
    }]);
    let members = serde_json::json!([{
        "processName": "ProcGrp-FK", "groupId": "grp-fk",
        "updatedAt": "2026-05-15T09:00:02Z", "deletedAt": null,
    }]);
    let manifest = serde_json::json!({
        "version": 1,
        "files": { "app_group_members.json": 1, "app_groups.json": 1 },
    });
    for (path, body) in [
        ("device-a/app_groups.json", groups),
        ("device-a/app_group_members.json", members),
        ("manifest.device-a.json", manifest),
    ] {
        dav.seed_file(path, body.to_string().as_bytes()).await;
    }

    dav.fail_gets_under(Some(("device-a/app_groups.json", 500)))
        .await;
    b.engine.sync_now().await.unwrap();
    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();

    let group_of_member: Option<String> = b
        .pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT m.group_id FROM app_group_members m
                   JOIN app_groups g ON g.id = m.group_id
                  WHERE m.process_name = 'ProcGrp-FK'",
                [],
                |r| r.get(0),
            )
            .optional()
            .db()
        })
        .await
        .unwrap();
    assert_eq!(group_of_member.as_deref(), Some("grp-fk"));
}

/// 下载清单时被限流，或者密码不对：停下整轮，不再下载别的设备的清单，设备页显示原因。
#[tokio::test]
async fn webdav_a_busy_server_on_a_manifest_ends_the_round() {
    for (status, prefix) in [(503, "[SERVER_BUSY] "), (401, "[CRED_EXPIRED] ")] {
        let dav = Arc::new(FakeDav::new());
        let a = make_webdav_device("device-a", dav.clone()).await;
        let b = make_webdav_device("device-b", dav.clone()).await;
        let c = make_webdav_device("device-c", dav.clone()).await;
        // B 先同步一次：推完自己的文件，也做完启动后的旧文件清理，下面就只剩拉取的请求
        b.engine.sync_now().await.unwrap();
        for dev in [&a, &c] {
            insert_sealed(dev, "Code", Local::now(), 30).await;
            dev.engine.sync_now().await.unwrap();
        }

        dav.fail_gets_under(Some(("manifest.device-a.json", status)))
            .await;
        let from = dav.calls().await.len();
        b.engine.sync_now().await.unwrap_err();
        assert_eq!(
            gets_since(&dav, from).await,
            vec!["manifest.device-a.json"],
            "{status}"
        );
        let last_error = b.engine.status().await.last_error.unwrap();
        assert!(last_error.starts_with(prefix), "{last_error}");
    }
}

/// 新开的账号，云上还没有同步根目录：两台设备照常同步。
#[tokio::test]
async fn webdav_sync_works_on_a_new_account() {
    let dav = Arc::new(FakeDav::without_root());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;

    b.engine.sync_now().await.expect("B 先同步：云上什么都没有");
    a.engine.sync_now().await.expect("A 第一次上传");
    b.engine.sync_now().await.expect("B 拉到 A");
    assert_eq!(count_for_device(&b, "device-a").await, 1);
}

/// 同一个库先用 Drive 同步过、再连 WebDAV：WebDAV 从头拉，AI 总结整份推上去，Drive 的
/// 进度一行不动（ADR-0011 §3）。要是 WebDAV 还读 Drive 的那几行，B 会跳过 A 的文件，
/// 也不推 AI 总结。
#[tokio::test]
async fn webdav_keeps_its_progress_apart_from_drive() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();

    // B 用 Drive 时留下的进度：游标比 A 的 manifest 文件时间晚；AI 总结推到过 Drive，
    // 指纹跟现在一样
    enable_ai_summaries_sync(&b).await;
    b.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-07-05',0,'深夜',0,6,'凌晨在写代码','m','ok',NULL,
                         '2026-07-05T10:00:00Z')",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    let drive_progress = [
        ("drive_files", "2099-01-01T00:00:00Z"),
        ("push.ai_summaries", "2026-07-05T10:00:00Z:1"),
    ];
    for (name, value) in drive_progress {
        sync_cursor::write(&b.pool, name, value).await.unwrap();
    }

    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 1, "A 的活动要拉到");
    assert!(
        dav.file("device-b/ai_summaries.json").await.is_some(),
        "AI 总结要推到 WebDAV"
    );
    for (name, value) in drive_progress {
        assert_eq!(
            sync_cursor::read_or_epoch(&b.pool, name).await.unwrap(),
            value,
            "{name}"
        );
    }
}

/// 用 Drive 推完一轮（outbox 清空了）再换到 WebDAV，不重启：同一个引擎的下一轮就把
/// 本机的每一天和整表文件都传到 WebDAV 上，存下的密码也能解开（ADR-0011 §2）。
#[tokio::test]
async fn switching_to_webdav_uploads_this_devices_history() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    let today = Local::now();
    let yesterday = today - Duration::days(1);
    insert_sealed(&a, "Code", yesterday, 30).await;
    insert_sealed(&a, "Code", today, 30).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        a.engine.status().await.pending,
        0,
        "推到 Drive 后 outbox 清空"
    );

    let to_webdav = NewBackend::WebDav {
        server_url: "https://dav.example.com/dav/",
        user: "me",
        password: "app-password",
    };
    // 跟连接命令一样：暂停同步，写库，换上新后端（这里连假服务器）
    let dav = Arc::new(FakeDav::new());
    let client = WebDavClient::with_fake_server(dav.clone(), a.pool.clone(), "device-a".into());
    {
        let mut paused = a.engine.pause_flushes().await;
        switch_backend(&a.pool, "device-a", to_webdav)
            .await
            .unwrap();
        paused.replace_cloud(CloudBackend::from(client));
    }
    a.engine.sync_now().await.unwrap();

    for path in [
        webdav_day_file("device-a", yesterday),
        webdav_day_file("device-a", today),
        "device-a/categories.json".to_string(),
        "device-a/meta.json".to_string(),
        "device-a/site_rules.json".to_string(),
    ] {
        assert!(dav.file(&path).await.is_some(), "{path}");
    }
}
