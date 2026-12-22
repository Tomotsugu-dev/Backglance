//! 端到端集成测试：同一个 tokio runtime 里 spin 出多个独立"设备"，共享一个
//! [`InMemoryDriveStore`]，验证 push / pull / tombstone / 幂等等跨设备语义。
//!
//! 每个 [`TestDevice`] 有自己的：
//! - in-memory SQLite DB（独立 connection，互不可见）
//! - device_id（注入到 [`SyncEngine::with_backend`] 的 self_id）
//! - fake auth token（直接 INSERT auth_state 表，绕过 OAuth）
//!
//! 共享：
//! - 一个 [`InMemoryDriveStore`]（模拟 Drive appDataFolder）；文件末尾 WebDAV 一节
//!   换成一个假 WebDAV 服务器 [`FakeDav`]
//!
//! 跟 Plan B/C 的 `#[cfg(test)] mod tests` 不同 —— 那些测的是 pure 函数；这里测的是
//! "多个 SyncEngine 互相 push/pull 时整体行为正确"。

use std::sync::Arc;

use chrono::{DateTime, Duration, Local, Timelike};

use crate::repo::sync::sync_cursor;
use crate::repo::test_util::DataDirOverride;
use crate::storage::{migrations, utc_now_rfc3339, DbPool, SqliteResultExt};
use crate::sync::backend_switch::{switch_backend, NewBackend};
use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
use crate::sync::cloud::webdav::{save_test_credentials, Call, FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;
use crate::sync::file_name::Dataset;

struct TestDevice {
    pool: DbPool,
    mem: crate::memory::MemoryDb,
    engine: Arc<SyncEngine>,
    self_id: String,
}

async fn make_device(self_id: &str, drive: Arc<InMemoryDriveStore>) -> TestDevice {
    let pool = DbPool::open_in_memory().await.unwrap();
    migrations::run(&pool).await.unwrap();
    inject_fake_auth(&pool).await;
    // e2e 用内存记忆库:可选数据集默认关,不影响既有用例;开了开关的用例直接用
    let mem = crate::memory::MemoryDb::open_in_memory().await.unwrap();
    let engine = Arc::new(SyncEngine::with_backend(
        pool.clone(),
        crate::memory::MemoryHandle::new(Some(mem.clone()), Default::default()),
        CloudBackend::from(DriveClient::with_fake_drive(drive, pool.clone())),
        self_id.to_string(),
    ));
    TestDevice {
        pool,
        mem,
        engine,
        self_id: self_id.to_string(),
    }
}

/// 打开某设备的可选上云三挡(测试用:直接写 settings)。
async fn enable_optional_sync(dev: &TestDevice) {
    let mut cfg = crate::repo::settings::load(&dev.pool).await.unwrap();
    cfg.sync_ai_summaries = true;
    cfg.sync_chat_history = true;
    cfg.sync_screen_memory = true;
    crate::repo::settings::save(&dev.pool, &cfg).await.unwrap();
}

/// 只打开 AI 总结这一挡（测试用:直接写 settings）。
async fn enable_ai_summaries_sync(dev: &TestDevice) {
    let mut cfg = crate::repo::settings::load(&dev.pool).await.unwrap();
    cfg.sync_ai_summaries = true;
    crate::repo::settings::save(&dev.pool, &cfg).await.unwrap();
}

async fn ai_summary_count(dev: &TestDevice) -> i64 {
    dev.pool
        .0
        .call(|conn| {
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM ai_summaries", [], |r| r.get(0))
                .db()?;
            Ok(n)
        })
        .await
        .unwrap()
}

/// INSERT 一行 fake auth_state，让 [`auth::ensure_valid_token`] 走"未过期"分支
/// 直接返回 fake-access-token，绕开 OAuth refresh 网络调用。
///
/// 注意：`read_auth_state` 要求 uid / refresh_token_enc / access_token / expires_at
/// 四列**全部** Some，否则 NotSignedIn 走 push 静默跳过分支。fake refresh_token_enc 用任意非空
/// blob 即可，测试场景永远不会触发 refresh 路径（expires_at 远未来）。
async fn inject_fake_auth(pool: &DbPool) {
    let exp = (chrono::Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
    pool.0
        .call(move |conn| {
            conn.execute(
                "UPDATE auth_state
                 SET uid = 'test-uid', email = 'test@example.com',
                     refresh_token_enc = ?1,
                     access_token = 'fake-access-token', expires_at = ?2
                 WHERE id = 1",
                rusqlite::params![&[0u8; 16][..], exp],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
}

/// 先同步一次，把版本文件传上去（ADR-0024）。每轮最先传版本文件，不先传掉，
/// 之后注入的上传失败就会落在它身上，而不是要测的文件上。
async fn publish_version_file(dev: &TestDevice) {
    dev.engine.sync_now().await.unwrap();
}

/// 插一行 sealed activity（origin='local'）+ 入一条对应 outbox，
/// 模拟 capture loop seal 完一个 session 后的 DB 状态。
async fn insert_sealed(
    dev: &TestDevice,
    process: &str,
    started: DateTime<Local>,
    duration_secs: i64,
) -> i64 {
    let self_id = dev.self_id.clone();
    let process = process.to_string();
    let started_str = started.to_rfc3339();
    let ended = started + Duration::seconds(duration_secs);
    let ended_str = ended.to_rfc3339();
    let local_date = started.format("%Y-%m-%d").to_string();
    let local_hour = started.hour() as u8;
    let now = utc_now_rfc3339();
    let local_date_for_outbox = local_date.clone();
    dev.pool
        .0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO activities(
                    started_at, ended_at, duration_secs, local_date, local_hour,
                    process_name, window_title, category_id, device_id, updated_at, origin
                 ) VALUES(?, ?, ?, ?, ?, ?, '', 'other', ?, ?, 'local')",
                rusqlite::params![
                    started_str,
                    ended_str,
                    duration_secs,
                    local_date,
                    local_hour,
                    process,
                    self_id,
                    now,
                ],
            )
            .db()?;
            let id = conn.last_insert_rowid();
            let payload = serde_json::json!({ "localDate": local_date_for_outbox }).to_string();
            conn.execute(
                "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                 VALUES('upsert', 'activity', ?, ?, ?, 0, ?)",
                rusqlite::params![id.to_string(), payload, now, now],
            )
            .db()?;
            Ok(id)
        })
        .await
        .unwrap()
}

async fn count_for_device(dev: &TestDevice, device_id: &str) -> i64 {
    let device_id = device_id.to_string();
    dev.pool
        .0
        .call(move |conn| {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM activities WHERE device_id = ?1",
                    rusqlite::params![device_id],
                    |r| r.get(0),
                )
                .db()?;
            Ok(n)
        })
        .await
        .unwrap()
}

async fn sum_secs_for_device(dev: &TestDevice, device_id: &str) -> i64 {
    let device_id = device_id.to_string();
    dev.pool
        .0
        .call(move |conn| {
            let n: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(duration_secs), 0) FROM activities WHERE device_id = ?1",
                    rusqlite::params![device_id],
                    |r| r.get(0),
                )
                .db()?;
            Ok(n)
        })
        .await
        .unwrap()
}

async fn signed_in(dev: &TestDevice) -> bool {
    crate::sync::backend_switch::current_state(&dev.pool)
        .await
        .unwrap()
        .signed_in
}

/// Test 1：A push 3 行 → B pull → B 看到 3 行 mirror，self 也保留 3 行；A/B 互不串
#[tokio::test]
async fn cross_device_push_pull_basic() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;
    insert_sealed(&a, "Chrome", captured, 60).await;
    insert_sealed(&a, "Slack", captured, 45).await;

    a.engine
        .sync_now()
        .await
        .expect("A sync_now should succeed");
    b.engine
        .sync_now()
        .await
        .expect("B sync_now should succeed");

    assert_eq!(
        count_for_device(&b, "device-a").await,
        3,
        "B 应 mirror A 的 3 行"
    );
    assert_eq!(
        sum_secs_for_device(&b, "device-a").await,
        135,
        "B mirror 总秒数应 = 30+60+45"
    );
    // A 自己的行保留
    assert_eq!(count_for_device(&a, "device-a").await, 3);
    // B 没自己的本地行（只有 A 的 mirror）
    assert_eq!(count_for_device(&b, "device-b").await, 0);
    // A 不该 pull 出 B 的（因为 B 没 push）
    assert_eq!(count_for_device(&a, "device-b").await, 0);
}

/// Test 2：A push 5 行 → B pull (mirror 5) → A purge_cloud_data → B sync → B mirror 清空
// 一并清空会删 <数据目录> 下的 icons 和 screenshots，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn tombstone_clear_cloud() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    for p in ["Code", "Chrome", "Slack", "Figma", "Terminal"] {
        insert_sealed(&a, p, captured, 30).await;
    }
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 5);

    // 截图目录里放一张，验证「一并清空」连截图一起删
    let shots_dir = crate::storage::db_path_dir().unwrap().join("screenshots");
    std::fs::create_dir_all(&shots_dir).unwrap();
    let shot = shots_dir.join("a.png");
    std::fs::write(&shot, b"png").unwrap();

    // A 调 purge_cloud_data —— 删 Drive 上自己的文件 + 上传 tombstone + 本机一并清空
    crate::commands::storage::purge_cloud_data_impl(&a.pool, &a.engine, None, Some(&a.mem), false)
        .await
        .expect("purge_cloud_data");
    assert_eq!(count_for_device(&a, "device-a").await, 0);
    assert!(!shot.exists(), "一并清空应删掉截图");
    assert!(!signed_in(&a).await, "移除本设备后应已退出登录");

    // B sync → pull tombstone → trim B 的 A-mirror
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        0,
        "B 的 A-mirror 应被 tombstone 触发 DELETE 干净"
    );
}

/// A 从云端移除本设备并一并清空，再登回同一账号开启加密：清理本机云端文件时墓碑留着，
/// 一直离线的 C 上线后照样删掉 A 的旧记录（ADR-0023）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn clearing_own_files_for_encryption_keeps_the_tombstone() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let c = make_device("device-c", drive.clone()).await;
    for p in ["Code", "Chrome"] {
        insert_sealed(&a, p, Local::now(), 30).await;
    }
    a.engine.sync_now().await.unwrap();
    c.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&c, "device-a").await, 2);

    crate::commands::storage::purge_cloud_data_impl(&a.pool, &a.engine, None, Some(&a.mem), false)
        .await
        .expect("purge_cloud_data");
    inject_fake_auth(&a.pool).await;
    a.engine
        .enable_encryption("tombstone-passphrase".into())
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    assert!(drive
        .find_by_name("device.device-a.tombstone.json")
        .await
        .unwrap()
        .is_some());

    c.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&c, "device-a").await, 0);
}

