//! Push: rewrites this device's changed files in the cloud, each one whole.
//!
//! The outbox says which files to rewrite: each row points to one file, and a
//! round rewrites a file only once. `push_optional` compares fingerprints to
//! decide the optional datasets. Deleting sessions from a screen-memory day may
//! not change the fingerprint, so the outbox marks that day dirty.
//!
//! The per-kind builders live under `kinds/` behind [`Builder`](kinds::Builder).

mod kinds;
mod outbox;

use std::sync::Arc;

use super::encryption::{seal_if_needed, SyncKey};
use super::io;
use super::Inner;
use crate::error::{Error, Result};
use crate::memory::MemoryDb;
use crate::repo::settings::Settings;
use crate::repo::sync_versions;
use crate::storage::utc_now_rfc3339;
use crate::sync::cloud::{CloudBackend, FailureKind};
use crate::sync::file_name::{Dataset, FileKind, FileName};
use crate::sync::payload::VersionPayload;
use kinds::Builder;
use outbox::dirty_files;

const PUSH_BATCH_SIZE: usize = 200;

/// 在调用方已持有 `flush_gate` 并确认登录的前提下，执行一轮 push，返回本轮出队的 outbox 行数。
///
/// 返回值包含已上传行数与被丢弃的无效/已关闭数据集行数。
pub(super) async fn push_locked(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
) -> Result<usize> {
    let round = push_round(inner, cloud, key).await;
    let ended = cloud.end_push_round().await;
    let removed = round?;
    ended?;
    Ok(removed)
}

async fn push_round(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
) -> Result<usize> {
    // TODO(ADR-0003, ADR-0004): remove once active devices have upgraded past the
    // releases that stopped publishing these files.
    if !inner
        .legacy_cloud_files_checked
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        match delete_legacy_cloud_files(inner, cloud).await {
            Ok(()) => inner
                .legacy_cloud_files_checked
                .store(true, std::sync::atomic::Ordering::SeqCst),
            Err(e) => {
                log::warn!("push: old cloud files not removed, retrying next tick: {e}")
            }
        }
    }

    // 版本文件每轮最先传，落后的设备也传：别的设备要靠它知道这台设备的版本（ADR-0024）。
    // 传不上就结束这一轮，下一轮再试：后面的文件多半也会失败，比如空间满了。
    publish_version(inner, cloud).await?;
    // 本机落后时不上传别的文件：旧版本改过的共享数据会丢掉新版本加的字段。
    // 待上传的行留在队列里，更新以后照常上传。
    if sync_versions::update_required(&inner.pool).await?.is_some() {
        return Ok(0);
    }

    let cfg = crate::repo::settings::load(&inner.pool).await?;
    // Take the memory database once for this round. It can be turned off during the round, so a
    // second `get` could disagree with the datasets chosen here
    let mem = inner.mem.get();
    // The optional datasets (AI summaries, chat history and screen memory) are pushed when their
    // fingerprints change. This runs before the early return on an empty outbox, so every push
    // round reaches it.
    if let Err(e) = push_optional(inner, cloud, key, &cfg, mem).await {
        log::warn!("push of the optional datasets failed: {e}");
    }

    // When screen memory sync is on but the memory database cannot be used, keep the memory rows in
    // the outbox until the database works again. Do not read them now: they would fill the batch and
    // hold back the other rows
    let keep_memory = cfg.sync_screen_memory && mem.is_none();
    let rows = io::read_due_outbox(&inner.pool, PUSH_BATCH_SIZE, keep_memory).await?;
    if rows.is_empty() {
        return Ok(0);
    }

    let (mut files, mut dropped_ids) = dirty_files(&rows);
    let enabled = super::enabled_datasets(&cfg, mem.is_some());
    files.retain(|kind, ids| {
        let on = enabled.contains(&kind.dataset());
        if !on {
            dropped_ids.append(ids);
        }
        on
    });
    // Drop the rows that will not be uploaded: rows nothing recognizes, and rows of
    // a dataset that is switched off. Kept, they would be read again every round,
    // take places in each batch, and keep "pending" on the Devices page from going
    // down.
    if !dropped_ids.is_empty() {
        io::delete_outbox_rows(&inner.pool, &dropped_ids).await?;
    }
    let dropped = dropped_ids.len();
    if files.is_empty() {
        return Ok(dropped);
    }

    let self_id = inner.self_id.as_str();
    if self_id.is_empty() {
        log::debug!("sync push 跳过：self_id 为空（device 未初始化）");
        return Ok(dropped);
    }
    let mut succeeded_ids: Vec<i64> = Vec::new();
    let mut failed_ids: Vec<i64> = Vec::new();
    let mut last_err: Option<Error> = None;

    let builder = Builder::new(&inner.pool, mem, self_id);
    for (kind, ids) in files {
        let name = FileName {
            device_id: self_id.to_string(),
            kind: kind.clone(),
        }
        .to_file_name();
        let content = match builder
            .build(&kind)
            .await
            .and_then(|plain| seal_if_needed(key, &name, plain))
        {
            Ok(c) => c,
            Err(e) => {
                log::warn!("生成 {} 内容失败: {e}", name);
                failed_ids.extend(&ids);
                last_err = Some(e);
                continue;
            }
        };
        let upsert_res = cloud.upsert_by_name(&name, &content).await;
        match upsert_res {
            Ok(_) => succeeded_ids.extend(&ids),
            Err(e) => {
                log::warn!("上传 {} 失败: {e}", name);
                failed_ids.extend(&ids);
                // A failure the user has to fix (out of space, expired account,
                // invalid credential) stops the other files too: end the round
                // here instead of sending requests that will fail. So does a
                // server that asks us to slow down (ServerBusy).
                let stop = cloud.failure_kind(&e) != FailureKind::Transient;
                last_err = Some(e);
                if stop {
                    break;
                }
            }
        }
    }

    if !succeeded_ids.is_empty() {
        io::delete_outbox_rows(&inner.pool, &succeeded_ids).await?;
        let mut s = inner.status.write().await;
        s.last_pushed_at = Some(utc_now_rfc3339());
        s.last_error = None;
    }

    if let Some(e) = last_err {
        // Only a Transient failure counts one more failure on these rows and
        // delays their next try. Any other failure leaves the rows as they
        // are: once the problem is fixed, the next round uploads them.
        if cloud.failure_kind(&e) == FailureKind::Transient {
            io::bump_outbox_retry(&inner.pool, &failed_ids, &e.to_string()).await?;
        }
        return Err(e);
    }

    log::info!("sync push 成功，共 {} 行 outbox 出队", succeeded_ids.len());
    Ok(succeeded_ids.len() + dropped)
}

