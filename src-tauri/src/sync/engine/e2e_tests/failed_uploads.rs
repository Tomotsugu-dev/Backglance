//! 上传失败以后：哪些行留在 outbox，什么时候重试，设备页上显示什么。

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{Duration, Local};

use super::fixtures::{
    count_for_device, gets_since, insert_sealed, make_device, make_webdav_device, outbox_count,
    publish_version_file, webdav_day_file,
};
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::{Call, FakeDav};

/// 任务 1：push 失败重试不变量。
/// 注入一次 upsert 失败 → sync_now 必须原样返回那次 500、失败行留在 outbox
/// （attempts=1、last_error 已记录、next_retry_at 推到未来）、status.last_error
/// 带 [TRANSIENT] 前缀、Drive 上不能出现半写文件；解除注入再 sync → 数据完整
/// 落 Drive、outbox 清空、last_error 清除。
#[tokio::test]
async fn push_transient_failure_keeps_outbox_then_recovers() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    publish_version_file(&a).await;

    let captured = Local::now();
    let day = captured.format("%Y-%m-%d").to_string();
    insert_sealed(&a, "Code", captured, 30).await;

    drive.fail_next_upserts(1);
    let failed_at = utc_now_rfc3339();
    let err = a
        .engine
        .sync_now()
        .await
        .expect_err("注入 upsert 失败时 sync_now 应报错");
    assert!(
        matches!(err, crate::error::Error::DriveHttp { status: 500, .. }),
        "sync_now 应原样返回上传时的 500，实际: {err:?}"
    );

    // Drive 上只有先传上去的版本文件：唯一一次 upsert 已被注入打断
    assert!(
        drive
            .list_appdata_files("")
            .await
            .unwrap()
            .iter()
            .all(|f| f.name == "device.device-a.version.json"),
        "失败的 push 不应在 Drive 留下半写文件"
    );

    // 失败行仍在 outbox：attempts 恰好 +1，last_error 记录了原始错误，
    // next_retry_at 被指数退避推到失败时刻之后（不会下个瞬间就重试）
    let (attempts, last_error, next_retry_at): (i64, Option<String>, String) = a
        .pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT attempts, last_error, next_retry_at FROM sync_outbox",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .db()
        })
        .await
        .unwrap();
    assert_eq!(attempts, 1, "一次失败后 attempts 应恰好为 1");
    let le = last_error.expect("失败行应记录 last_error");
    assert!(
        le.contains("injected transient failure"),
        "outbox.last_error 应含注入的原始错误文本: {le}"
    );
    assert!(
        next_retry_at.as_str() > failed_at.as_str(),
        "next_retry_at 应被退避推到失败时刻之后: {next_retry_at} <= {failed_at}"
    );

    // 引擎状态：错误分类为 [TRANSIENT]（500 属"等下个 tick 重试"而非重新登录）
    let status = a.engine.status().await;
    let status_err = status.last_error.expect("status 应带 last_error");
    assert!(
        status_err.starts_with("[TRANSIENT] "),
        "Drive 500 应归类 [TRANSIENT]，实际: {status_err}"
    );
    assert_eq!(status.pending, 1, "pending 应显示 1 行待推");

    // 解除注入（配额已在失败时耗尽,这里只需把退避时间拨回,模拟"到点重试"）
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "UPDATE sync_outbox SET next_retry_at = '1970-01-01T00:00:00+00:00'",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    a.engine.sync_now().await.expect("解除注入后 sync 应成功");

    // outbox 清空 + last_error 清除
    assert_eq!(outbox_count(&a.pool).await, 0, "重试成功后 outbox 应清空");
    let status = a.engine.status().await;
    assert!(
        status.last_error.is_none(),
        "重试成功后 last_error 应清空: {:?}",
        status.last_error
    );

    // 数据完整落 Drive：ndjson 文件存在且内容就是那一行 activity
    let files = drive.list_appdata_files("").await.unwrap();
    let ndjson = files
        .iter()
        .find(|f| f.name == format!("device.device-a.activities.{day}.ndjson"))
        .expect("Drive 上应出现当天的 activities ndjson");
    let body = drive.download(&ndjson.id).await.unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&body)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1, "文件应恰含 1 行 activity");
    let row: crate::sync::payload::ActivityPayload = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(row.process_name, "Code");
    assert_eq!(row.duration_secs, 30);
}