/// 没登录时「从云端移除本设备」直接报错，本机什么都不动。
#[tokio::test]
async fn remove_device_requires_sign_in() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let captured = Local::now();
    for p in ["Code", "Chrome", "Slack"] {
        insert_sealed(&a, p, captured, 30).await;
    }
    crate::sync::backend_switch::sign_out(&a.pool)
        .await
        .unwrap();

    let res = crate::commands::storage::purge_cloud_data_impl(
        &a.pool,
        &a.engine,
        None,
        Some(&a.mem),
        false,
    )
    .await;
    assert!(res.is_err(), "没登录时应返回错误");
    assert_eq!(
        count_for_device(&a, "device-a").await,
        3,
        "本机数据不应被动"
    );
}

/// Test 2b：keep_local=true 路径（换 Google 账号场景）
/// 云端文件全删 + tombstone 上传 + 对端 mirror 清，但本机数据完整保留。
#[tokio::test]
async fn purge_cloud_keep_local_preserves_local_data() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    for p in ["Code", "Chrome", "Slack"] {
        insert_sealed(&a, p, captured, 30).await;
    }
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);

    // keep_local=true：本机数据不动
    crate::commands::storage::purge_cloud_data_impl(&a.pool, &a.engine, None, Some(&a.mem), true)
        .await
        .expect("purge_cloud_data keep_local");

    // 本机的 3 行原样保留
    assert_eq!(
        count_for_device(&a, "device-a").await,
        3,
        "keep_local=true 时本机数据必须完整保留"
    );
    assert!(!signed_in(&a).await, "移除本设备后应已退出登录");

    // B sync → pull tombstone → B 的 A-mirror 仍被清（对端不知道本机要保留）
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        0,
        "对端仍按 tombstone 清 A 的 mirror（云端语义对外一致）"
    );

    // A 重新登录同一个账号再同步，会拉到自己的 tombstone：本机的 tombstone 不执行，承诺保留的数据还在
    inject_fake_auth(&a.pool).await;
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&a, "device-a").await,
        3,
        "本机自己的 tombstone 不应执行"
    );
}

/// tombstone 跟其它文件一样按 modifiedTime 顺序处理：排在它后面的文件，就算带着
/// clearedAt 之前的行，也照常合并。这样结果不取决于文件碰巧落在哪一轮 pull。
#[tokio::test]
async fn tombstone_applies_in_file_order() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    for p in ["Code", "Chrome"] {
        insert_sealed(&a, p, captured, 30).await;
    }
    a.engine.sync_now().await.unwrap();

    // 别处上传了 A 的 tombstone（比如另一台设备把 A「从云端永久移除」）
    let cleared_at = crate::storage::utc_now_rfc3339();
    let tombstone = serde_json::to_vec(&serde_json::json!({ "clearedAt": cleared_at })).unwrap();
    drive
        .upsert_by_name("device.device-a.tombstone.json", &tombstone)
        .await
        .unwrap();

    // A 其实还开着：又记一段，当天文件整份重写，排到 tombstone 后面，里面仍带着之前的两行
    insert_sealed(&a, "Slack", captured, 30).await;
    a.engine.sync_now().await.unwrap();

    // B 第一次拉取，tombstone 和新文件落在同一轮：先执行 tombstone，再合并新文件
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);
}

/// Test 3：「清空数据」之后本机的历史不再从云端回来；其他设备上的副本原样保留。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn clear_data_does_not_pull_own_history_back() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    for p in ["Code", "Chrome", "Slack"] {
        insert_sealed(&a, p, captured, 30).await;
    }
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 3);

    crate::commands::storage::purge_local_data_impl(&a.pool, Some(&a.mem))
        .await
        .expect("purge_local_data");
    assert_eq!(count_for_device(&a, "device-a").await, 0);

    // 再同步两轮，什么都不该回来
    a.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&a, "device-a").await,
        0,
        "清空后本机历史不应从云端回来"
    );

    // B 那边 A 的副本一条不少
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&b, "device-a").await,
        3,
        "其他设备上的副本不受影响"
    );
}

/// 「清空数据」删的是数据，不是规则：其他设备上的分组和成员不受影响。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn clear_data_keeps_other_devices_groups() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    // 两台都用过 Code：各自建了分组和成员
    let captured = Local::now();
    for dev in [&a, &b] {
        crate::repo::classification::app_groups::ensure_group(&dev.pool, "Code")
            .await
            .unwrap();
        insert_sealed(dev, "Code", captured, 30).await;
    }
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    crate::commands::storage::purge_local_data_impl(&a.pool, Some(&a.mem))
        .await
        .expect("purge_local_data");
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    let (live_groups, live_members): (i64, i64) = b
        .pool
        .0
        .call(|conn| {
            // 分组 id 不一定等于进程名（别名表可能把 Code 归到规范名下），从成员表找
            let g = conn.query_row(
                "SELECT COUNT(*) FROM app_groups g
                 JOIN app_group_members m ON m.group_id = g.id
                 WHERE m.process_name = 'Code' AND g.deleted_at IS NULL",
                [],
                |r| r.get(0),
            )?;
            let m = conn.query_row(
                "SELECT COUNT(*) FROM app_group_members WHERE process_name = 'Code' AND deleted_at IS NULL",
                [],
                |r| r.get(0),
            )?;
            Ok((g, m))
        })
        .await
        .unwrap();
    assert_eq!(live_groups, 1, "A 清空数据后，B 的分组不应被删");
    assert_eq!(live_members, 1, "A 清空数据后，B 的成员不应被删");
}

/// 「清空数据」连记忆库一起清：帧登记、OCR 文字和它的全文索引、聊天记录。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn clear_data_clears_memory_db() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;

    // 一条帧登记 + 一条 OCR 会话（含行级留痕）
    a.mem
        .0
        .call(|conn| {
            conn.execute_batch(
                "INSERT INTO frames(id, path, ts, app_id, title, ocr_state)
                 VALUES (1, '2026-07-05/a.jpg', '2026-07-05T10:00:00+09:00', 'code', '标题甲', 1);
                 INSERT INTO text_sessions(id, local_date, started_ts, ended_ts, app_id, title, text)
                 VALUES (1, '2026-07-05', 't0', 't1', 'code', '标题甲', '秘密订单编号八八四二');
                 INSERT INTO session_frames(session_id, first_line_no, frame_id) VALUES (1, 0, 1);",
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    // 一段聊天
    let conv = crate::ai::features::chat::store::create_conversation(&a.mem, "测试会话")
        .await
        .unwrap();
    crate::ai::features::chat::store::append_user(&a.mem, conv, "上周看了什么?", None)
        .await
        .unwrap();

    crate::commands::storage::purge_local_data_impl(&a.pool, Some(&a.mem))
        .await
        .expect("purge_local_data");

    let counts: Vec<(&str, i64)> = a
        .mem
        .0
        .call(|conn| {
            let mut out = Vec::new();
            for table in [
                "frames",
                "text_sessions",
                "session_frames",
                "chat_conversations",
                "chat_messages",
            ] {
                let n: i64 =
                    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
                out.push((table, n));
            }
            let hits: i64 = conn.query_row(
                "SELECT COUNT(*) FROM text_sessions_fts WHERE text_sessions_fts MATCH '秘密'",
                [],
                |r| r.get(0),
            )?;
            out.push(("text_sessions_fts", hits));
            Ok(out)
        })
        .await
        .unwrap();
    for (table, n) in counts {
        assert_eq!(n, 0, "清空数据后 {table} 应为空");
    }
}

/// 「清空数据」之后再「从云端移除本设备」，重新登录同一个账号：清掉的其他设备历史不会被拉回来。
// 清空数据会删 <数据目录>/icons，所以整条测试持 env 锁、指到临时目录。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn remove_device_does_not_pull_cleared_history_back() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();
    let _digest = crate::memory::digest::drain_lock().await;

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    for p in ["Code", "Chrome", "Slack"] {
        insert_sealed(&b, p, captured, 30).await;
    }
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&a, "device-b").await, 3);

    crate::commands::storage::purge_local_data_impl(&a.pool, Some(&a.mem))
        .await
        .expect("purge_local_data");
    assert_eq!(count_for_device(&a, "device-b").await, 0);

    crate::commands::storage::purge_cloud_data_impl(&a.pool, &a.engine, None, Some(&a.mem), false)
        .await
        .expect("purge_cloud_data");
    inject_fake_auth(&a.pool).await;
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&a, "device-b").await,
        0,
        "移除本设备后，清空过的 B 的历史不应被拉回来"
    );
}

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

/// Test 5：flush_pull cursor "longest true prefix" 推进逻辑 ——
/// 中间文件失败时 cursor 应停在前一个成功文件的 modifiedTime，
/// 不能跨过失败文件推到后面成功的（否则下次 pull 永久丢失失败文件）。
#[tokio::test]
async fn flush_pull_cursor_stops_at_failed_file() {
    let drive_store = Arc::new(InMemoryDriveStore::new());
    let dev = make_device("device-self", drive_store.clone()).await;

    // File 1（T1）: meta.json 合法，合并成功
    let meta_body = serde_json::to_vec(&serde_json::json!({
        "deviceId": "device-d",
        "displayName": "Device D",
        "color": "#abc",
        "icon": "Monitor",
        "updatedAt": "2026-05-15T09:00:00Z",
    }))
    .unwrap();
    drive_store
        .upsert_by_name("device.device-d.meta.json", &meta_body)
        .await
        .unwrap();

    // File 2（T2）: categories.json 内容是坏 JSON，merge_categories 失败
    drive_store
        .upsert_by_name(
            "device.device-d.categories.json",
            b"[ bad JSON, not a valid array",
        )
        .await
        .unwrap();

    // File 3（T3）: app_groups.json 合法（空数组），merge_app_groups 成功
    drive_store
        .upsert_by_name("device.device-d.app_groups.json", b"[]")
        .await
        .unwrap();

    // 三个文件按 modifiedTime 升序排列：T1 < T2 < T3（InMemory 时钟单调）
    let files_before = drive_store.list_appdata_files("").await.unwrap();
    assert_eq!(files_before.len(), 3);
    let t1 = files_before[0].modified_time.clone();

    dev.engine.sync_now().await.unwrap();

    let cursor = sync_cursor::read_or_epoch(&dev.pool, "drive_files")
        .await
        .unwrap();
    assert_eq!(
        cursor, t1,
        "cursor 应停在 T1（T2 失败后不能跨过），实际: {cursor:?}, 期望: {t1:?}"
    );
}

