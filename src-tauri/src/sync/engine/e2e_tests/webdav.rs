//! 用 WebDAV 同步（ADR-0007、ADR-0008）：只下载改过的文件，下载失败的补上，换到 WebDAV 后重传。
//!
//! 几台设备共用一个假 WebDAV 服务器，引擎走真的 push / pull；pull 靠 manifest 文件找改动。

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{Duration, Local};
use rusqlite::OptionalExtension;

use super::fixtures::{
    count_for_device, enable_ai_summaries_sync, enable_optional_sync, gets_since, insert_sealed,
    insert_two_memory_sessions, make_device, make_webdav_device, publish_version_file,
    sum_secs_for_device, webdav_day_file, TestDevice,
};
use crate::repo::sync::sync_cursor;
use crate::storage::SqliteResultExt;
use crate::sync::backend_switch::{switch_backend, NewBackend};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::{Call, FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;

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
    b.engine.sync_now().await.unwrap(); // 这一版没有要处理的了：记下清单的时间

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
#[tokio::test]
async fn webdav_a_version_one_second_later_is_still_merged() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    publish_version_file(&b).await;
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    // 时钟走一秒就按住：A 第二轮写的文件全落在第一版 manifest 之后的那一秒里
    dav.seed_file("tick", b"").await;
    dav.hold_clock(true).await;
    insert_sealed(&a, "Chrome", today, 60).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 2);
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

/// 同一次推送的两个文件，前一个合并了、后一个下载失败：下一轮只补后一个。
#[tokio::test]
async fn webdav_a_failed_file_of_the_same_push_is_retried_alone() {
    let (dav, b, yesterday, today) = webdav_peer_with_two_day_files().await;

    dav.fail_gets_under(Some((today.as_str(), 500))).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        day_file_gets_since(&dav, from).await,
        vec![yesterday, today.clone()]
    );
    assert_eq!(count_for_device(&b, "device-a").await, 1, "昨天的合并了");

    dav.fail_gets_under(None).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(day_file_gets_since(&dav, from).await, vec![today]);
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

/// 插 `days` 天的活动，每天一条，从今天往前数。
async fn insert_days(dev: &TestDevice, days: i64) {
    for d in 0..days {
        insert_sealed(dev, "Code", Local::now() - Duration::days(d), 30).await;
    }
}

/// 调用记录里第 `from` 条往后下载的数据文件；清单不算。
async fn files_downloaded_since(dav: &FakeDav, from: usize) -> Vec<String> {
    let mut files = gets_since(dav, from).await;
    files.retain(|path| !path.starts_with("manifest."));
    files
}

/// B 拉完 A 才看到 C 的清单，两份清单的时间在同一秒：C 照常拉。
#[tokio::test]
async fn webdav_a_peer_from_the_same_second_is_not_skipped() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let c = make_webdav_device("device-c", dav.clone()).await;
    insert_days(&a, 1).await;
    a.engine.sync_now().await.unwrap();

    dav.hold_clock(true).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
    insert_days(&c, 1).await;
    c.engine.sync_now().await.unwrap();
    assert_eq!(
        dav.modified_time_of("manifest.device-a.json").await,
        dav.modified_time_of("manifest.device-c.json").await,
        "前置条件：两份清单在同一秒"
    );
    dav.hold_clock(false).await;

    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-c").await, 1);
}

/// 有的服务器改名以后保留上传那一刻的时间，C 的清单出现得晚、时间却比 A 的早：C 照常拉。
#[tokio::test]
async fn webdav_a_manifest_that_keeps_its_upload_time_is_not_skipped() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let c = make_webdav_device("device-c", dav.clone()).await;
    insert_days(&a, 1).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    insert_days(&c, 1).await;
    c.engine.sync_now().await.unwrap();
    dav.set_modified_time_of("manifest.device-c.json", "2026-05-15T10:00:00Z")
        .await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-c").await, 1);
}

/// A 每轮都有新推送：第一轮拉全部，之后每轮只下载改过的那一个文件。
#[tokio::test]
async fn webdav_an_active_peer_sends_only_its_changed_files() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_days(&a, 20).await;

    let mut per_round = Vec::new();
    for _ in 0..4 {
        insert_sealed(&a, "Chrome", Local::now(), 30).await;
        a.engine.sync_now().await.unwrap();
        let from = dav.calls().await.len();
        b.engine.sync_now().await.unwrap();
        per_round.push(files_downloaded_since(&dav, from).await.len());
    }
    // 第一轮除了 20 个日文件，还有版本、设备信息这些文件
    assert!(per_round[0] > 20, "{per_round:?}");
    assert_eq!(per_round[1..], [1, 1, 1]);
}