/// 云端空间满（507）或坚果云账号过期（403 + AccountExpired）：这一轮传第一个文件失败
/// 就停下，设备页拿到对应的前缀，outbox 行不加重试次数；用户处理好以后，下一轮照常传上去。
#[tokio::test]
async fn webdav_out_of_space_or_expired_account_waits_for_the_user() {
    for (status, body, prefix) in [
        (507, "", "[OUT_OF_SPACE] "),
        (
            403,
            "<s:exception>AccountExpired</s:exception>",
            "[ACCOUNT_EXPIRED] ",
        ),
    ] {
        let dav = Arc::new(FakeDav::new());
        let a = make_webdav_device("device-a", dav.clone()).await;
        let today = Local::now();
        let yesterday = today - Duration::days(1);
        insert_sealed(&a, "Code", yesterday, 30).await;
        insert_sealed(&a, "Code", today, 30).await;
        dav.fail_puts(Some((status, body))).await;

        a.engine.sync_now().await.expect_err("传不上去，这一轮报错");
        let puts = dav
            .calls()
            .await
            .iter()
            .filter(|c| matches!(c, Call::Put(_)))
            .count();
        assert_eq!(puts, 1, "{status}：第一个文件失败就停下");
        let last_error = a.engine.status().await.last_error.unwrap();
        assert!(last_error.starts_with(prefix), "{last_error}");
        let attempts: i64 = a
            .pool
            .0
            .call(|conn| {
                conn.query_row("SELECT MAX(attempts) FROM sync_outbox", [], |r| r.get(0))
                    .db()
            })
            .await
            .unwrap();
        assert_eq!(attempts, 0, "{status}：不算重试次数");

        // 用户清理了空间或续了费
        dav.fail_puts(None).await;
        a.engine.sync_now().await.unwrap();
        for day in [yesterday, today] {
            assert!(dav.file(&webdav_day_file("device-a", day)).await.is_some());
        }
        assert_eq!(a.engine.status().await.pending, 0);
    }
}