/// 本机还没有设备 id：pull 什么都不做，不合并，也不记进度。
#[tokio::test]
async fn pull_does_nothing_without_a_device_id() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();

    let b = make_device("", drive).await;
    let cursors = |pool: DbPool| async move {
        pool.0
            .call(|conn| {
                let mut stmt = conn
                    .prepare("SELECT entity, last_pulled_at FROM sync_cursor ORDER BY entity")
                    .db()?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .db()?
                    .collect::<rusqlite::Result<Vec<(String, String)>>>()
                    .db()?;
                Ok(rows)
            })
            .await
            .unwrap()
    };
    let before = cursors(b.pool.clone()).await;
    super::pull::PullRound::run(&b.engine.inner, &b.engine.cloud(), None)
        .await
        .unwrap();

    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert_eq!(cursors(b.pool.clone()).await, before);
}

/// 设置读不出来：pull 按默认值走，可选数据集算关着，核心数据照常合并。
#[tokio::test]
async fn pull_uses_default_settings_when_settings_cannot_be_read() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    enable_ai_summaries_sync(&a).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-07-05',0,'上午',9,12,'A 的日报','m','ok',NULL,
                         '2026-07-05T10:00:00Z')",
                [],
            )
            .db()
        })
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    assert!(drive
        .find_by_name("device.device-a.ai_summaries.json")
        .await
        .unwrap()
        .is_some());

    // B 打开过 AI 总结同步，之后设置那一行丢了
    enable_ai_summaries_sync(&b).await;
    b.pool
        .0
        .call(|conn| conn.execute("DELETE FROM settings_store", []).db())
        .await
        .unwrap();
    assert!(crate::repo::settings::load(&b.pool).await.is_err());

    // sync_now 先推，推的时候读不出设置就报错，所以直接调 pull
    let cloud = b.engine.cloud();
    super::pull::PullRound::run(&b.engine.inner, &cloud, None)
        .await
        .unwrap();

    assert_eq!(
        count_for_device(&b, "device-a").await,
        1,
        "核心数据照常合并"
    );
    assert_eq!(ai_summary_count(&b).await, 0, "AI 总结算关着");
    let ai_cursor = cloud.pull_cursor_name(Dataset::AiSummaries);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &ai_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z",
        "没有记下 AI 总结的进度"
    );
}

/// Test 4：跑完 Test 1 的 setup 后连续 sync_now 多次，两端 DB 行 hash 不变。
/// 钉死"不重复 INSERT、不重复 DELETE、cursor 不抖"。
#[tokio::test]
async fn idempotent_repeated_sync() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    let captured = Local::now();
    insert_sealed(&a, "Code", captured, 30).await;
    insert_sealed(&a, "Chrome", captured, 60).await;
    insert_sealed(&a, "Slack", captured, 45).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    let baseline_a = count_for_device(&a, "device-a").await;
    let baseline_a_sum = sum_secs_for_device(&a, "device-a").await;
    let baseline_b = count_for_device(&b, "device-a").await;
    let baseline_b_sum = sum_secs_for_device(&b, "device-a").await;

    for _ in 0..3 {
        a.engine.sync_now().await.unwrap();
        b.engine.sync_now().await.unwrap();
    }

    assert_eq!(count_for_device(&a, "device-a").await, baseline_a);
    assert_eq!(sum_secs_for_device(&a, "device-a").await, baseline_a_sum);
    assert_eq!(count_for_device(&b, "device-a").await, baseline_b);
    assert_eq!(sum_secs_for_device(&b, "device-a").await, baseline_b_sum);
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