/// A 有一个文件一直下载失败：之后每轮只重试这一个，A 的其他文件和 C 的文件都不重下。
#[tokio::test]
async fn webdav_a_failing_file_is_the_only_one_downloaded_again() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let c = make_webdav_device("device-c", dav.clone()).await;
    insert_days(&a, 3).await;
    a.engine.sync_now().await.unwrap();
    insert_days(&c, 3).await;
    c.engine.sync_now().await.unwrap();

    let failing = webdav_day_file("device-a", Local::now());
    dav.fail_gets_under(Some((failing.as_str(), 500))).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 2);
    assert_eq!(count_for_device(&b, "device-c").await, 3);
    for _ in 0..3 {
        let from = dav.calls().await.len();
        b.engine.sync_now().await.unwrap();
        assert_eq!(files_downloaded_since(&dav, from).await, [failing.as_str()]);
    }

    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);
}

/// B 拉完 A 以后清空了数据，A 又推了一次：只回来 A 刚改过的那一天，清掉的历史不回来。
#[tokio::test]
async fn webdav_cleared_data_stays_cleared_when_the_peer_pushes() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_days(&a, 5).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 5);

    // 「清空数据」对活动做的事；整条命令还要删图标目录，这里用不着
    b.pool
        .0
        .call(|conn| conn.execute("DELETE FROM activities", []).db())
        .await
        .unwrap();
    insert_sealed(&a, "Chrome", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        2,
        "只有今天的两条：日文件是整份重写的"
    );
}

/// 第一次同步，每轮拉到第 10 个日文件 app 就退出：下次接着拉剩下的，几轮以后拉完。
#[tokio::test]
async fn webdav_a_first_sync_continues_after_the_app_quits() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_days(&a, 20).await;
    a.engine.sync_now().await.unwrap();

    for _ in 0..4 {
        let from = dav.calls().await.len();
        let tenth_download_started = async {
            while day_file_gets_since(&dav, from).await.len() < 10 {
                tokio::task::yield_now().await;
            }
        };
        // 丢掉还没跑完的这一轮，等于 app 退出
        tokio::select! {
            result = b.engine.sync_now() => result.unwrap(),
            _ = tenth_download_started => {}
        }
    }
    assert_eq!(count_for_device(&b, "device-a").await, 20);
}

/// 服务器每轮只放行 12 次下载，后面都回 503：下一轮接着拉剩下的，几轮以后拉完。
#[tokio::test]
async fn webdav_a_first_sync_continues_when_the_server_is_busy() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_days(&a, 20).await;
    a.engine.sync_now().await.unwrap();

    for _ in 0..4 {
        dav.allow_gets(12).await;
        b.engine.sync_now().await.unwrap();
    }
    assert_eq!(count_for_device(&b, "device-a").await, 20);
}

/// 用户在网页上删掉整个同步文件夹，或者只删掉 A 的清单，A 接着推送：B 不漏 A 的新活动，
/// 之后加入的 C 也拿得到删除以前的活动（ADR-0027）。
#[tokio::test(start_paused = true)]
async fn webdav_nothing_is_lost_after_the_manifest_is_deleted() {
    for whole_folder in [true, false] {
        let dav = Arc::new(FakeDav::new());
        let a = make_webdav_device("device-a", dav.clone()).await;
        let b = make_webdav_device("device-b", dav.clone()).await;
        let today = Local::now();
        for d in 3..6 {
            insert_sealed(&a, "Code", today - Duration::days(d), 30).await;
            a.engine.sync_now().await.unwrap();
        }
        b.engine.sync_now().await.unwrap();
        assert_eq!(count_for_device(&b, "device-a").await, 3);

        if whole_folder {
            dav.delete_sync_folder().await;
        } else {
            dav.delete_manifest_of("device-a").await;
        }
        // B 关着的时候，A 又推了 3 次
        for d in 0..3 {
            insert_sealed(&a, "Code", today - Duration::days(d), 30).await;
            a.engine.sync_now().await.unwrap();
        }

        b.engine.sync_now().await.unwrap();
        assert_eq!(count_for_device(&b, "device-a").await, 6, "{whole_folder}");
        let c = make_webdav_device("device-c", dav.clone()).await;
        c.engine.sync_now().await.unwrap();
        assert_eq!(count_for_device(&c, "device-a").await, 6, "{whole_folder}");
    }
}

/// 删掉同步文件夹以后，A 重新上传的不只是活动：以前传过的每种文件都传，AI 总结、聊天记录
/// 和屏幕记忆也在里面（ADR-0027）。
#[tokio::test(start_paused = true)]
async fn webdav_every_kind_of_file_is_uploaded_again_after_the_folder_is_deleted() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    enable_optional_sync(&a).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    insert_two_memory_sessions(&a).await;
    crate::ai::features::chat::store::create_conversation(&a.mem, "测试会话")
        .await
        .unwrap();
    a.pool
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
    a.engine.sync_now().await.unwrap();
    let before = files_in_manifest(&dav, "device-a").await;
    for file in [
        "ai_summaries.json",
        "chat.json",
        "memory/2026/2026-07-05.ndjson",
        "version.json",
    ] {
        assert!(before.contains(file), "{file} 本来就在云上");
    }

    dav.delete_sync_folder().await;
    insert_sealed(&a, "Chrome", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();

    let after = files_in_manifest(&dav, "device-a").await;
    assert!(
        after.is_superset(&before),
        "删除以前 {before:?}，以后 {after:?}"
    );
    for file in after {
        let path = format!("device-a/{file}");
        assert!(dav.file(&path).await.is_some(), "{path}");
    }
}

