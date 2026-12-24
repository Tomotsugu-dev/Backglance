//! 每台设备各自开关的端到端加密（ADR-0023）：谁读得到谁的文件，解不开的文件怎么处理。

use std::sync::Arc;

use chrono::{Duration, Local};

use super::fixtures::{
    ai_summary_count, count_for_device, enable_ai_summaries_sync, insert_sealed, make_device,
    make_webdav_device, webdav_day_file,
};
use crate::repo::sync::sync_cursor;
use crate::storage::{utc_now_rfc3339, SqliteResultExt};
use crate::sync::backend_switch::{switch_backend, NewBackend};
use crate::sync::cloud::drive::InMemoryDriveStore;
use crate::sync::cloud::webdav::{FakeDav, WebDavClient};
use crate::sync::cloud::CloudBackend;
use crate::sync::engine::encryption::generate_passphrase;
use crate::sync::file_name::Dataset;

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

/// A 传过 AI 总结，关掉这个开关，再开启加密：云上旧的明文 AI 总结也要删掉。
/// 清理要列出本机的全部文件，不能只列正在同步的数据集。
#[tokio::test]
async fn drive_turning_on_encryption_deletes_files_of_datasets_that_are_off() {
    let drive = Arc::new(InMemoryDriveStore::new());
    let a = make_device("device-a", drive.clone()).await;
    enable_ai_summaries_sync(&a).await;
    a.pool
        .0
        .call(|conn| {
            conn.execute(
                "INSERT INTO ai_summaries(source, local_date, segment_idx, label, start_hour,
                                          end_hour, content, model, status, error, generated_at)
                 VALUES ('daily','2026-05-15',0,'上午',9,12,'写了代码','m','ok',NULL,
                         '2026-05-15T10:00:00Z')",
                [],
            )
            .db()
        })
        .await
        .unwrap();
    insert_sealed(&a, "Code", Local::now(), 30).await;
    a.engine.sync_now().await.unwrap();
    let ai_summaries = "device.device-a.ai_summaries.json";
    assert!(drive.find_by_name(ai_summaries).await.unwrap().is_some());

    let mut cfg = crate::repo::settings::load(&a.pool).await.unwrap();
    cfg.sync_ai_summaries = false;
    crate::repo::settings::save(&a.pool, &cfg).await.unwrap();
    a.engine
        .enable_encryption("dataset-off-passphrase".into())
        .await
        .unwrap();
    a.engine.sync_now().await.unwrap();

    let mut plain = Vec::new();
    for f in drive.list_appdata_files("").await.unwrap() {
        let body = drive.download(&f.id).await.unwrap();
        if std::str::from_utf8(&body).is_ok() {
            plain.push(f.name);
        }
    }
    assert_eq!(
        plain,
        vec!["device.device-a.version.json"],
        "只有版本文件是明文"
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