/// 往记忆库插两条这台设备自己的会话，都在 2026-07-05：g1 先结束，g2 后结束。
async fn insert_two_memory_sessions(dev: &TestDevice) {
    dev.mem
        .0
        .call(|conn| {
            conn.execute_batch(
                "INSERT INTO text_sessions(local_date, started_ts, ended_ts, app_id, title, text, guid)
                 VALUES ('2026-07-05','t0','t1','chrome','甲','早的会话','g1'),
                        ('2026-07-05','t2','t3','code','乙','晚的会话','g2');",
            )
            .db()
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

// ───────────────────── 补测 C 批新增(push 失败重试 / metadata 往返 / OS 过滤) ─────────────────────

async fn outbox_count(pool: &DbPool) -> i64 {
    pool.0
        .call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap()
}

/// 大类跨设备同步:A 用真实的 repo 写入口,B 只 sync。
async fn super_row(dev: &TestDevice, id: &str) -> Option<(String, i64, Option<String>)> {
    let id = id.to_string();
    dev.pool
        .0
        .call(move |conn| {
            use rusqlite::OptionalExtension;
            conn.query_row(
                "SELECT name, sort_order, deleted_at FROM super_categories WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .db()
        })
        .await
        .unwrap()
}

async fn cat_super(dev: &TestDevice, cat: &str) -> Option<String> {
    let cat = cat.to_string();
    dev.pool
        .0
        .call(move |conn| {
            conn.query_row(
                "SELECT super_category_id FROM categories WHERE id = ?1",
                [cat],
                |r| r.get(0),
            )
            .db()
        })
        .await
        .unwrap()
}

/// updated_at 是秒级、同步用严格 `>` 比较:两次写之间隔开一秒,避免同秒平局。
async fn tick() {
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
}

fn new_super(name: &str) -> crate::repo::classification::super_categories::SuperCategoryInput {
    crate::repo::classification::super_categories::SuperCategoryInput {
        name: name.into(),
        color: "#123456".into(),
        icon: "Box".into(),
    }
}

#[tokio::test]
async fn super_category_create_assign_unassign_syncs_to_peer() {
    use crate::repo::classification::super_categories as sc;
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let sup = sc::create(&a.pool, new_super("甲")).await.unwrap();
    sc::assign_category(&a.pool, "code", Some(sup.id.clone()))
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    let row = super_row(&b, &sup.id).await.expect("B 应收到新大类");
    assert_eq!(row.0, "甲");
    assert_eq!(row.1, sup.sort_order);
    assert_eq!(row.2, None);
    assert_eq!(
        cat_super(&b, "code").await.as_deref(),
        Some(sup.id.as_str())
    );
    assert_eq!(outbox_count(&b.pool).await, 0, "合并对端数据不回灌 outbox");

    // 移出大类(大类本身没删)也要同步过去
    tick().await;
    sc::assign_category(&a.pool, "code", None).await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(cat_super(&b, "code").await, None);
    assert!(super_row(&b, &sup.id).await.is_some());
}

#[tokio::test]
async fn super_category_rename_stays_local_and_reorder_syncs() {
    use crate::repo::classification::super_categories as sc;
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let x = sc::create(&a.pool, new_super("X")).await.unwrap();
    sc::create(&a.pool, new_super("Y")).await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    // B 改名,A 上的名字不变
    tick().await;
    sc::update(
        &b.pool,
        &x.id,
        sc::SuperCategoryPatch {
            name: Some("X2".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(super_row(&a, &x.id).await.unwrap().0, "X");

    // A 之后重排,B 收到;冲突时后写的赢
    tick().await;
    let mut order: Vec<String> = sc::list(&a.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    order.reverse();
    sc::reorder(&a.pool, order.clone()).await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let on_b: Vec<String> = sc::list(&b.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(on_b, order);
}

#[tokio::test]
async fn super_category_delete_syncs_and_detaches_children_on_peer() {
    use crate::repo::classification::super_categories as sc;
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let sup = sc::create(&a.pool, new_super("临时")).await.unwrap();
    sc::assign_category(&a.pool, "code", Some(sup.id.clone()))
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        cat_super(&b, "code").await.as_deref(),
        Some(sup.id.as_str())
    );

    tick().await;
    sc::delete(&a.pool, &sup.id).await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    assert!(
        super_row(&b, &sup.id).await.unwrap().2.is_some(),
        "B 上是墓碑"
    );
    assert_eq!(cat_super(&b, "code").await, None);
    assert!(sc::list(&b.pool)
        .await
        .unwrap()
        .iter()
        .all(|s| s.id != sup.id));

    // 再同步一轮:稳定,不回弹、不回灌
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(cat_super(&a, "code").await, None);
    assert_eq!(outbox_count(&a.pool).await, 0);
    assert_eq!(outbox_count(&b.pool).await, 0);
}

/// 老版本对端推的分类文件没有 `superCategoryId`:新设备保留本地归类,不清空。
#[tokio::test]
async fn category_file_from_an_old_peer_keeps_local_super_category() {
    use crate::repo::classification::super_categories as sc;
    let drive = Arc::new(InMemoryDriveStore::new());
    let b = make_device("device-b", drive.clone()).await;
    let sup = sc::create(&b.pool, new_super("甲")).await.unwrap();
    sc::assign_category(&b.pool, "code", Some(sup.id.clone()))
        .await
        .unwrap();
    b.pool
        .0
        .call(|conn| conn.execute("DELETE FROM sync_outbox", []).db())
        .await
        .unwrap();

    let body = serde_json::json!([{
        "id": "code", "name": "Code (old peer)", "color": "#111111", "icon": "Code",
        "builtin": true, "sortOrder": 1,
        "updatedAt": "2099-01-01T00:00:00Z", "deletedAt": null
    }]);
    drive
        .upsert_by_name(
            "device.device-old.categories.json",
            &serde_json::to_vec(&body).unwrap(),
        )
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();

    let (name, color): (String, String) = b
        .pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT name, color FROM categories WHERE id = 'code'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .db()
        })
        .await
        .unwrap();
    assert_eq!(color, "#111111", "老对端的改动照常合并");
    assert_eq!(name, "编程", "名字除外");
    assert_eq!(
        cat_super(&b, "code").await.as_deref(),
        Some(sup.id.as_str())
    );
}

/// 旧版本不认识大类文件,Core 游标已经越过它。升级后大类走自己的游标,照样拉得到;
/// 活动历史不重新下载。
async fn super_category_skipped_by_an_older_version_arrives(a: &TestDevice, b: &TestDevice) {
    use crate::repo::classification::super_categories as sc;
    insert_sealed(a, "Code", Local::now(), 30).await;
    let sup = sc::create(&a.pool, new_super("甲")).await.unwrap();
    a.engine.sync_now().await.unwrap();
    let core_cursor = b.engine.cloud().pull_cursor_name(Dataset::Core);
    sync_cursor::write(&b.pool, &core_cursor, "2099-01-01T00:00:00Z")
        .await
        .unwrap();

    b.engine.sync_now().await.unwrap();
    let row = super_row(b, &sup.id).await.expect("升级后应拉到大类");
    assert_eq!(row.0, "甲");
    assert_eq!(
        count_for_device(b, "device-a").await,
        0,
        "活动历史不重新下载"
    );
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &core_cursor)
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn super_category_skipped_by_an_older_version_arrives_on_drive() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    super_category_skipped_by_an_older_version_arrives(&a, &b).await;
}

#[tokio::test]
async fn super_category_skipped_by_an_older_version_arrives_on_webdav() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    super_category_skipped_by_an_older_version_arrives(&a, &b).await;
    // 清空云端的命令靠 list_all 找文件,大类文件也要在里面
    assert!(b
        .engine
        .cloud()
        .list_all()
        .await
        .unwrap()
        .iter()
        .any(|file| file.name == "device.device-a.super_categories.json"));
}

/// 直接 INSERT 一条非 activity 的 outbox 行（payload 对这些 entity 无用，给 "{}"）。
async fn enqueue_entity(dev: &TestDevice, entity: &str, pk: &str) {
    let entity = entity.to_string();
    let pk = pk.to_string();
    dev.pool
        .0
        .call(move |conn| {
            let now = utc_now_rfc3339();
            conn.execute(
                "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                 VALUES('upsert', ?1, ?2, '{}', ?3, 0, ?3)",
                rusqlite::params![entity, pk, now],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
}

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

/// 任务 3：metadata entity 的双设备 roundtrip。
/// A 端各表插一行 + 手工入 outbox（category / device / app_icon / app_group /
/// app_group_member 五类）→ A sync 推文件 → B sync 拉回 → B 各表
/// 字段逐一与 A 写入值相等。
/// 一条测试同时吃掉 push 构建侧的 build_* 与 pull 合并侧对应的 merge_*。
// env 锁横跨整个测试(B merge app_icon 会写 icon 文件 cache,路径读
// HINDSIGHT_DATA_DIR);#[tokio::test] 是单线程 runtime,持锁跨 await 不自死锁。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn metadata_seven_entities_cross_device_roundtrip() {
    let _env_lock = crate::repo::test_util::lock_data_dir_env();
    let _data_dir = DataDirOverride::unique_temp();

    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;

    // 各表的期望值:时间戳独立、互不相同,B 端逐字段核对
    const T_CAT: &str = "2026-07-01T00:00:01Z";
    const T_DEV_SEEN: &str = "2026-07-01T00:00:04Z";
    const T_DEV_UPD: &str = "2026-07-01T00:00:05Z";
    const T_ICON: &str = "2026-07-01T00:00:06Z";
    const T_GRP: &str = "2026-07-01T00:00:07Z";
    const T_MEMBER: &str = "2026-07-01T00:00:08Z";
    let icon_bytes: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 1, 2, 3, 4];

    // A 本机 OS,随 meta 同步到 B
    let os = crate::platform::local_os_id().to_string();

    let os_ins = os.clone();
    let icon_ins = icon_bytes.clone();
    a.pool
        .0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO categories(id, name, color, icon, builtin, sort_order, updated_at, deleted_at)
                 VALUES('cat-e2e', 'E2E 分类', '#abcdef', 'Star', 0, 7, ?1, NULL)",
                rusqlite::params![T_CAT],
            )
            .db()?;
            conn.execute(
                "INSERT INTO devices(device_id, display_name, color, icon, os, last_seen_at, is_self, updated_at, deleted_at)
                 VALUES('device-a', 'A 机', '#112233', 'Laptop', ?1, ?2, 1, ?3, NULL)",
                rusqlite::params![os_ins, T_DEV_SEEN, T_DEV_UPD],
            )
            .db()?;
            conn.execute(
                "INSERT INTO app_icons(process_name, icon_png, updated_at, deleted_at)
                 VALUES('Proc-E2E', ?1, ?2, NULL)",
                rusqlite::params![icon_ins, T_ICON],
            )
            .db()?;
            conn.execute(
                "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                 VALUES('grp-e2e', 'Proc E2E 组', NULL, ?1, NULL)",
                rusqlite::params![T_GRP],
            )
            .db()?;
            conn.execute(
                "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                 VALUES('Proc-E2E', 'grp-e2e', ?1, NULL)",
                rusqlite::params![T_MEMBER],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();

    // 分两轮推:被 FK 引用的表(categories / app_groups)先落 Drive,引用方
    // (app_group_members)后落。B 按 modifiedTime 升序合并,引用目标必然先到位。
    // 若同轮乱序推(push 的 HashMap 随机序),引用方文件可能先被合并,行级
    // FOREIGN KEY 失败仅 warn 且游标照常越过 —— 该缺陷已记录为产品 bug,
    // 这里不让测试依赖随机顺序。
    for (entity, pk) in [
        ("category", "cat-e2e"),
        ("device", "device-a"),
        ("app_icon", "Proc-E2E"),
        ("app_group", "grp-e2e"),
    ] {
        enqueue_entity(&a, entity, pk).await;
    }
    a.engine.sync_now().await.expect("A 第一轮 sync 应成功");
    for (entity, pk) in [("app_group_member", "Proc-E2E")] {
        enqueue_entity(&a, entity, pk).await;
    }
    a.engine.sync_now().await.expect("A 第二轮 sync 应成功");
    assert_eq!(outbox_count(&a.pool).await, 0, "A 推完 outbox 应清空");
    assert_eq!(
        drive.list_appdata_files("").await.unwrap().len(),
        6,
        "5 类 entity 各一个文件，加上版本文件"
    );

    b.engine.sync_now().await.expect("B sync 应成功");

    // ── B 侧逐表逐字段核对(值先取出闭包,断言在外面做,panic 不打穿 DB 线程) ──
    type CatRow = (String, String, String, i64, i64, String, Option<String>);
    type DevRow = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
        String,
        Option<String>,
    );
    #[allow(clippy::type_complexity)]
    let (cat, dev, icon, grp, member): (
        CatRow,
        DevRow,
        (Vec<u8>, String, Option<String>),
        (String, Option<String>, String, Option<String>),
        (String, String, Option<String>),
    ) = b
        .pool
        .0
        .call(move |conn| {
            let cat = conn
                .query_row(
                    "SELECT name, color, icon, builtin, sort_order, updated_at, deleted_at
                     FROM categories WHERE id = 'cat-e2e'",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .db()?;
            let dev = conn
                .query_row(
                    "SELECT display_name, color, icon, os, last_seen_at, is_self, updated_at, deleted_at
                     FROM devices WHERE device_id = 'device-a'",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .db()?;
            let icon = conn
                .query_row(
                    "SELECT icon_png, updated_at, deleted_at
                     FROM app_icons WHERE process_name = 'Proc-E2E'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db()?;
            let grp = conn
                .query_row(
                    "SELECT display_name, category_id, updated_at, deleted_at
                     FROM app_groups WHERE id = 'grp-e2e'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .db()?;
            let member = conn
                .query_row(
                    "SELECT group_id, updated_at, deleted_at
                     FROM app_group_members WHERE process_name = 'Proc-E2E'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db()?;
            Ok((cat, dev, icon, grp, member))
        })
        .await
        .unwrap();

    assert_eq!(
        cat,
        (
            "E2E 分类".into(),
            "#abcdef".into(),
            "Star".into(),
            0,
            7,
            T_CAT.into(),
            None
        ),
        "categories 行应逐字段等于 A 写入值"
    );
    assert_eq!(
        dev,
        (
            "A 机".into(),
            "#112233".into(),
            "Laptop".into(),
            Some(os.clone()),
            Some(T_DEV_SEEN.into()),
            0,
            T_DEV_UPD.into(),
            None
        ),
        "devices 行应逐字段一致(尤其 os;is_self 在 B 侧为 0)"
    );
    assert_eq!(
        icon,
        (icon_bytes.clone(), T_ICON.into(), None),
        "app_icons 字节与时间戳应 base64 往返无损"
    );
    assert_eq!(
        grp,
        ("Proc E2E 组".into(), None, T_GRP.into(), None),
        "app_groups 行应逐字段一致"
    );
    assert_eq!(
        member,
        ("grp-e2e".into(), T_MEMBER.into(), None),
        "app_group_members 行应逐字段一致"
    );

    // pull 不回灌:B 侧合并远端数据不应产生任何 outbox 行(否则会推回死循环)
    assert_eq!(outbox_count(&b.pool).await, 0, "B pull 后 outbox 应仍为空");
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

/// ADR-0003: a peer's `process_paths.json`, still published by older versions,
/// is no longer merged. Pull treats the name as unknown, so the table stays
/// untouched and the cursor moves past the file instead of stalling on it.
#[tokio::test]
async fn peer_process_paths_file_is_ignored() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let dev = make_device("device-self", drive.clone()).await;
    let body = serde_json::json!([{
        "processName": "Peer-App",
        "exePath": "/Applications/Peer-App.app",
        "seenAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-01T00:00:00Z",
    }])
    .to_string();
    drive
        .upsert_by_name("device.device-peer.process_paths.json", body.as_bytes())
        .await
        .unwrap();
    let file_time = drive.list_appdata_files("").await.unwrap()[0]
        .modified_time
        .clone();

    dev.engine.sync_now().await.expect("sync 应成功");

    let rows: i64 = dev
        .pool
        .0
        .call(|conn| {
            let n = conn
                .query_row("SELECT COUNT(*) FROM process_paths", [], |r| r.get(0))
                .db()?;
            Ok(n)
        })
        .await
        .unwrap();
    assert_eq!(rows, 0, "对端的路径文件不应再被合并进本机");
    // 本机的版本文件排在它后面，游标会走到版本文件，所以比较「不早于」
    let cursor = sync_cursor::read_or_epoch(&dev.pool, "drive_files")
        .await
        .unwrap();
    assert!(
        cursor.as_str() >= file_time.as_str(),
        "认不出的文件应被越过,游标至少推进到它的 modifiedTime: {cursor} < {file_time}"
    );
}

/// 回归:同一轮 pull 内,引用方文件(app_group_members)的 modifiedTime 早于被引用
/// 文件(app_groups)时,行不能丢。
///
/// 这正是 push HashMap 随机序下约 50% 概率触发的实锤 bug:按 modifiedTime 升序
/// 直走的话,引用方先合并 → 行级 FK 失败仅 warn → handled=true
/// 让游标越过 → 该行永久丢失(下轮 `modifiedTime >` 不再拉它)。
/// 所以 pull 让 app_groups 先行,单轮全部落库。
/// 游标推进语义不受遍历顺序影响(handled[] 仍按文件列表原序求最长 true 前缀)。
#[tokio::test]
async fn pull_single_round_merges_children_even_when_files_precede_parents() {
    use rusqlite::OptionalExtension;

    let drive = Arc::new(InMemoryDriveStore::new());
    let dev = make_device("device-self", drive.clone()).await;

    // T1: 远端设备 meta
    let meta = serde_json::to_vec(&serde_json::json!({
        "deviceId": "device-x",
        "displayName": "Device X",
        "color": "#abc",
        "icon": "Monitor",
        "os": crate::platform::local_os_id(),
        "lastSeenAt": "2026-05-15T09:00:00Z",
        "updatedAt": "2026-05-15T09:00:00Z",
    }))
    .unwrap();
    drive
        .upsert_by_name("device.device-x.meta.json", &meta)
        .await
        .unwrap();

    // T2: 引用方文件先落 Drive(modifiedTime 更早)
    drive
        .upsert_by_name(
            "device.device-x.app_group_members.json",
            serde_json::to_vec(&serde_json::json!([{
                "processName": "ProcGrp-FK",
                "groupId": "grp-fk",
                "updatedAt": "2026-05-15T09:00:02Z",
                "deletedAt": null,
            }]))
            .unwrap()
            .as_slice(),
        )
        .await
        .unwrap();

    // T3: 被引用文件后落 Drive
    drive
        .upsert_by_name(
            "device.device-x.app_groups.json",
            serde_json::to_vec(&serde_json::json!([{
                "id": "grp-fk",
                "displayName": "FK 组",
                "categoryId": null,
                "updatedAt": "2026-05-15T09:00:04Z",
                "deletedAt": null,
            }]))
            .unwrap()
            .as_slice(),
        )
        .await
        .unwrap();

    // 前置自检:列表按 modifiedTime 升序,引用方确实排在被引用方前面
    let files = drive.list_appdata_files("").await.unwrap();
    let pos = |name: &str| {
        files
            .iter()
            .position(|f| f.name == name)
            .unwrap_or_else(|| panic!("Drive 应有 {name} 文件"))
    };
    assert!(
        pos("device.device-x.app_group_members.json") < pos("device.device-x.app_groups.json"),
        "前置条件:引用方文件的 modifiedTime 必须早于被引用文件"
    );

    dev.engine.sync_now().await.expect("sync 应成功");

    // 单轮之后两行必须全部落库(修复前引用方行被 FK 吃掉且永不再拉)
    let (grp_n, member_grp): (i64, Option<String>) = dev
        .pool
        .0
        .call(|conn| {
            let grp_n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM app_groups WHERE id = 'grp-fk' AND deleted_at IS NULL",
                    [],
                    |r| r.get(0),
                )
                .db()?;
            let member_grp: Option<String> = conn
                .query_row(
                    "SELECT group_id FROM app_group_members
                     WHERE process_name = 'ProcGrp-FK' AND deleted_at IS NULL",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            Ok((grp_n, member_grp))
        })
        .await
        .unwrap();

    assert_eq!(grp_n, 1, "app_groups 行应落库");
    assert_eq!(
        member_grp.as_deref(),
        Some("grp-fk"),
        "app_group_members 行不能因文件序早于 app_groups 而丢失"
    );
}

// ─────────────── WebDAV（ADR-0007、ADR-0008） ───────────────
//
// 几台设备共用一个假 WebDAV 服务器，引擎走真的 push / pull；pull 靠 manifest 文件找改动。

async fn make_webdav_device(self_id: &str, dav: Arc<FakeDav>) -> TestDevice {
    let pool = DbPool::open_in_memory().await.unwrap();
    migrations::run(&pool).await.unwrap();
    save_test_credentials(&pool, "me", "app-password").await;
    let mem = crate::memory::MemoryDb::open_in_memory().await.unwrap();
    let client = WebDavClient::with_fake_server(dav, pool.clone(), self_id.to_string());
    let engine = Arc::new(SyncEngine::with_backend(
        pool.clone(),
        crate::memory::MemoryHandle::new(Some(mem.clone()), Default::default()),
        CloudBackend::from(client),
        self_id.to_string(),
    ));
    TestDevice {
        pool,
        mem,
        engine,
        self_id: self_id.to_string(),
    }
}

/// 某台设备某天的活动日文件在服务器上的路径（相对同步根目录）。
fn webdav_day_file(device_id: &str, day: DateTime<Local>) -> String {
    format!(
        "{device_id}/activities/{}/{}.ndjson",
        day.format("%Y"),
        day.format("%Y-%m-%d")
    )
}

/// 调用记录里第 `from` 条往后的 GET 路径。
async fn gets_since(dav: &FakeDav, from: usize) -> Vec<String> {
    dav.calls().await[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Get(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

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

/// #280：上传连续失败 10 轮（失败是「下一轮可能自己好」的那类，这里用 500），这几行算进
/// 设备页的「N 条失败」，但不放弃。服务器恢复、重试时间到了，下一轮同步就把它们的文件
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
    assert_eq!(status.dead_letter, 3);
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

// Website rules: normal sync, upgrades and backend switches.

fn site_rule_body(host: &str, category: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!([{
        "host": host, "browser": "", "device": "", "categoryId": category,
        "updatedAt": "2026-10-01T00:00:00Z", "deletedAt": null,
    }]))
    .unwrap()
}

async fn stored_site_rule(pool: &DbPool, host: &str) -> (String, Option<String>) {
    let host = host.to_string();
    pool.0.call(move |conn| {
        conn.query_row(
            "SELECT category_id, deleted_at FROM site_rules WHERE host = ?1 AND browser = '' AND device = ''",
            [host], |r| Ok((r.get(0)?, r.get(1)?)),
        ).db()
    }).await.unwrap()
}

async fn exercise_site_rule_changes(a: &TestDevice, b: &TestDevice) {
    use crate::repo::classification::site_rules;
    site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("code".into(), None)
    );

    site_rules::set(&b.pool, "example.com", "video")
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&a.pool, "example.com").await,
        ("video".into(), None)
    );

    site_rules::remove(&a.pool, "example.com").await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert!(stored_site_rule(&b.pool, "example.com").await.1.is_some());

    site_rules::set(&b.pool, "example.com", "code")
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&a.pool, "example.com").await,
        ("code".into(), None)
    );

    crate::repo::classification::categories::delete(&a.pool, "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert!(stored_site_rule(&b.pool, "example.com").await.1.is_some());
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert!(stored_site_rule(&a.pool, "example.com").await.1.is_some());
}

#[tokio::test]
async fn site_rules_changes_sync_both_ways_on_drive() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive).await;
    exercise_site_rule_changes(&a, &b).await;
}

#[tokio::test]
async fn site_rules_changes_sync_both_ways_on_webdav() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav).await;
    exercise_site_rule_changes(&a, &b).await;
}

#[tokio::test]
async fn site_rules_keep_reserved_scopes_when_pushed_by_another_device() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.pool.0.call(|conn| {
        conn.execute_batch(
            "INSERT INTO site_rules(host, browser, device, category_id, updated_at, deleted_at) VALUES
             ('example.com', 'Chrome', '', 'video', '2026-10-01T00:00:00Z', NULL),
             ('example.com', '', 'device-a', 'code', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z');",
        ).db()
    }).await.unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    crate::repo::classification::site_rules::set(&b.pool, "other.example", "video")
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    let file = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.name == "device.device-b.site_rules.json")
        .unwrap();
    let rows: Vec<crate::sync::payload::SiteRulePayload> =
        serde_json::from_slice(&drive.download(&file.id).await.unwrap()).unwrap();
    assert_eq!(rows.len(), 4);
    let scoped = rows.iter().find(|r| r.browser == "Chrome").unwrap();
    assert_eq!(
        (
            scoped.host.as_str(),
            scoped.device.as_str(),
            scoped.category_id.as_str()
        ),
        ("example.com", "", "video")
    );
    let deleted = rows.iter().find(|r| r.device == "device-a").unwrap();
    assert_eq!(deleted.deleted_at.as_deref(), Some("2026-10-01T00:00:00Z"));
}

#[tokio::test]
async fn site_rule_received_before_its_category_becomes_effective_later() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let b = make_device("device-b", drive.clone()).await;
    let captured = Local::now().with_hour(10).unwrap();
    let day = captured.date_naive();
    insert_sealed(&b, "Chrome", captured, 30).await;
    b.pool
        .0
        .call(|conn| {
            conn.execute("UPDATE activities SET url_host = 'example.com'", [])
                .db()?;
            Ok(())
        })
        .await
        .unwrap();
    drive
        .upsert_by_name(
            "device.device-a.site_rules.json",
            &site_rule_body("example.com", "arrives-later"),
        )
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("arrives-later".into(), None)
    );
    let report = crate::repo::reports::day_category_time(
        &b.pool,
        day,
        day,
        crate::repo::reports::DeviceFilter::All,
    )
    .await
    .unwrap();
    assert_eq!(report[0].segments[0].category_id, "other");

    let categories = serde_json::to_vec(&serde_json::json!([{
        "id": "arrives-later", "name": "Later", "color": "#123456", "icon": "Tag",
        "builtin": false, "sortOrder": 0, "updatedAt": "2026-10-01T00:00:00Z",
    }]))
    .unwrap();
    drive
        .upsert_by_name("device.device-a.categories.json", &categories)
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    let report = crate::repo::reports::day_category_time(
        &b.pool,
        day,
        day,
        crate::repo::reports::DeviceFilter::All,
    )
    .await
    .unwrap();
    assert_eq!(report[0].segments[0].category_id, "arrives-later");
}