/// Cloud files this device no longer publishes, by kind: `app_categories`
/// (ADR-0004) and `process_paths` (ADR-0003). Older versions left them behind,
/// nothing reads them any more, and they keep process names and paths the user
/// may since have removed.
const LEGACY_CLOUD_FILE_KINDS: [&str; 2] = ["app_categories", "process_paths"];

/// Deletes this device's copies of the files in [`LEGACY_CLOUD_FILE_KINDS`] from
/// the cloud. Only this device's copies are touched: every device cleans up its
/// own files once it upgrades.
///
/// TODO(ADR-0003, ADR-0004): remove once active devices have upgraded.
async fn delete_legacy_cloud_files(inner: &Arc<Inner>, cloud: &CloudBackend) -> Result<()> {
    if inner.self_id.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = LEGACY_CLOUD_FILE_KINDS
        .iter()
        .map(|kind| format!("device.{}.{kind}.json", inner.self_id))
        .collect();
    let files = cloud.list_all().await?;
    for file in files.into_iter().filter(|f| names.contains(&f.name)) {
        cloud.delete(&file.id).await?;
        log::info!("push: removed {} from the cloud", file.name);
    }
    Ok(())
}

/// 版本文件和上次上传的不一样时上传它（ADR-0024）。文件内容就是推送指纹，所以开关加密、
/// 清掉推送指纹以后会重传。不加密：没有口令的设备也要读到它。
async fn publish_version(inner: &Arc<Inner>, cloud: &CloudBackend) -> Result<()> {
    if inner.self_id.is_empty() {
        return Ok(());
    }
    let content = serde_json::to_string(&VersionPayload::this_app())?;
    let fingerprint = cloud.version_fingerprint_name();
    if io::read_cursor(&inner.pool, &fingerprint).await? == content {
        return Ok(());
    }
    let name = FileName {
        device_id: inner.self_id.clone(),
        kind: FileKind::Version,
    }
    .to_file_name();
    cloud.upsert_by_name(&name, content.as_bytes()).await?;
    io::write_cursor(&inner.pool, &fingerprint, &content).await?;
    Ok(())
}