/// 服务器忙（503）：push 传第一个文件失败就停下，outbox 行不加重试次数，设备页显示云端
/// 限制了访问；pull 下第一个文件失败就停下，游标不动。服务器好了，下一轮都补上。
#[tokio::test]
async fn webdav_a_busy_server_ends_the_round() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    let today = Local::now();
    insert_sealed(&a, "Code", today - Duration::days(1), 30).await;
    insert_sealed(&a, "Code", today, 30).await;

    dav.fail_puts(Some((503, ""))).await;
    a.engine.sync_now().await.expect_err("服务器忙，这一轮报错");
    let puts = dav
        .calls()
        .await
        .iter()
        .filter(|c| matches!(c, Call::Put(_)))
        .count();
    assert_eq!(puts, 1, "第一个文件失败就停下");
    let last_error = a.engine.status().await.last_error.unwrap();
    assert!(last_error.starts_with("[SERVER_BUSY] "), "{last_error}");
    let attempts: i64 = a
        .pool
        .0
        .call(|conn| {
            conn.query_row("SELECT MAX(attempts) FROM sync_outbox", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap();
    assert_eq!(attempts, 0, "不算重试次数");
    dav.fail_puts(None).await;
    a.engine.sync_now().await.unwrap();

    dav.fail_gets_under(Some(("device-a/", 503))).await;
    let from = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    let day_file_gets = gets_since(&dav, from)
        .await
        .iter()
        .filter(|path| path.starts_with("device-a/"))
        .count();
    assert_eq!(day_file_gets, 1, "第一个文件失败就停下");
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 2);
}

/// 每天的文件失败过几次，日期早的在前。
async fn attempts_by_day(pool: &DbPool) -> Vec<i64> {
    pool.0
        .call(|conn| {
            conn.prepare(
                "SELECT attempts FROM sync_outbox ORDER BY json_extract(payload, '$.localDate')",
            )
            .db()?
            .query_map([], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
        })
        .await
        .unwrap()
}

/// 服务器拒绝每个文件（坚果云流量用完回 403、服务器出错回 500）：连着 3 个文件传不上去，
/// 这一轮就停下，后面的文件不试、不算失败。服务器好了，下一轮先传它们。
#[tokio::test]
async fn three_failed_uploads_in_a_row_end_the_round() {
    for (status, body) in [
        (403, "<s:exception>TrafficRateExhausted</s:exception>"),
        (500, ""),
    ] {
        let dav = Arc::new(FakeDav::new());
        let a = make_webdav_device("device-a", dav.clone()).await;
        publish_version_file(&a).await;
        let days: Vec<_> = (0..5)
            .rev()
            .map(|n| Local::now() - Duration::days(n))
            .collect();
        for day in &days {
            insert_sealed(&a, "Code", *day, 30).await;
        }

        dav.fail_puts(Some((status, body))).await;
        let from = dav.calls().await.len();
        a.engine.sync_now().await.expect_err("传不上去，这一轮报错");
        let tried: BTreeSet<String> = dav.calls().await[from..]
            .iter()
            .filter_map(|c| match c {
                Call::Put(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(tried.len(), 3, "{status}：{tried:?}");
        assert_eq!(attempts_by_day(&a.pool).await, [1, 1, 1, 0, 0], "{status}");

        dav.fail_puts(None).await;
        a.engine.sync_now().await.unwrap();
        for day in &days[3..] {
            assert!(dav.file(&webdav_day_file("device-a", *day)).await.is_some());
        }
    }
}

/// 几个文件自己传不上去，别的能传：中间成功一个就重新数，这一轮把每个文件都试一遍。
#[tokio::test]
async fn a_successful_upload_restarts_the_failure_count() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    publish_version_file(&a).await;
    let days: Vec<_> = (0..6)
        .rev()
        .map(|n| Local::now() - Duration::days(n))
        .collect();
    for day in &days {
        insert_sealed(&a, "Code", *day, 30).await;
    }

    // 第 3 天和第 6 天能传，其余 4 天传不上去
    let refused: Vec<String> = [0, 1, 3, 4]
        .iter()
        .map(|&i| days[i].format("%Y-%m-%d").to_string())
        .collect();
    dav.fail_puts_naming(&refused).await;
    a.engine
        .sync_now()
        .await
        .expect_err("有文件传不上去，这一轮报错");
    for i in [2, 5] {
        assert!(dav
            .file(&webdav_day_file("device-a", days[i]))
            .await
            .is_some());
    }
    assert_eq!(attempts_by_day(&a.pool).await, [1, 1, 1, 1]);
}

/// #280：上传连续失败 10 轮（失败是「下一轮可能自己好」的那类，这里用 500），这两天的文件算进
/// 设备页的「N 个文件失败」，但不放弃。服务器恢复、重试时间到了，下一轮同步就把它们的文件
/// 传上去，失败数归零，不用用户做什么。
#[tokio::test]
async fn rows_that_failed_10_times_upload_once_the_server_recovers() {
    /// 把 outbox 的重试时间拨回过去，相当于退避已经等完。
    async fn make_outbox_due(pool: &DbPool) {
        pool.0
            .call(|conn| {
                conn.execute(
                    "UPDATE sync_outbox SET next_retry_at = '1970-01-01T00:00:00+00:00'",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    publish_version_file(&a).await;
    let today = Local::now();
    let yesterday = today - Duration::days(1);
    insert_sealed(&a, "Code", yesterday, 30).await;
    insert_sealed(&a, "Chrome", yesterday, 60).await;
    insert_sealed(&a, "Code", today, 30).await;

    // 连续 10 轮上传失败
    dav.fail_puts(Some((500, ""))).await;
    for _ in 0..10 {
        make_outbox_due(&a.pool).await;
        a.engine.sync_now().await.expect_err("传不上去，这一轮报错");
    }
    let status = a.engine.status().await;
    assert_eq!(status.dead_letter, 2);
    assert_eq!(status.pending, 0);

    // 服务器恢复，重试时间到了
    dav.fail_puts(None).await;
    make_outbox_due(&a.pool).await;
    a.engine.sync_now().await.unwrap();
    for day in [yesterday, today] {
        assert!(dav.file(&webdav_day_file("device-a", day)).await.is_some());
    }
    let status = a.engine.status().await;
    assert_eq!(status.dead_letter, 0);
    assert_eq!(status.pending, 0);
}

/// 设备页的「重试」：失败满 8 次的行还在退避里，「立即同步」不选它们；点「重试」立刻上传，
/// 失败数归零。
#[tokio::test]
async fn retry_uploads_failed_rows_without_waiting() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    publish_version_file(&a).await;
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;

    dav.fail_puts(Some((500, ""))).await;
    for _ in 0..8 {
        a.pool
            .0
            .call(|conn| {
                conn.execute(
                    "UPDATE sync_outbox SET next_retry_at = '1970-01-01T00:00:00+00:00'",
                    [],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
        a.engine.sync_now().await.expect_err("传不上去");
    }
    assert_eq!(a.engine.status().await.dead_letter, 1);

    // 服务器恢复：还在退避里，立即同步不传
    dav.fail_puts(None).await;
    a.engine.sync_now().await.unwrap();
    assert!(dav
        .file(&webdav_day_file("device-a", today))
        .await
        .is_none());

    a.engine.retry_failed().await.unwrap();
    assert!(dav
        .file(&webdav_day_file("device-a", today))
        .await
        .is_some());
    let status = a.engine.status().await;
    assert_eq!(status.dead_letter, 0);
    assert_eq!(status.pending, 0);
}