#[tokio::test]
async fn site_rules_first_pull_retries_and_preserves_progress_after_restart() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();
    drive
        .upsert_by_name("device.device-a.site_rules.json", b"bad JSON")
        .await
        .unwrap();
    drive
        .upsert_by_name(
            "device.device-b.site_rules.json",
            b"own invalid file is skipped",
        )
        .await
        .unwrap();
    sync_cursor::write(&b.pool, "drive_files", "2099-01-01T00:00:00Z")
        .await
        .unwrap();
    let rule_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );

    b.engine.sync_now().await.unwrap();
    let failed_file = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .find(|file| file.name == "device.device-a.site_rules.json")
        .unwrap();
    assert!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap()
            < failed_file.modified_time
    );
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, "drive_files")
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
    drive
        .upsert_by_name(
            "device.device-a.site_rules.json",
            &site_rule_body("example.com", "code"),
        )
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("code".into(), None)
    );
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, "drive_files")
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
    let saved_progress = sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
        .await
        .unwrap();
    assert!(saved_progress.as_str() > "1970-01-01T00:00:00Z");

    let restarted = SyncEngine::with_backend(
        b.pool.clone(),
        crate::memory::MemoryHandle::new(Some(b.mem.clone()), Default::default()),
        CloudBackend::from(DriveClient::with_fake_drive(drive.clone(), b.pool.clone())),
        "device-b".into(),
    );
    restarted.sync_now().await.unwrap();
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        saved_progress
    );
    let newer = serde_json::to_vec(&serde_json::json!([{
        "host": "example.com", "categoryId": "video", "updatedAt": "2026-10-02T00:00:00Z",
    }]))
    .unwrap();
    drive
        .upsert_by_name("device.device-a.site_rules.json", &newer)
        .await
        .unwrap();
    restarted.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("video".into(), None)
    );
    assert!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap()
            > saved_progress
    );
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, "drive_files")
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn site_rules_pull_retries_database_failures_without_blocking_core() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let b = make_device("device-b", drive.clone()).await;
    let body = serde_json::to_vec(&serde_json::json!([
        {"host": "first.example", "categoryId": "code", "updatedAt": "2026-10-01T00:00:00Z"},
        {"host": "second.example", "categoryId": "video", "updatedAt": "2026-10-01T00:00:00Z"},
    ]))
    .unwrap();
    drive
        .upsert_by_name("device.device-a.site_rules.json", &body)
        .await
        .unwrap();
    drive
        .upsert_by_name("device.device-a.categories.json", b"[]")
        .await
        .unwrap();
    let core_file = drive
        .list_appdata_files("")
        .await
        .unwrap()
        .into_iter()
        .find(|file| file.name == "device.device-a.categories.json")
        .unwrap();
    let rule_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);
    b.pool
        .0
        .call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_second_rule BEFORE INSERT ON site_rules
             WHEN NEW.host = 'second.example'
             BEGIN SELECT RAISE(ABORT, 'injected database failure'); END;",
            )
            .db()
        })
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    let rows: i64 = b
        .pool
        .0
        .call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM site_rules", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );
    // core 不被卡住。本机的版本文件排在后面，游标会走到它，所以比较「不早于」
    let core_cursor = sync_cursor::read_or_epoch(&b.pool, "drive_files")
        .await
        .unwrap();
    assert!(core_cursor.as_str() >= core_file.modified_time.as_str());
    b.pool
        .0
        .call(|conn| conn.execute_batch("DROP TRIGGER reject_second_rule").db())
        .await
        .unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "first.example").await,
        ("code".into(), None)
    );
    assert_eq!(
        stored_site_rule(&b.pool, "second.example").await,
        ("video".into(), None)
    );
    assert!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn site_rules_pull_continues_when_a_core_file_fails() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let b = make_device("device-b", drive.clone()).await;
    drive
        .upsert_by_name("device.device-a.categories.json", b"bad JSON")
        .await
        .unwrap();
    drive
        .upsert_by_name(
            "device.device-a.site_rules.json",
            &site_rule_body("example.com", "code"),
        )
        .await
        .unwrap();

    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("code".into(), None)
    );
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, "drive_files")
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );
    let rule_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);
    assert!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn site_rules_empty_webdav_stream_remembers_the_manifest_until_rules_arrive() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();
    let core_cursor = b.engine.cloud().pull_cursor_name(Dataset::Core);
    sync_cursor::write(&b.pool, &core_cursor, "2099-01-01T00:00:00Z")
        .await
        .unwrap();
    b.engine
        .cloud()
        .list(&[(Dataset::Core, "2099-01-01T00:00:00Z")])
        .await
        .unwrap();

    // 版本流第一轮合并 A 的版本文件，第二轮才记下书签
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    let before = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);

    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("code".into(), None)
    );
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &core_cursor)
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn site_rules_first_pull_on_webdav_uses_its_own_bookmark_and_retries() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    publish_version_file(&b).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    crate::repo::classification::site_rules::set(&a.pool, "example.com", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    let core_cursor = b.engine.cloud().pull_cursor_name(Dataset::Core);
    let rule_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);
    sync_cursor::write(&b.pool, &core_cursor, "2099-01-01T00:00:00Z")
        .await
        .unwrap();
    assert!(b
        .engine
        .cloud()
        .list(&[(Dataset::Core, "2099-01-01T00:00:00Z")])
        .await
        .unwrap()
        .is_empty());
    assert!(b
        .engine
        .cloud()
        .list_all()
        .await
        .unwrap()
        .iter()
        .any(|file| file.name == "device.device-a.site_rules.json"));

    let before = dav.calls().await.len();
    dav.fail_gets_under(Some(("manifest.device-a.json", 500)))
        .await;
    assert!(b.engine.sync_now().await.is_err());
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );
    dav.fail_gets_under(None).await;
    let body = dav.take_file("device-a/site_rules.json").await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );
    dav.seed_file("device-a/site_rules.json", &body).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "example.com").await,
        ("code".into(), None)
    );
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &core_cursor)
            .await
            .unwrap(),
        "2099-01-01T00:00:00Z"
    );
    assert!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );
    assert!(gets_since(&dav, before).await.iter().all(|path| [
        "manifest.device-a.json",
        "device-a/site_rules.json",
        "device-a/version.json",
    ]
    .contains(&path.as_str())));

    b.engine.sync_now().await.unwrap();
    let before = dav.calls().await.len();
    b.engine.sync_now().await.unwrap();
    assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
}

