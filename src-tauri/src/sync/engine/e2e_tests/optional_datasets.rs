//! 可选数据集（AI 总结、聊天、屏幕记忆）：开关开着、关着、刚打开时各同步什么。

use std::sync::Arc;

use chrono::{Duration, Local};

use super::fixtures::{
    ai_summary_count, count_for_device, enable_ai_summaries_sync, enable_optional_sync,
    insert_sealed, insert_two_memory_sessions, make_device, make_webdav_device, outbox_count,
    TestDevice,
};
use crate::repo::test_util::DataDirOverride;
use crate::storage::SqliteResultExt;
use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
use crate::sync::cloud::webdav::FakeDav;
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;

/// 打开可选数据集开关：只把这一类的历史补上，别的类不受影响。
/// 清空过数据的机器尤其看得出来——其它设备的活动记录不该跟着回来。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn turning_on_a_dataset_pulls_only_that_dataset() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    // B 开着 AI 总结同步：推上去一条活动 + 一份日报
    enable_ai_summaries_sync(&b).await;
    insert_sealed(&b, "Code", Local::now(), 30).await;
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
    b.engine.sync_now().await.unwrap();

    // A 的开关关着：拉到 B 的活动，跳过 B 的日报
    a.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&a, "device-b").await, 1);
    assert_eq!(ai_summary_count(&a).await, 0, "开关关着不该拉到日报");

    // A 清空数据后打开 AI 总结开关，再同步
    crate::commands::storage::purge_local_data_impl(&a.pool, Some(&a.mem))
        .await
        .expect("purge_local_data");
    enable_ai_summaries_sync(&a).await;
    a.engine.sync_now().await.unwrap();

    assert_eq!(ai_summary_count(&a).await, 1, "打开开关后应补上 B 的日报");
    assert_eq!(
        count_for_device(&a, "device-b").await,
        0,
        "清空过的活动记录不该跟着回来"
    );
}

/// 用户在 A 改写一段日报：B 收到改写后的正文；
/// A 再拉到 B 那份还是旧正文的文件，修改也不会被盖回去。
#[tokio::test]
async fn edited_summary_reaches_other_device() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    enable_ai_summaries_sync(&a).await;
    enable_ai_summaries_sync(&b).await;

    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-07-05',0,'上午',9,12,'AI 写错的正文','m','ok',NULL,
                         '2026-07-05T10:00:00+00:00')",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    // B 同步两轮：第二轮把带着旧正文的这一行推进 B 自己的文件
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(summary_text(&b).await, "AI 写错的正文");

    crate::repo::ai_summaries::edit_content(&a.pool, "daily", "2026-07-05", 0, "用户改过的正文")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        summary_text(&a).await,
        "用户改过的正文",
        "A 拉到 B 的旧正文后，修改应还在"
    );

    b.engine.sync_now().await.unwrap();
    assert_eq!(
        summary_text(&b).await,
        "用户改过的正文",
        "B 应收到 A 的修改"
    );
}

async fn summary_text(dev: &TestDevice) -> String {
    dev.pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT content FROM ai_summaries
                  WHERE source = 'daily' AND local_date = '2026-07-05' AND segment_idx = 0",
                [],
                |r| r.get(0),
            )
            .db()
        })
        .await
        .unwrap()
}