// TODO: once the pull and push refactor is done, move the optional datasets to the outbox too and
// remove the fingerprints. Chat history and screen memory get an outbox table in the memory
// database, written in the same transaction as the data, with one row per day. AI summaries use
// the outbox in the main database. `read_due_outbox` then no longer needs `without_memory`. Write
// the design and an ADR first.
/// 每轮 push 调一次:对启用的数据集做水位线检测,变了才上传。
/// 单个数据集失败只记 warn(下一轮水位线仍不同会重试),不阻塞其它数据集。
///
/// 与 outbox 驱动的核心数据集不同,这三类走**水位线检测**:
/// 每轮 push 先算数据集当前水位(最大时间戳+行数),与 sync_cursor 里存的
/// 上次推送水位比对,变了才全量重建文件上传——记忆库没有 outbox,
/// ai_summaries 也明确不入 outbox,这条路径对两边一视同仁。
///
/// 开关语义:settings 三挡分别门控各自数据集的**推与拉**。拉取时每一类有自己的
/// 游标(`pull.ai_summaries` / `pull.chat` / `pull.memory`,见 ADR-0006):开关关着
/// 那一类不拉、游标不动,打开后从停下的地方接着拉,历史文件自然补上。
async fn push_optional(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    cfg: &Settings,
    mem: Option<&MemoryDb>,
) -> Result<()> {
    let self_id = inner.self_id.as_str();
    if self_id.is_empty() {
        return Ok(());
    }

    let builder = Builder::new(&inner.pool, mem, self_id);
    for dataset in super::enabled_datasets(cfg, mem.is_some()) {
        let res = match dataset {
            // The outbox drives these; push_round uploads them.
            Dataset::Core | Dataset::SiteRules | Dataset::SuperCategories => continue,
            // publish_version 每轮开头上传。
            Dataset::Version => continue,
            Dataset::AiSummaries => push_ai_summaries(inner, cloud, key, &builder).await,
            Dataset::Chat => push_chat(inner, cloud, key, &builder).await,
            Dataset::Memory => push_memory(inner, cloud, key, &builder).await,
        };
        if let Err(e) = res {
            log::warn!("push {} 失败: {e}", dataset.name());
        }
    }
    Ok(())
}

/// 按需封装密文后上传本机的单个数据文件。
async fn upload(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    kind: FileKind,
    content: Vec<u8>,
) -> Result<()> {
    let name = FileName {
        device_id: inner.self_id.clone(),
        kind,
    }
    .to_file_name();
    let body = seal_if_needed(key, &name, content)?;
    cloud.upsert_by_name(&name, &body).await?;
    Ok(())
}

async fn push_ai_summaries(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    builder: &Builder<'_>,
) -> Result<()> {
    let watermark = builder.fingerprint(Dataset::AiSummaries).await?;
    let name = cloud.push_fingerprint_name(Dataset::AiSummaries);
    if io::read_cursor(&inner.pool, &name).await? == watermark {
        return Ok(());
    }
    let content = builder.build(&FileKind::AiSummaries).await?;
    upload(inner, cloud, key, FileKind::AiSummaries, content).await?;
    io::write_cursor(&inner.pool, &name, &watermark).await?;
    log::info!("push ai_summaries: uploaded");
    Ok(())
}

async fn push_chat(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    builder: &Builder<'_>,
) -> Result<()> {
    let watermark = builder.fingerprint(Dataset::Chat).await?;
    let name = cloud.push_fingerprint_name(Dataset::Chat);
    if io::read_cursor(&inner.pool, &name).await? == watermark {
        return Ok(());
    }
    let content = builder.build(&FileKind::Chat).await?;
    upload(inner, cloud, key, FileKind::Chat, content).await?;
    io::write_cursor(&inner.pool, &name, &watermark).await?;
    log::info!("push chat: uploaded");
    Ok(())
}

async fn push_memory(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    builder: &Builder<'_>,
) -> Result<()> {
    let watermark = builder.fingerprint(Dataset::Memory).await?;
    let name = cloud.push_fingerprint_name(Dataset::Memory);
    let prev = io::read_cursor(&inner.pool, &name).await?;
    if prev == watermark || watermark.is_empty() {
        return Ok(());
    }
    // TODO: the fingerprint is written only after the last day, so one failed
    // day makes the next round upload every day again. The first push sends
    // every day, so a rate-limited server gets the same uploads each round.
    let days = builder.changed_memory_days(prev).await?;
    for day in &days {
        let Ok(date) = day.parse::<chrono::NaiveDate>() else {
            log::warn!("push memory: local_date {day:?} is not a date, skipped");
            continue;
        };
        let kind = FileKind::Memory(date);
        let content = builder.build(&kind).await?;
        upload(inner, cloud, key, kind, content).await?;
    }
    io::write_cursor(&inner.pool, &name, &watermark).await?;
    if !days.is_empty() {
        log::info!("push memory: {} 天的会话文件", days.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::{fresh_test_pool, TEST_SELF_ID};
    use crate::sync::payload::SuperCategoryPayload;

    #[tokio::test]
    async fn build_super_categories_exports_rows_with_tombstones() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute(
                    "INSERT INTO super_categories(id, name, color, icon, sort_order, updated_at, deleted_at)
                     VALUES('zz', 'Gone', '#000000', 'Box', 9, '2026-06-01T00:00:00Z', '2026-06-01T00:00:00Z')",
                    [],
                )
                .unwrap();
                Ok(())
            })
            .await
            .unwrap();
        let bytes = Builder::new(&pool, None, TEST_SELF_ID)
            .build(&FileKind::SuperCategories)
            .await
            .unwrap();
        let rows: Vec<SuperCategoryPayload> = serde_json::from_slice(&bytes).unwrap();
        assert!(rows
            .iter()
            .any(|r| r.id == "work" && r.deleted_at.is_none()));
        let gone = rows.iter().find(|r| r.id == "zz").unwrap();
        assert_eq!(gone.deleted_at.as_deref(), Some("2026-06-01T00:00:00Z"));
    }
}