#[tokio::test]
async fn site_rules_pull_retries_older_peer_after_a_manifest_download_failure() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let c = make_webdav_device("device-c", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    crate::repo::classification::site_rules::set(&a.pool, "older.example", "code")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    crate::repo::classification::site_rules::set(&c.pool, "newer.example", "video")
        .await
        .unwrap();
    c.engine.sync_now().await.unwrap();
    let rule_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);

    dav.fail_gets_under(Some(("manifest.device-a.json", 500)))
        .await;
    assert!(b.engine.sync_now().await.is_err());
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &rule_cursor)
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );
    dav.fail_gets_under(None).await;
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "older.example").await,
        ("code".into(), None)
    );
    assert_eq!(
        stored_site_rule(&b.pool, "newer.example").await,
        ("video".into(), None)
    );
}

#[tokio::test]
async fn site_rules_pull_cursors_are_separate_when_switching_back_to_drive() {
    let drive = Arc::new(InMemoryDriveStore::new());
    drive
        .upsert_by_name(
            "device.device-a.site_rules.json",
            &site_rule_body("drive.example", "code"),
        )
        .await
        .unwrap();
    let b = make_device("device-b", drive.clone()).await;
    sync_cursor::write(&b.pool, "drive_files", "2099-01-01T00:00:00Z")
        .await
        .unwrap();

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    crate::repo::classification::site_rules::set(&a.pool, "webdav.example", "video")
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    save_test_credentials(&b.pool, "me", "app-password").await;
    let client = WebDavClient::with_fake_server(dav, b.pool.clone(), "device-b".into());
    b.engine
        .pause_flushes()
        .await
        .replace_cloud(CloudBackend::from(client));
    let webdav_cursor = b.engine.cloud().pull_cursor_name(Dataset::SiteRules);
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "webdav.example").await,
        ("video".into(), None)
    );
    let webdav_progress = sync_cursor::read_or_epoch(&b.pool, &webdav_cursor)
        .await
        .unwrap();
    assert!(webdav_progress.as_str() > "1970-01-01T00:00:00Z");
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, "pull.site_rules")
            .await
            .unwrap(),
        "1970-01-01T00:00:00Z"
    );

    let drive_client = DriveClient::with_fake_drive(drive, b.pool.clone());
    b.engine
        .pause_flushes()
        .await
        .replace_cloud(CloudBackend::from(drive_client));
    b.engine.sync_now().await.unwrap();
    assert_eq!(
        stored_site_rule(&b.pool, "drive.example").await,
        ("code".into(), None)
    );
    assert!(
        sync_cursor::read_or_epoch(&b.pool, "pull.site_rules")
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );
    assert_eq!(
        sync_cursor::read_or_epoch(&b.pool, &webdav_cursor)
            .await
            .unwrap(),
        webdav_progress
    );
}

// ─── 暂停同步 ───

/// 暂停时后台循环不推也不拉：A 的待上传原样留着，B 的数据也没拉下来。
#[tokio::test]
async fn paused_loop_neither_pushes_nor_pulls() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    insert_sealed(&b, "Chrome", Local::now(), 60).await;
    b.engine.sync_now().await.unwrap();

    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.set_sync_paused(true).await.unwrap();
    a.engine.start().await;
    // 没暂停的话，循环一启动就跑第一轮，这段时间足够推完、拉完
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    a.engine.stop().await;

    assert_eq!(a.engine.status().await.pending, 1);
    assert_eq!(count_for_device(&a, "device-b").await, 0);
}

/// 恢复以后马上同步一轮，不等满推送间隔（5 分钟）。
#[tokio::test]
async fn resuming_syncs_at_once() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.set_sync_paused(true).await.unwrap();
    a.engine.start().await;
    // 等被跳过的第一轮跑完、循环睡下
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    a.engine.set_sync_paused(false).await.unwrap();
    let pushed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while a.engine.status().await.pending > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    a.engine.stop().await;

    assert!(pushed.is_ok(), "恢复后应马上推完，不该等到下一轮");
}

/// 暂停时「立即同步」照常推送和拉取。
#[tokio::test]
async fn sync_now_works_while_paused() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    insert_sealed(&b, "Chrome", Local::now(), 60).await;
    b.engine.sync_now().await.unwrap();

    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.set_sync_paused(true).await.unwrap();
    a.engine.sync_now().await.unwrap();

    assert_eq!(a.engine.status().await.pending, 0, "A 的待上传应推完");
    assert_eq!(
        count_for_device(&a, "device-b").await,
        1,
        "B 的数据应拉下来"
    );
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

/// 暂停时清掉设备页上留着的报错。
#[tokio::test]
async fn pausing_clears_the_last_error() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    a.engine.inner.status.write().await.last_error = Some("[SERVER_BUSY] 503".into());

    a.engine.set_sync_paused(true).await.unwrap();

    assert_eq!(a.engine.status().await.last_error, None);
}

/// 重启以后仍然是暂停。
#[tokio::test]
async fn sync_paused_survives_a_restart() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    a.engine.set_sync_paused(true).await.unwrap();

    // 在同一个数据库上重新建引擎，相当于重启
    let restarted = SyncEngine::with_backend(
        a.pool.clone(),
        crate::memory::MemoryHandle::new(Some(a.mem.clone()), Default::default()),
        CloudBackend::from(DriveClient::with_fake_drive(drive, a.pool.clone())),
        a.self_id.clone(),
    );

    assert!(restarted.status().await.paused);
}

/// 退出登录以后，暂停状态保留。
#[tokio::test]
async fn sign_out_keeps_sync_paused() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    a.engine.set_sync_paused(true).await.unwrap();

    crate::sync::backend_switch::sign_out(&a.pool)
        .await
        .unwrap();

    assert!(a.engine.status().await.paused);
}

// ─── 一轮同步：后台循环和「立即同步」 ───
//
// 后台循环一启动就跑第一轮，然后睡到下一个推送间隔（5 分钟）；恢复同步会叫醒它，测试用这个
// 让它再跑一轮。

