//! 几个测试文件都用的东西：建设备、往设备里放数据、查设备和云端的状态。

use std::sync::Arc;

use chrono::{DateTime, Duration, Local, Timelike};

use crate::storage::{migrations, utc_now_rfc3339, DbPool, SqliteResultExt};
use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
use crate::sync::cloud::webdav::{save_test_credentials, Call, FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::SyncEngine;

pub(super) struct TestDevice {
    pub(super) pool: DbPool,
    pub(super) mem: crate::memory::MemoryDb,
    pub(super) engine: Arc<SyncEngine>,
    pub(super) self_id: String,
}

pub(super) async fn make_device(self_id: &str, drive: Arc<InMemoryDriveStore>) -> TestDevice {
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
pub(super) async fn enable_optional_sync(dev: &TestDevice) {
    let mut cfg = crate::repo::settings::load(&dev.pool).await.unwrap();
    cfg.sync_ai_summaries = true;
    cfg.sync_chat_history = true;
    cfg.sync_screen_memory = true;
    crate::repo::settings::save(&dev.pool, &cfg).await.unwrap();
}

/// 只打开 AI 总结这一挡（测试用:直接写 settings）。
pub(super) async fn enable_ai_summaries_sync(dev: &TestDevice) {
    let mut cfg = crate::repo::settings::load(&dev.pool).await.unwrap();
    cfg.sync_ai_summaries = true;
    crate::repo::settings::save(&dev.pool, &cfg).await.unwrap();
}

pub(super) async fn ai_summary_count(dev: &TestDevice) -> i64 {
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
pub(super) async fn inject_fake_auth(pool: &DbPool) {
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
pub(super) async fn publish_version_file(dev: &TestDevice) {
    dev.engine.sync_now().await.unwrap();
}

/// 插一行 sealed activity（origin='local'）+ 入一条对应 outbox，
/// 模拟 capture loop seal 完一个 session 后的 DB 状态。
pub(super) async fn insert_sealed(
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

pub(super) async fn count_for_device(dev: &TestDevice, device_id: &str) -> i64 {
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

pub(super) async fn sum_secs_for_device(dev: &TestDevice, device_id: &str) -> i64 {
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

/// 往记忆库插两条这台设备自己的会话，都在 2026-07-05：g1 先结束，g2 后结束。
pub(super) async fn insert_two_memory_sessions(dev: &TestDevice) {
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

pub(super) async fn outbox_count(pool: &DbPool) -> i64 {
    pool.0
        .call(|conn| {
            conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
                .db()
        })
        .await
        .unwrap()
}

/// 直接 INSERT 一条非 activity 的 outbox 行（payload 对这些 entity 无用，给 "{}"）。
pub(super) async fn enqueue_entity(dev: &TestDevice, entity: &str, pk: &str) {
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

pub(super) async fn make_webdav_device(self_id: &str, dav: Arc<FakeDav>) -> TestDevice {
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
pub(super) fn webdav_day_file(device_id: &str, day: DateTime<Local>) -> String {
    format!(
        "{device_id}/activities/{}/{}.ndjson",
        day.format("%Y"),
        day.format("%Y-%m-%d")
    )
}

/// 把 `dev` 弄成「旧版本拉完了 `peer` 的核心数据」的样子：书签里只有核心数据集，
/// 旧版本不认识的数据集没有书签。
pub(super) async fn bookmark_core_like_an_older_version(
    dev: &TestDevice,
    dav: &FakeDav,
    peer: &str,
) {
    let path = format!("manifest.{peer}.json");
    let manifest: serde_json::Value =
        serde_json::from_slice(&dav.file(&path).await.unwrap()).unwrap();
    let files = manifest["files"].as_object().unwrap();
    let latest = files.values().filter_map(|n| n.as_u64()).max().unwrap();
    let bookmarks = serde_json::json!({
        "core": { "processed": latest, "manifest_time": dav.modified_time_of(&path).await },
    });
    let name = format!("webdav.fake.peer.{peer}");
    crate::repo::sync::sync_cursor::write(&dev.pool, &name, &bookmarks.to_string())
        .await
        .unwrap();
}

/// 调用记录里第 `from` 条往后的 GET 路径。
pub(super) async fn gets_since(dav: &FakeDav, from: usize) -> Vec<String> {
    dav.calls().await[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Get(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

/// 等到 `done` 成立；5 秒还不成立就失败。
pub(super) async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !done().await {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("等了 5 秒还没有：{what}"));
}

/// 等正在跑的这一轮结束。
pub(super) async fn wait_until_idle(dev: &TestDevice) {
    wait_until("这一轮结束", async || {
        !dev.engine.status().await.sync_in_flight
    })
    .await;
}

/// outbox 里每一行的 entity，按 id 排。
pub(super) async fn outbox_entities(pool: &DbPool) -> Vec<String> {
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
pub(super) async fn make_the_icons_file_fail_to_build(dev: &TestDevice) {
    dev.pool
        .0
        .call(|conn| conn.execute_batch("DROP TABLE app_icons").db())
        .await
        .unwrap();
    enqueue_entity(dev, "app_icon", "Code").await;
}