/// 云上这台设备的清单里列着哪些文件。
async fn files_in_manifest(dav: &FakeDav, device_id: &str) -> BTreeSet<String> {
    let body = dav
        .file(&format!("manifest.{device_id}.json"))
        .await
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let files = manifest["files"].as_object().unwrap();
    files.keys().cloned().collect()
}

/// A 是旧版本，不记推送次数：用户在网页上删了 A 的清单，A 从第 1 次重新数。B 重新拉 A，
/// 新活动不丢。
#[tokio::test]
async fn webdav_a_peer_that_counts_from_1_again_is_pulled_again() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let today = Local::now();
    for d in 0..2 {
        insert_sealed(&a, "Code", today - Duration::days(d), 30).await;
        a.engine.sync_now().await.unwrap();
    }
    for _ in 0..3 {
        b.engine.sync_now().await.unwrap();
    }
    assert_eq!(count_for_device(&b, "device-a").await, 2);

    dav.take_file("manifest.device-a.json").await.unwrap();
    sync_cursor::delete(&a.pool, "webdav.fake.push_count")
        .await
        .unwrap();
    insert_sealed(&a, "Chrome", today, 30).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);
}

/// A 的清单下载失败：只跳过 A，C 照常拉；A 的清单好了以后补上。
#[tokio::test]
async fn webdav_a_manifest_that_cannot_be_downloaded_skips_only_that_peer() {
    for status in [404, 500] {
        let dav = Arc::new(FakeDav::new());
        let a = make_webdav_device("device-a", dav.clone()).await;
        let b = make_webdav_device("device-b", dav.clone()).await;
        let c = make_webdav_device("device-c", dav.clone()).await;
        for dev in [&a, &c] {
            insert_days(dev, 1).await;
            dev.engine.sync_now().await.unwrap();
        }

        dav.fail_gets_under(Some(("manifest.device-a.json", status)))
            .await;
        b.engine
            .sync_now()
            .await
            .unwrap_or_else(|e| panic!("清单回 {status}，这一轮不该失败：{e}"));
        assert_eq!(count_for_device(&b, "device-c").await, 1, "{status}");

        dav.fail_gets_under(None).await;
        b.engine.sync_now().await.unwrap();
        assert_eq!(count_for_device(&b, "device-a").await, 1, "{status}");
    }
}

/// 只拉完一部分时写下的书签，旧版本（0.14.3 以前）也读得了，而且不会当成这一版拉完了。
#[tokio::test]
async fn webdav_a_partial_bookmark_can_be_read_by_older_versions() {
    /// 旧版本读书签用的结构：两个字段都必须有，多出来的字段不管。
    #[derive(serde::Deserialize)]
    struct OldBookmark {
        processed: u64,
        manifest_time: String,
    }

    let (dav, b, _yesterday, today) = webdav_peer_with_two_day_files().await;
    dav.fail_gets_under(Some((today.as_str(), 500))).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    let saved = sync_cursor::read(&b.pool, "webdav.fake.peer.device-a")
        .await
        .unwrap()
        .expect("有 A 的书签");
    let bookmarks: std::collections::BTreeMap<String, OldBookmark> =
        serde_json::from_str(&saved).expect("旧版本读得了");
    let core = bookmarks.get("core").expect("记下了拉完的那个文件");
    assert_eq!(core.processed, 0);
    assert_ne!(
        core.manifest_time,
        dav.modified_time_of("manifest.device-a.json").await,
        "时间一样，旧版本就会跳过这一版"
    );
}

/// 写书签时删掉旧版本的 WebDAV 游标。留着的话，退回旧版本以后它会拿游标当依据，漏掉没拉完的文件。
#[tokio::test]
async fn webdav_the_old_cursors_are_deleted_with_the_first_bookmark() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let old_cursors = ["version", "core", "site_rules", "super_categories"]
        .map(|dataset| format!("webdav.fake.pull.{dataset}"));
    for name in &old_cursors {
        sync_cursor::write(&b.pool, name, "2026-05-15T09:00:00Z")
            .await
            .unwrap();
    }
    insert_days(&a, 1).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    for name in &old_cursors {
        assert_eq!(sync_cursor::read(&b.pool, name).await.unwrap(), None);
    }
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