/// 等到 `done` 成立；5 秒还不成立就失败。
async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !done().await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("等了 5 秒还没有：{what}"));
}

/// 等正在跑的这一轮结束。
async fn wait_until_idle(dev: &TestDevice) {
    wait_until("这一轮结束", async || {
        !dev.engine.status().await.sync_in_flight
    })
    .await;
}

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

// ─────────────── 本机独立端到端加密集成测试（ADR-0023） ───────────────

use super::encryption::generate_passphrase;

/// 核心模型验证：
/// 1. 短口令被拒（[SYNC_PASSPHRASE_TOO_SHORT]）；
/// 2. A 开启加密后仅删 A 自己的云端旧文件并全量密文重传（含可选数据集），不动 B 的明文；
/// 3. A 仍能读取未加密 B 的明文记录；未加密的 B 解不开 A 的密文直接跳过并标 `has_unreadable_ciphertext`；
/// 4. B 后续开启加密并输入相同口令后，自动重置游标补拉并解密 A 的历史记录，且云上 B 也变为密文。
#[tokio::test]
async fn encryption_asymmetric_encrypted_a_reads_plain_b_then_same_passphrase_syncs_both_ways() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    enable_ai_summaries_sync(&a).await;
    enable_ai_summaries_sync(&b).await;

    let today = Local::now();
    insert_sealed(&a, "BeforeEncA", today, 60).await;
    insert_sealed(&b, "BeforeEncB", today, 60).await;
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-05-15',0,'上午',9,12,'secret summary','m','ok',NULL,
                         '2026-05-15T10:00:00+00:00')",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
    a.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&a, "device-b").await, 1);

    // 少于 12 字符拒绝
    let err = a
        .engine
        .enable_encryption("too-short".into())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("[SYNC_PASSPHRASE_TOO_SHORT]"));

    // A 开启加密并新增一条加密记录
    let pass = generate_passphrase();
    a.engine.enable_encryption(pass.clone()).await.unwrap();
    assert!(a.engine.status().await.encryption.enabled);
    insert_sealed(&a, "SecretA", today, 120).await;
    a.engine.sync_now().await.unwrap();

    // 云上 A 的所有文件（含 ai_summaries）都是密文，B 的旧明文文件原封不动。
    // 版本文件按 ADR-0024 是明文，不算
    let all_files = drive.list_appdata_files("").await.unwrap();
    let a_files: Vec<_> = all_files
        .iter()
        .filter(|f| f.name.starts_with("device.device-a.") && !f.name.ends_with(".version.json"))
        .collect();
    let b_files: Vec<_> = all_files
        .iter()
        .filter(|f| f.name.starts_with("device.device-b."))
        .collect();
    assert!(a_files
        .iter()
        .any(|f| f.name == "device.device-a.ai_summaries.json"));
    for f in &a_files {
        let bytes = drive.download(&f.id).await.unwrap();
        assert!(
            serde_json::from_slice::<serde_json::Value>(&bytes).is_err(),
            "{} 应为密文",
            f.name
        );
    }
    assert!(!b_files.is_empty(), "A 开启加密不能删掉 B 的云端文件");

    // B 没开加密，继续上传新明文：A 能正常读到 B，但 B 读不到 A 的新密文且标记提示
    insert_sealed(&b, "PlainNewB", today, 45).await;
    b.engine.sync_now().await.unwrap();
    assert!(!b.engine.status().await.encryption.enabled);
    assert!(b.engine.status().await.encryption.has_unreadable_ciphertext);
    assert_eq!(
        count_for_device(&b, "device-a").await,
        1,
        "B 没密钥，看不到 A 开启加密后的新记录"
    );

    a.engine.sync_now().await.unwrap();
    assert_eq!(
        count_for_device(&a, "device-b").await,
        2,
        "已加密的 A 仍能读取未加密 B 的明文记录"
    );
    assert!(!a.engine.status().await.encryption.has_unreadable_ciphertext);

    // 现在 B 也开启加密并输入相同口令：重置游标补拉 A 的历史密文，同时把 B 自己换成密文
    b.engine.enable_encryption(pass).await.unwrap();
    b.engine.sync_now().await.unwrap();
    assert!(b.engine.status().await.encryption.enabled);
    assert!(!b.engine.status().await.encryption.has_unreadable_ciphertext);
    assert_eq!(count_for_device(&b, "device-a").await, 2);
    assert_eq!(ai_summary_count(&b).await, 1);

    for f in drive.list_appdata_files("").await.unwrap() {
        // 版本文件按 ADR-0024 是明文，不算
        if f.name.starts_with("device.device-b.") && !f.name.ends_with(".version.json") {
            let bytes = drive.download(&f.id).await.unwrap();
            assert!(
                serde_json::from_slice::<serde_json::Value>(&bytes).is_err(),
                "{} B 开启加密后应为密文",
                f.name
            );
        }
    }
}

/// 不同口令相互隔离；A 关闭加密只把 A 自己变回明文，不动 B 的密文，
/// 之后 B 能读 A 的明文，A 仍读不到 B 的密文。
#[tokio::test]
async fn encryption_different_passphrases_isolate_and_disable_only_affects_self() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let today = Local::now();

    a.engine
        .enable_encryption("passphrase-alpha-123".into())
        .await
        .unwrap();
    b.engine
        .enable_encryption("passphrase-bravo-456".into())
        .await
        .unwrap();
    insert_sealed(&a, "OnlyA", today, 60).await;
    insert_sealed(&b, "OnlyB", today, 60).await;

    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();

    // 口令不同：互相看不到，且两边都标出存在不可解密密文
    assert_eq!(count_for_device(&a, "device-b").await, 0);
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert!(a.engine.status().await.encryption.has_unreadable_ciphertext);
    assert!(b.engine.status().await.encryption.has_unreadable_ciphertext);

    // A 关闭加密：仅 A 变明文，B 的云端密文原样保留
    a.engine.disable_encryption().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert!(!a.engine.status().await.encryption.enabled);

    for f in drive.list_appdata_files("").await.unwrap() {
        let bytes = drive.download(&f.id).await.unwrap();
        if f.name.starts_with("device.device-a.") {
            assert!(
                std::str::from_utf8(&bytes).is_ok(),
                "A 关闭后应恢复明文: {}",
                f.name
            );
        } else if f.name.starts_with("device.device-b.") && !f.name.ends_with(".version.json") {
            assert!(
                serde_json::from_slice::<serde_json::Value>(&bytes).is_err(),
                "A 关闭不应影响 B 的密文: {}",
                f.name
            );
        }
    }

    // B 读到了 A 的明文，A 依然读不到 B 的密文
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);
    assert_eq!(count_for_device(&a, "device-b").await, 0);
}

/// 篡改密文字节、改名调包、WebDAV 加密模式 404 均跳过不崩溃且推进游标，
/// 同时验证 WebDAV 双设备独立加密与补拉历史闭环。
#[tokio::test]
async fn encryption_skips_tampered_renamed_and_missing_files_on_drive_and_webdav() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let pass = "tamper-test-passphrase-1";

    a.engine.enable_encryption(pass.into()).await.unwrap();
    b.engine.enable_encryption(pass.into()).await.unwrap();

    let today = Local::now();
    let yesterday = today - Duration::days(1);
    insert_sealed(&b, "GoodToday", today, 60).await;
    b.engine.sync_now().await.unwrap();

    let today_name = format!(
        "device.device-b.activities.{}.ndjson",
        today.format("%Y-%m-%d")
    );
    let orig_meta = drive.find_by_name(&today_name).await.unwrap().unwrap();
    let orig_bytes = drive.download(&orig_meta.id).await.unwrap();

    // 1. 调包：把今天的密文改名成昨天
    let renamed_name = format!(
        "device.device-b.activities.{}.ndjson",
        yesterday.format("%Y-%m-%d")
    );
    drive
        .upsert_by_name(&renamed_name, &orig_bytes)
        .await
        .unwrap();

    // 2. 篡改：把今天的密文改坏最后一个字节
    let mut tampered = orig_bytes.clone();
    *tampered.last_mut().unwrap() ^= 0xff;
    drive.upsert_by_name(&today_name, &tampered).await.unwrap();

    // A 拉取：两份坏文件均跳过不合并，游标正常越过
    a.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&a, "device-b").await, 0);
    assert!(a.engine.status().await.encryption.has_unreadable_ciphertext);
    let core_cursor = a.engine.cloud().pull_cursor_name(Dataset::Core);
    assert!(
        sync_cursor::read_or_epoch(&a.pool, &core_cursor)
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );

    // 3. WebDAV：A 加密传、B 先未加密看不到 → B 开启同口令补拉成功；404 文件同样跳过推进游标
    let dav = Arc::new(FakeDav::new());
    let wa = make_webdav_device("webdav-a", dav.clone()).await;
    let wb = make_webdav_device("webdav-b", dav.clone()).await;

    wa.engine.enable_encryption(pass.into()).await.unwrap();
    insert_sealed(&wa, "WebDavSecret", today, 90).await;
    wa.engine.sync_now().await.unwrap();

    wb.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&wb, "webdav-a").await, 0);
    assert!(
        wb.engine
            .status()
            .await
            .encryption
            .has_unreadable_ciphertext
    );

    wb.engine.enable_encryption(pass.into()).await.unwrap();
    wb.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&wb, "webdav-a").await, 1);
    assert!(
        !wb.engine
            .status()
            .await
            .encryption
            .has_unreadable_ciphertext
    );

    // 删除 B 的一个已上传文件制造 404，A 加密模式 pull 跳过推进游标
    insert_sealed(&wb, "Vanishing", today, 30).await;
    wb.engine.sync_now().await.unwrap();
    let vanished = webdav_day_file("webdav-b", today);
    assert!(dav.take_file(&vanished).await.is_some());
    wa.engine.sync_now().await.unwrap();
    let wa_cursor = wa.engine.cloud().pull_cursor_name(Dataset::Core);
    assert!(
        sync_cursor::read_or_epoch(&wa.pool, &wa_cursor)
            .await
            .unwrap()
            .as_str()
            > "1970-01-01T00:00:00Z"
    );
}

/// Drive 上已经不在的文件，下载得到 `None`；服务器出错还是报错，不能当成文件不在。
#[tokio::test]
async fn drive_download_is_none_only_for_a_missing_file() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let cloud = a.engine.cloud();
    let name = "device.device-a.categories.json";
    let id = cloud.upsert_by_name(name, b"[]").await.unwrap();

    drive.fail_next_download_of(name).await;
    assert!(cloud.download(&id).await.is_err());
    assert_eq!(cloud.download(&id).await.unwrap().unwrap(), b"[]");

    cloud.delete(&id).await.unwrap();
    assert_eq!(cloud.download(&id).await.unwrap(), None);
}