/// 可选上云三数据集的双设备闭环:
/// A 产生 聊天会话+消息 / 屏幕记忆会话 / AI 日报 → sync → B 全部可见;
/// A 删会话(软删墓碑)→ sync → B 的会话消失、消息清空;
/// A 会话追加文本(ended_ts 推进)→ sync → B 侧文本更新(LWW)。
#[tokio::test]
async fn optional_datasets_cross_device_roundtrip() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    let b = make_device("device-b", Arc::clone(&drive)).await;
    enable_optional_sync(&a).await;
    enable_optional_sync(&b).await;

    // — A: 聊天一问一答 —
    let conv = crate::ai::features::chat::store::create_conversation(&a.mem, "测试会话")
        .await
        .unwrap();
    crate::ai::features::chat::store::append_user(&a.mem, conv, "上周看了什么?", None)
        .await
        .unwrap();
    crate::ai::features::chat::store::append_assistant(
        &a.mem,
        conv,
        "看了三个视频 [1]",
        &[],
        false,
        crate::ai::features::chat::store::MsgUsage {
            prompt: 200,
            completion: 80,
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();

    // — A: 一条屏幕记忆会话 —
    a.mem
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO text_sessions(local_date, started_ts, ended_ts, app_id, title, text, guid)
                 VALUES ('2026-07-05','t0','t1','code','标题甲','秘密订单编号八八四二',
                         lower(hex(randomblob(16))))",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();

    // — A: 一段日报 —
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
    b.engine.sync_now().await.unwrap();

    // B: 聊天可见
    let convs = crate::ai::features::chat::store::list_conversations(&b.mem)
        .await
        .unwrap();
    assert_eq!(convs.len(), 1, "B 应看到 A 的会话");
    assert_eq!(convs[0].title, "测试会话");
    let msgs = crate::ai::features::chat::store::get_messages(&b.mem, convs[0].id)
        .await
        .unwrap();
    assert_eq!(msgs.len(), 2, "两条消息都应到位");
    // B: 屏幕记忆可搜(FTS 触发器在 INSERT 时生效)+ 标了来源设备
    let (hits, origin): (i64, String) = b
        .mem
        .0
        .call(|conn| {
            let hits: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM text_sessions_fts WHERE text_sessions_fts MATCH '八八四二'",
                    [],
                    |r| r.get(0),
                )
                .db()?;
            let origin: String = conn
                .query_row(
                    "SELECT origin_device FROM text_sessions LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .db()?;
            Ok((hits, origin))
        })
        .await
        .unwrap();
    assert_eq!(hits, 1, "B 的 FTS 应能搜到 A 的屏幕文字");
    assert_eq!(origin, "device-a");
    // B: 日报可见
    let n: i64 = b
        .pool
        .0
        .call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM ai_summaries", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap();
    assert_eq!(n, 1, "B 应看到 A 的日报行");

    // — A 删会话 → 墓碑传播 —
    crate::ai::features::chat::store::delete_conversation(&a.mem, conv)
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let convs = crate::ai::features::chat::store::list_conversations(&b.mem)
        .await
        .unwrap();
    assert!(convs.is_empty(), "删除应传播到 B");
    let msg_left: i64 = b
        .mem
        .0
        .call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM chat_messages", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap();
    assert_eq!(msg_left, 0, "墓碑落地应清掉 B 的消息");

    // — A 的记忆会话增长(text/ended_ts 更新)→ B 侧 LWW 覆盖 —
    a.mem
        .0
        .call(|conn| {
            conn.execute(
                "UPDATE text_sessions SET text = text || ' 新增行', ended_ts = 't2'",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let text: String = b
        .mem
        .0
        .call(|conn| {
            conn.query_row("SELECT text FROM text_sessions LIMIT 1", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap();
    assert!(text.contains("新增行"), "会话增长应覆盖到 B: {text}");
}

/// 往 outbox 加一行 memory，标记那天的记忆文件要重传。
async fn enqueue_memory_day(dev: &TestDevice, day: &str) {
    let payload = serde_json::json!({ "localDate": day }).to_string();
    let day = day.to_string();
    dev.pool
        .0
        .call(move |conn| {
            use crate::repo::sync::outbox::{enqueue, OutboxEntity, OutboxOp};
            enqueue(conn, OutboxOp::Upsert, OutboxEntity::Memory, &day, &payload).db()
        })
        .await
        .unwrap();
}

/// 删掉先结束的会话，指纹（最大的 ended_ts）不变；outbox 里的 memory 行让那天的文件照样重传。
#[tokio::test]
async fn memory_outbox_row_uploads_that_day() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    enable_optional_sync(&a).await;
    insert_two_memory_sessions(&a).await;
    a.engine.sync_now().await.unwrap();

    a.mem
        .0
        .call(|conn| {
            conn.execute("DELETE FROM text_sessions WHERE guid = 'g1'", [])
                .db()
        })
        .await
        .unwrap();
    enqueue_memory_day(&a, "2026-07-05").await;
    a.engine.sync_now().await.unwrap();

    let file = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.name == "device.device-a.memory.2026-07-05.ndjson")
        .expect("那天的记忆文件应在云端");
    let body = String::from_utf8(drive.download(&file.id).await.unwrap()).unwrap();
    assert!(!body.contains("g1"), "删掉的会话应从云端文件消失: {body}");
    assert!(body.contains("g2"), "没删的会话应留着: {body}");
    assert_eq!(outbox_count(&a.pool).await, 0);
}

/// 屏幕记忆同步关着时，memory 行直接删掉：不上传，也不留在 outbox 里。
#[tokio::test]
async fn memory_outbox_rows_are_dropped_when_sync_is_off() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let a = make_device("device-a", Arc::clone(&drive)).await;
    insert_two_memory_sessions(&a).await;
    enqueue_memory_day(&a, "2026-07-05").await;
    a.engine.sync_now().await.unwrap();

    assert_eq!(outbox_count(&a.pool).await, 0);
    let files = drive.list_appdata_files("").await.unwrap();
    assert!(
        !files.iter().any(|f| f.name.contains(".memory.")),
        "开关关着不应上传记忆文件"
    );
}

/// 屏幕记忆同步开着、记忆库用不了：memory 行留在 outbox 里，也不挡住后面的活动。
/// 记忆库好了以后，memory 行照样推上去，删掉的会话从云端文件里消失。
#[tokio::test]
async fn memory_outbox_rows_wait_while_the_memory_db_is_off() {
    let drive = Arc::new(InMemoryDriveStore::default());
    let mut a = make_device("device-a", Arc::clone(&drive)).await;
    enable_optional_sync(&a).await;
    insert_two_memory_sessions(&a).await;
    a.engine.sync_now().await.unwrap();

    // 删掉 g1，那天的文件要重传。再加 200 天，memory 行比一轮读的行数多，活动排在它们后面
    a.mem
        .0
        .call(|conn| {
            conn.execute("DELETE FROM text_sessions WHERE guid = 'g1'", [])
                .db()
        })
        .await
        .unwrap();
    enqueue_memory_day(&a, "2026-07-05").await;
    let first = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    for n in 0..200 {
        enqueue_memory_day(&a, &(first + Duration::days(n)).to_string()).await;
    }
    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;

    // 下次启动，记忆库用不了
    a.engine = Arc::new(SyncEngine::with_backend(
        a.pool.clone(),
        crate::memory::MemoryHandle::off_for_test().await,
        CloudBackend::from(DriveClient::with_fake_drive(
            Arc::clone(&drive),
            a.pool.clone(),
        )),
        "device-a".into(),
    ));
    a.engine.sync_now().await.unwrap();
    assert_eq!(outbox_count(&a.pool).await, 201, "memory 行应该都留着");
    let activities = format!(
        "device.device-a.activities.{}.ndjson",
        captured.format("%Y-%m-%d")
    );
    let files = drive.list_appdata_files("").await.unwrap();
    assert!(
        files.iter().any(|f| f.name == activities),
        "活动应该照样推上去"
    );

    // 再下次启动，记忆库好了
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
    assert_eq!(outbox_count(&a.pool).await, 0);
    let file = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.name == "device.device-a.memory.2026-07-05.ndjson")
        .expect("那天的记忆文件应在云端");
    let body = String::from_utf8(drive.download(&file.id).await.unwrap()).unwrap();
    assert!(!body.contains("g1"), "删掉的会话应从云端文件消失: {body}");
}

/// B 的 AI 总结开关关着时先同步过，打开开关后要补上 A 的日报，而清空过的活动不能跟着
/// 回来（ADR-0006：开关打开后只有这类数据从停下的地方接着拉）。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn webdav_turning_on_a_dataset_pulls_its_history() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;

    // A 开着 AI 总结同步：推上去一条活动 + 一份日报
    enable_ai_summaries_sync(&a).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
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

    // B 的开关关着：拉到活动、跳过日报；第二轮记下进度
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
    assert_eq!(ai_summary_count(&b).await, 0, "开关关着不该拉到日报");

    // B 清空数据后打开 AI 总结开关，再同步
    crate::commands::storage::purge_local_data_impl(&b.pool, Some(&b.mem))
        .await
        .expect("purge_local_data");
    enable_ai_summaries_sync(&b).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(ai_summary_count(&b).await, 1, "打开开关后应补上 A 的日报");
    assert_eq!(
        count_for_device(&b, "device-a").await,
        0,
        "清空过的活动记录不该跟着回来"
    );
}
