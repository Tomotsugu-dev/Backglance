//! 本机独立同步加密的引擎协调层（ADR-0023）。
//!
//! 职责极简：
//! - 持久化本机密钥（`sync_encryption` 单行表，不依赖任何云端控制文件）；
//! - 每轮同步前若 `pending_clear_own = 1`，先删掉本机在云端的旧文件再恢复推拉；
//! - 提供 `enable`（开启/更换口令）与 `disable`（关闭加密）两个纯本地操作，写库后叫醒后台。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::Serialize;

use super::super::Inner;
use super::key::{self, SyncKey, MIN_PASSPHRASE_CHARS};
use crate::error::{Error, Result};
use crate::repo::outbox::enqueue_every_file;
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::cloud::{self, CloudBackend};
use crate::sync::local_key::{aes_decrypt, aes_encrypt, derive_master_key};

// ─────────────── 前端状态 DTO（挂在 SyncStatus.encryption） ───────────────

/// 设备页展示的本机端到端加密状态。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionStatus {
    /// 本机是否已开启端到端加密。
    pub enabled: bool,
    /// 开启、更换口令或关闭后的本机全量重传进度；无重传任务时为 `None`。
    pub reupload: Option<ReuploadProgress>,
    /// 拉取时是否遇到本机无法解密的密文文件（未开启加密，或与其他设备口令不一致）。
    pub has_unreadable_ciphertext: bool,
    /// 本机已保存的密钥因本机主密钥变动（如重装系统、迁移用户目录）无法解开，需重新输入口令。
    pub key_unreadable: bool,
}

/// 本机全量重传进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReuploadProgress {
    pub done: u64,
    pub total: u64,
}

// ─────────────── 每轮同步准备（调用方已持有 flush_gate） ───────────────

/// 每轮推拉前执行：
/// 1. 若有未完成的「清理本机云端旧文件」待办，先删本机云端文件并清标志（断网自动下轮续做）；
/// 2. 解密返回本机当前的 [`SyncKey`]（未开启时为 `None`）。
///
/// 若本机开启了加密但 `key_enc` 无法被本机主密钥解密，直接返回 `Err` 阻断本轮上传，
/// 防止退回明文。
pub(crate) async fn prepare_round(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
) -> Result<Option<SyncKey>> {
    let row = load_raw(&inner.pool).await?;

    if row.pending_clear_own && !inner.self_id.is_empty() {
        cloud.delete_device_files(&inner.self_id).await?;
        clear_pending_own(&inner.pool).await?;
    }

    let Some(blob) = row.key_enc else {
        return Ok(None);
    };
    let key = decrypt_sync_key(&blob)?;
    Ok(Some(key))
}

/// 读取当前本机同步密钥（供 `Paused::remove_device` 按本机模式封装墓碑用）。
pub(crate) async fn active_key(pool: &DbPool) -> Result<Option<SyncKey>> {
    let row = load_raw(pool).await?;
    match row.key_enc {
        Some(blob) => Ok(Some(decrypt_sync_key(&blob)?)),
        None => Ok(None),
    }
}

// ─────────────── 两个本机用户操作（纯本地落库 + 叫醒后台，不发网络请求） ───────────────

/// 开启端到端加密或更换本机口令：
/// - 在 `spawn_blocking` 中完成 Argon2id 派生，不占 `flush_gate`；
/// - 持锁单事务写新密钥、标记清理本机云端旧文件、清空 `sync_cursor`（重拉对端历史密文 + 重置可选数据集水位线）、
///   全量入队本机文件，然后叫醒后台循环。
pub(crate) async fn enable(inner: &Arc<Inner>, passphrase: String) -> Result<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(Error::PassphraseTooShort);
    }
    let key = tokio::task::spawn_blocking(move || key::derive_key(&passphrase))
        .await
        .map_err(|e| Error::Other(format!("join kdf task: {e}")))??;
    let key_enc = encrypt_sync_key(&key)?;

    {
        let _gate = inner.flush_gate.lock().await;
        let self_id = inner.self_id.clone();
        inner
            .pool
            .0
            .call(move |conn| {
                let tx = conn.transaction().db()?;
                // 重置所有游标（Drive 游标与 WebDAV 书签），让下一轮重新拉取并解密之前跳过过的历史密文；
                // 同时重置可选数据集的推送水位线，使 AI 总结/聊天/记忆一并加密重传。
                tx.execute("DELETE FROM sync_cursor", []).db()?;
                let total = enqueue_and_count(&tx, &self_id).db()?;
                upsert_row(&tx, Some(&key_enc), true, total).db()?;
                tx.commit().db()?;
                Ok(())
            })
            .await?;
    }

    inner.unreadable_ciphertext.store(false, Ordering::Relaxed);
    inner.wake.notify_one();
    Ok(())
}

