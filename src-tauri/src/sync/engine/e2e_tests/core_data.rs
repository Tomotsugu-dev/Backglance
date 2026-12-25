//! 核心数据（活动、分类、设备、分组、图标）在两台设备之间推送、拉取，以及拉取的进度怎么记。

use std::sync::Arc;

use chrono::Local;

use super::fixtures::{
    ai_summary_count, count_for_device, enable_ai_summaries_sync, enqueue_entity, insert_sealed,
    make_device, outbox_count, sum_secs_for_device,
};
use crate::repo::sync::sync_cursor;
use crate::repo::test_util::DataDirOverride;
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::file_name::Dataset;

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
    super::super::pull::PullRound::run(&b.engine.inner, &b.engine.cloud(), None)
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
    super::super::pull::PullRound::run(&b.engine.inner, &cloud, None)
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

/// 应用组文件这一轮下载失败，它的成员文件时间更早、下载成功：成员因为缺组被外键拒绝，
/// 所以成员文件也不能算处理完。下一轮两个都补上，成员不丢。
#[tokio::test]
async fn a_member_file_waits_for_its_group_file() {
    use rusqlite::OptionalExtension;

    let drive = Arc::new(InMemoryDriveStore::new());
    let b = make_device("device-b", drive.clone()).await;
    let members = serde_json::json!([{
        "processName": "ProcGrp-FK", "groupId": "grp-fk",
        "updatedAt": "2026-05-15T09:00:02Z", "deletedAt": null,
    }]);
    let groups = serde_json::json!([{
        "id": "grp-fk", "displayName": "FK 组", "categoryId": null,
        "updatedAt": "2026-05-15T09:00:04Z", "deletedAt": null,
    }]);
    for (name, body) in [
        ("device.device-a.app_group_members.json", members),
        ("device.device-a.app_groups.json", groups),
    ] {
        drive
            .upsert_by_name(name, body.to_string().as_bytes())
            .await
            .unwrap();
    }

    drive
        .fail_next_download_of("device.device-a.app_groups.json")
        .await;
    b.engine.sync_now().await.unwrap();
    b.engine.sync_now().await.unwrap();

    let group_of_member: Option<String> = b
        .pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT group_id FROM app_group_members WHERE process_name = 'ProcGrp-FK'",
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
