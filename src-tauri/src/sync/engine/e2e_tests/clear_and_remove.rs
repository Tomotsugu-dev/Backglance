//! 「清空数据」和「从云端移除本设备」：本机、云端、别的设备上各自删掉什么、留下什么。

use std::sync::Arc;

use chrono::Local;

use super::fixtures::{count_for_device, inject_fake_auth, insert_sealed, make_device, TestDevice};
use crate::repo::test_util::DataDirOverride;
use crate::storage::SqliteResultExt;
use crate::sync::cloud::drive::InMemoryDriveStore;

async fn signed_in(dev: &TestDevice) -> bool {
    crate::sync::backend_switch::current_state(&dev.pool)
        .await
        .unwrap()
        .signed_in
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