/// 解不开的密文跳过，游标照样越过它。
#[tokio::test]
async fn an_unreadable_file_does_not_hold_the_cursor_back() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    a.engine
        .enable_encryption("unreadable-cursor-passphrase".into())
        .await
        .unwrap();
    let today = Local::now();
    insert_sealed(&a, "Secret", today, 60).await;
    a.engine.sync_now().await.unwrap();
    let name = format!(
        "device.device-a.activities.{}.ndjson",
        today.format("%Y-%m-%d")
    );
    let sealed = drive
        .find_by_name(&name)
        .await
        .unwrap()
        .expect("A 的日文件");

    // B 没开加密，解不开 A 的日文件
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 0);
    assert!(b.engine.status().await.encryption.has_unreadable_ciphertext);
    let core_cursor = b.engine.cloud().pull_cursor_name(Dataset::Core);
    let cursor = sync_cursor::read_or_epoch(&b.pool, &core_cursor)
        .await
        .unwrap();
    assert!(
        cursor >= sealed.modified_time,
        "游标 {cursor} 应越过解不开的 {}",
        sealed.modified_time
    );
}

/// 切换云端后端无缝保持加密；移除设备时按本机密钥加密墓碑，同口令设备可解密生效。
#[tokio::test]
async fn encryption_survives_backend_switch_and_seals_tombstone() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    let b = make_device("device-b", drive.clone()).await;
    let pass = "switch-and-tombstone-pass";

    a.engine.enable_encryption(pass.into()).await.unwrap();
    b.engine.enable_encryption(pass.into()).await.unwrap();
    insert_sealed(&a, "DriveOnly", Local::now(), 60).await;
    insert_sealed(&b, "PeerData", Local::now(), 60).await;
    a.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();
    a.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 1);

    // A 在 Drive 上移除自身：上传加密墓碑，同口令的 B 拉取后清掉 A 的数据
    let cleared_at = utc_now_rfc3339();
    {
        let paused = a.engine.pause_flushes().await;
        paused.remove_device("device-a", &cleared_at).await.unwrap();
    }
    let tomb = drive
        .find_by_name("device.device-a.tombstone.json")
        .await
        .unwrap()
        .unwrap();
    assert!(
        serde_json::from_slice::<serde_json::Value>(&drive.download(&tomb.id).await.unwrap())
            .is_err()
    );
    b.engine.sync_now().await.unwrap();
    assert_eq!(count_for_device(&b, "device-a").await, 0);

    // A 切换到全新的 WebDAV 后端：无需任何额外操作，下一轮直接全密文上云
    let dav = Arc::new(FakeDav::new());
    {
        let mut paused = a.engine.pause_flushes().await;
        switch_backend(
            &a.pool,
            &a.self_id,
            NewBackend::WebDav {
                server_url: "https://dav.example.com/dav/",
                user: "u",
                password: "p",
            },
        )
        .await
        .unwrap();
        paused.replace_cloud(CloudBackend::from(WebDavClient::with_fake_server(
            dav.clone(),
            a.pool.clone(),
            a.self_id.clone(),
        )));
    }
    a.engine.sync_now().await.unwrap();
    let dav_body = dav
        .file(&webdav_day_file("device-a", Local::now()))
        .await
        .expect("切换后端后应自动全量重传");
    assert!(
        serde_json::from_slice::<serde_json::Value>(&dav_body).is_err(),
        "切到 WebDAV 后上传的仍是密文"
    );
}

/// 清理本机旧云文件遇到瞬时失败时保留 `pending_clear_own = 1`，下一轮自动续做并完成重传。
#[tokio::test]
async fn encryption_retries_own_clear_after_transient_failure() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    insert_sealed(&a, "Before", Local::now(), 60).await;
    a.engine.sync_now().await.unwrap();

    a.engine
        .enable_encryption("retry-own-clear-passphrase".into())
        .await
        .unwrap();

    // 首次上传前注入瞬时失败，确保重传队列不会丢失，恢复重试后全部以密文落云
    drive.fail_next_upserts(1);
    assert!(a.engine.sync_now().await.is_err());
    assert!(a.engine.status().await.encryption.reupload.is_some());

    a.engine.retry_failed().await.unwrap();
    assert_eq!(a.engine.status().await.pending, 0);
    assert!(a.engine.status().await.encryption.reupload.is_none());
    for f in drive.list_appdata_files("").await.unwrap() {
        if f.name.starts_with("device.device-a.") && !f.name.ends_with(".version.json") {
            let bytes = drive.download(&f.id).await.unwrap();
            assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_err());
        }
    }
}

/// WebDAV 上开启加密：删本机旧目录时网址带尾斜杠，nginx 这类服务器也删得掉，同步不卡住。
#[tokio::test]
async fn webdav_encryption_clears_own_folder_on_nginx() {
    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("webdav-a", dav.clone()).await;
    insert_sealed(&a, "Before", Local::now(), 60).await;
    a.engine.sync_now().await.unwrap();

    a.engine
        .enable_encryption("trailing-slash-passphrase".into())
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    assert!(a.engine.status().await.encryption.reupload.is_none());
    let body = dav
        .file(&webdav_day_file("webdav-a", Local::now()))
        .await
        .expect("清掉旧目录后应全量重传");
    assert!(
        serde_json::from_slice::<serde_json::Value>(&body).is_err(),
        "重传的是密文"
    );
}

/// 本机存的同步密钥解不开（重装系统后本机主密钥变了）：报「密钥解不开」，不报「要重新登录」。
/// 重新登录修不好它，报成登录失效会让用户一直重新登录。
#[tokio::test]
async fn unreadable_sync_key_is_not_reported_as_signed_out() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    a.engine
        .enable_encryption("unreadable-key-passphrase".into())
        .await
        .unwrap();
    // 换成本机主密钥解不开的内容，相当于重装系统后读到旧库
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "UPDATE sync_encryption SET key_enc = zeroblob(60) WHERE id = 1",
                [],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();

    assert!(a.engine.sync_now().await.is_err());

    let status = a.engine.status().await;
    let last_error = status.last_error.unwrap();
    assert!(!last_error.starts_with("[CRED_EXPIRED]"), "{last_error}");
    assert!(last_error.contains("[SYNC_KEY_UNREADABLE]"), "{last_error}");
    assert!(status.encryption.key_unreadable);
}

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

// ─────────────── 一轮 push ───────────────
//
// 直接调 `PushRound::run` 的用例要看它的返回值，或者这一轮不能跑 pull。

/// 某台设备某天的活动日文件在 Drive 上的名字。
fn drive_day_file(device_id: &str, day: DateTime<Local>) -> String {
    format!(
        "device.{device_id}.activities.{}.ndjson",
        day.format("%Y-%m-%d")
    )
}

/// outbox 里每一行的 entity，按 id 排。
async fn outbox_entities(pool: &DbPool) -> Vec<String> {
    pool.0
        .call(|conn| {
            let mut stmt = conn
                .prepare("SELECT entity FROM sync_outbox ORDER BY id")
                .db()?;
            let rows = stmt
                .query_map([], |r| r.get(0))
                .db()?
                .collect::<rusqlite::Result<Vec<String>>>()
                .db()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// 删掉 app_icons 表，再让图标文件待上传：push 生成图标文件时出错，别的文件照常生成。
async fn make_the_icons_file_fail_to_build(dev: &TestDevice) {
    dev.pool
        .0
        .call(|conn| conn.execute_batch("DROP TABLE app_icons").db())
        .await
        .unwrap();
    enqueue_entity(dev, "app_icon", "Code").await;
}

/// 一轮 push 返回出队的行数：传上去的加上丢掉的。两行活动在同一个文件里，算两行；
/// 认不出的一行丢掉，算一行。
#[tokio::test]
async fn a_push_round_returns_the_rows_it_uploaded_and_dropped() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive).await;
    let now = Local::now();
    insert_sealed(&a, "Code", now, 30).await;
    insert_sealed(&a, "Chrome", now, 60).await;
    enqueue_entity(&a, "no_such_entity", "1").await;

    let removed = super::push::PushRound::run(&a.engine.inner, &a.engine.cloud(), None)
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

    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    let mut first = Vec::new();
    for name in names {
        first.push(uploaded_at(&drive, name).await);
    }
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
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

    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    let (first_5, first_6) = (
        uploaded_at(&drive, day_5).await,
        uploaded_at(&drive, day_6).await,
    );
    insert_memory_session(&a, "2026-07-06", "t3", "g3").await;
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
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

    super::push::PushRound::run(&a.engine.inner, &cloud, None)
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

/// 清理旧文件失败（列文件时读不到 B 的 manifest 文件）：这一轮照常上传，下一轮再清理；
/// 清理成功以后不再清理。
#[tokio::test]
async fn webdav_a_failed_legacy_cleanup_does_not_stop_the_push_and_runs_again() {
    /// 第 `from` 条调用往后有没有读 B 的 manifest 文件。push 只有清理旧文件时才列别的设备的文件。
    async fn read_b_manifest_since(dav: &FakeDav, from: usize) -> bool {
        gets_since(dav, from)
            .await
            .contains(&"manifest.device-b.json".to_string())
    }

    let dav = Arc::new(FakeDav::new());
    let a = make_webdav_device("device-a", dav.clone()).await;
    let b = make_webdav_device("device-b", dav.clone()).await;
    b.engine.sync_now().await.unwrap();
    let today = Local::now();
    insert_sealed(&a, "Code", today, 30).await;
    let cloud = a.engine.cloud();

    dav.fail_gets_under(Some(("manifest.device-b.json", 500)))
        .await;
    let from = dav.calls().await.len();
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .expect("清理失败不影响上传");
    assert!(read_b_manifest_since(&dav, from).await);
    assert!(dav
        .file(&webdav_day_file("device-a", today))
        .await
        .is_some());
    assert_eq!(outbox_count(&a.pool).await, 0);

    dav.fail_gets_under(None).await;
    let from = dav.calls().await.len();
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(
        read_b_manifest_since(&dav, from).await,
        "上一轮失败了，这一轮再清理"
    );

    let from = dav.calls().await.len();
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(
        !read_b_manifest_since(&dav, from).await,
        "清理成功以后不再清理"
    );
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
    super::push::PushRound::run(&a.engine.inner, &a.engine.cloud(), None)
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
    super::push::PushRound::run(&a.engine.inner, &cloud, None)
        .await
        .unwrap();
    assert!(drive.find_by_name(name).await.unwrap().is_none());

    super::push::PushRound::run(&a.engine.inner, &cloud, None)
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

        let err = super::push::PushRound::run(&a.engine.inner, &cloud, None)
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