/// 关闭本机端到端加密：
/// - 清空本机密钥、标记清理本机云端旧密文、重置可选数据集推送水位线、全量入队本机文件，然后叫醒后台循环。
/// - 仅影响本机，不改动云端其他设备的文件。
pub(crate) async fn disable(inner: &Arc<Inner>) -> Result<()> {
    {
        let _gate = inner.flush_gate.lock().await;
        let self_id = inner.self_id.clone();
        inner
            .pool
            .0
            .call(move |conn| {
                let tx = conn.transaction().db()?;
                // 仅重置可选数据集推送水位线，保留 pull 游标（明文本来就能读）
                cloud::clear_all_push_fingerprints(&tx).db()?;
                let total = enqueue_and_count(&tx, &self_id).db()?;
                upsert_row(&tx, None, true, total).db()?;
                tx.commit().db()?;
                Ok(())
            })
            .await?;
    }

    inner.unreadable_ciphertext.store(false, Ordering::Relaxed);
    inner.wake.notify_one();
    Ok(())
}

// ─────────────── 状态查询与重传进度收尾 ───────────────

/// 生成设备页展示的 [`EncryptionStatus`]（只读本机表，不加 `flush_gate`）。
pub(crate) async fn status(
    pool: &DbPool,
    unsent: u64,
    has_unreadable_ciphertext: bool,
) -> EncryptionStatus {
    let Ok(row) = load_raw(pool).await else {
        return EncryptionStatus::default();
    };
    let enabled = row.key_enc.is_some();
    let key_unreadable = row
        .key_enc
        .as_deref()
        .is_some_and(|blob| decrypt_sync_key(blob).is_err());
    let reupload = row.reupload_total.filter(|_| unsent > 0).map(|total| {
        let done = total.saturating_sub(unsent).min(total);
        ReuploadProgress { done, total }
    });
    EncryptionStatus {
        enabled,
        reupload,
        has_unreadable_ciphertext,
        key_unreadable,
    }
}

/// outbox 全部清零后清空 `reupload_total`，避免后续普通同步误显示重传进度条。
pub(crate) async fn clear_reupload_if_done(pool: &DbPool) -> Result<()> {
    pool.0
        .call(|conn| {
            conn.execute(
                "UPDATE sync_encryption SET reupload_total = NULL
                  WHERE id = 1 AND reupload_total IS NOT NULL",
                [],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

// ─────────────── 底层 SQLite 读写与本机密钥加解密 ───────────────

struct RawRow {
    key_enc: Option<Vec<u8>>,
    pending_clear_own: bool,
    reupload_total: Option<u64>,
}

async fn load_raw(pool: &DbPool) -> Result<RawRow> {
    let raw: Option<(Option<Vec<u8>>, i64, Option<i64>)> = pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT key_enc, pending_clear_own, reupload_total
                   FROM sync_encryption WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .db()
        })
        .await?;
    let Some((key_enc, pending, total)) = raw else {
        return Ok(RawRow {
            key_enc: None,
            pending_clear_own: false,
            reupload_total: None,
        });
    };
    Ok(RawRow {
        key_enc,
        pending_clear_own: pending != 0,
        reupload_total: total.filter(|&n| n > 0).map(|n| n as u64),
    })
}

async fn clear_pending_own(pool: &DbPool) -> Result<()> {
    pool.0
        .call(|conn| {
            conn.execute(
                "UPDATE sync_encryption SET pending_clear_own = 0 WHERE id = 1",
                [],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

fn enqueue_and_count(tx: &rusqlite::Transaction, self_id: &str) -> rusqlite::Result<Option<i64>> {
    if self_id.is_empty() {
        return Ok(None);
    }
    enqueue_every_file(tx, self_id)?;
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))?;
    Ok((total > 0).then_some(total))
}

fn upsert_row(
    tx: &rusqlite::Transaction,
    key_enc: Option<&[u8]>,
    pending_clear_own: bool,
    reupload_total: Option<i64>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO sync_encryption (id, key_enc, pending_clear_own, reupload_total)
         VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
           key_enc           = excluded.key_enc,
           pending_clear_own = excluded.pending_clear_own,
           reupload_total    = excluded.reupload_total",
        rusqlite::params![key_enc, i64::from(pending_clear_own), reupload_total],
    )?;
    Ok(())
}

fn encrypt_sync_key(key: &SyncKey) -> Result<Vec<u8>> {
    aes_encrypt(&derive_master_key()?, key.as_bytes())
}

/// 解开本机存的同步密钥。
///
/// 解不开时报 [`Error::SyncKeyUnreadable`]，不报 [`Error::Crypto`]：后端会把 `Crypto` 当成登录失效，
/// 用户重新登录也修不好。
fn decrypt_sync_key(blob: &[u8]) -> Result<SyncKey> {
    let raw = aes_decrypt(&derive_master_key()?, blob).map_err(|_| Error::SyncKeyUnreadable)?;
    let bytes: [u8; 32] = raw.try_into().map_err(|_| Error::SyncKeyUnreadable)?;
    Ok(SyncKey::from_bytes(bytes))
}
