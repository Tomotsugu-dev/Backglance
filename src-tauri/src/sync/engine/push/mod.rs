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

/// Shared context for all steps in a single push round, constructed by
/// [`Self::run`] once this device is confirmed not to be behind a peer's version.
pub(super) struct PushRound<'a> {
    inner: &'a Arc<Inner>,
    cloud: &'a CloudBackend,
    key: Option<&'a SyncKey>,
    mem: Option<&'a MemoryDb>,
    settings: Settings,
}

impl<'a> PushRound<'a> {
    /// Runs one push round: publishes the version file, pushes changed optional
    /// datasets, then flushes a batch of dirty files from the outbox. Always
    /// calls `cloud.end_push_round()` before returning, even on error.
    ///
    /// Returns the number of outbox rows removed (uploaded or dropped as
    /// invalid/disabled), or `0` after publishing the version file if this
    /// device is behind a peer's sync version (ADR-0024).
    ///
    /// # Preconditions
    ///
    /// - Caller holds `Inner::flush_gate` (keeps `cloud` and `key` fixed for
    ///   the round).
    /// - Credentials are ready via [`CloudBackend::ensure_credential`], and
    ///   `key` comes from this round's encryption preparation.
    pub(super) async fn run(
        inner: &'a Arc<Inner>,
        cloud: &'a CloudBackend,
        key: Option<&'a SyncKey>,
    ) -> Result<usize> {
        let pushed: Result<usize> = async {
            delete_legacy_cloud_files_once(inner, cloud).await;

            // Always publish our version first so peers can see it (ADR-0024).
            publish_version(inner, cloud).await?;
            // Skip other uploads while outdated so we don't strip newer fields.
            if sync_versions::update_required(&inner.pool).await?.is_some() {
                return Ok(0);
            }

            let settings = crate::repo::settings::load(&inner.pool).await?;
            // Take the memory database once for this round. It can be turned off during the round,
            // so a second `get` could disagree with the datasets chosen here
            let mem = inner.mem.get();
            let round = PushRound {
                inner,
                cloud,
                key,
                mem,
                settings,
            };
            // The optional datasets (AI summaries, chat history and screen memory) are pushed when
            // their fingerprints change. This runs before the early return on an empty outbox, so
            // every push round reaches it.
            if let Err(e) = round.push_optional().await {
                log::warn!("push of the optional datasets failed: {e}");
            }
            round.push_outbox().await
        }
        .await;

        // Always finalize the round even if `pushed` failed: WebDAV flushes any
        // already-uploaded changes into its manifest here (ADR-0008, ADR-0009).
        // Propagate `pushed`'s error first if both fail.
        let ended = cloud.end_push_round().await;
        let removed = pushed?;
        ended?;
        Ok(removed)
    }

    /// Reads a batch of due outbox rows, uploads each dirty file, and returns
    /// the number of rows removed (uploaded or dropped). If any file fails,
    /// succeeded rows are still deleted and the last error is returned.
    async fn push_outbox(&self) -> Result<usize> {
        let inner = self.inner;
        let cloud = self.cloud;
        // When screen memory sync is on but the memory database cannot be used, keep the memory
        // rows in the outbox until the database works again. Do not read them now: they would fill
        // the batch and hold back the other rows
        let keep_memory = self.settings.sync_screen_memory && self.mem.is_none();
        let rows = io::read_due_outbox(&inner.pool, PUSH_BATCH_SIZE, keep_memory).await?;
        if rows.is_empty() {
            return Ok(0);
        }

        let (mut files, mut dropped_ids) = dirty_files(&rows);
        let enabled = super::enabled_datasets(&self.settings, self.mem.is_some());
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
            log::debug!("sync push skipped: self_id is empty (device not initialized)");
            return Ok(dropped);
        }
        let mut succeeded_ids: Vec<i64> = Vec::new();
        let mut failed_ids: Vec<i64> = Vec::new();
        let mut last_err: Option<Error> = None;

        let builder = Builder::new(&inner.pool, self.mem, self_id);
        for (kind, ids) in files {
            let name = FileName {
                device_id: self_id.to_string(),
                kind: kind.clone(),
            }
            .to_file_name();
            let content = match builder
                .build(&kind)
                .await
                .and_then(|plain| seal_if_needed(self.key, &name, plain))
            {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("failed to build or seal {}: {e}", name);
                    failed_ids.extend(&ids);
                    last_err = Some(e);
                    continue;
                }
            };
            let upsert_res = cloud.upsert_by_name(&name, &content).await;
            match upsert_res {
                Ok(_) => succeeded_ids.extend(&ids),
                Err(e) => {
                    log::warn!("failed to upload {}: {e}", name);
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

        log::info!(
            "sync push done, dequeued {} outbox rows",
            succeeded_ids.len()
        );
        Ok(succeeded_ids.len() + dropped)
    }

    /// Pushes enabled optional datasets (`AiSummaries`, `Chat`, `Memory`) whose
    /// fingerprint differs from the last uploaded value stored in `sync_cursor`.
    ///
    /// Each dataset runs independently: failures are logged as warnings without
    /// updating its fingerprint (so the next round retries) and do not block
    /// other datasets.
    async fn push_optional(&self) -> Result<()> {
        let self_id = self.inner.self_id.as_str();
        if self_id.is_empty() {
            return Ok(());
        }

        let builder = Builder::new(&self.inner.pool, self.mem, self_id);
        for dataset in super::enabled_datasets(&self.settings, self.mem.is_some()) {
            let res = match dataset {
                // The outbox drives these; push_outbox uploads them.
                Dataset::Core | Dataset::SiteRules | Dataset::SuperCategories => continue,
                // Published at the start of every round by `publish_version`.
                Dataset::Version => continue,
                Dataset::AiSummaries => self.push_ai_summaries(&builder).await,
                Dataset::Chat => self.push_chat(&builder).await,
                Dataset::Memory => self.push_memory(&builder).await,
            };
            if let Err(e) = res {
                log::warn!("push of {} failed: {e}", dataset.name());
            }
        }
        Ok(())
    }

    async fn push_ai_summaries(&self, builder: &Builder<'_>) -> Result<()> {
        let pool = &self.inner.pool;
        let watermark = builder.fingerprint(Dataset::AiSummaries).await?;
        let name = self.cloud.push_fingerprint_name(Dataset::AiSummaries);
        if io::read_cursor(pool, &name).await? == watermark {
            return Ok(());
        }
        let content = builder.build(&FileKind::AiSummaries).await?;
        self.upload(FileKind::AiSummaries, content).await?;
        io::write_cursor(pool, &name, &watermark).await?;
        log::info!("push ai_summaries: uploaded");
        Ok(())
    }

    async fn push_chat(&self, builder: &Builder<'_>) -> Result<()> {
        let pool = &self.inner.pool;
        let watermark = builder.fingerprint(Dataset::Chat).await?;
        let name = self.cloud.push_fingerprint_name(Dataset::Chat);
        if io::read_cursor(pool, &name).await? == watermark {
            return Ok(());
        }
        let content = builder.build(&FileKind::Chat).await?;
        self.upload(FileKind::Chat, content).await?;
        io::write_cursor(pool, &name, &watermark).await?;
        log::info!("push chat: uploaded");
        Ok(())
    }

    async fn push_memory(&self, builder: &Builder<'_>) -> Result<()> {
        let pool = &self.inner.pool;
        let watermark = builder.fingerprint(Dataset::Memory).await?;
        let name = self.cloud.push_fingerprint_name(Dataset::Memory);
        let prev = io::read_cursor(pool, &name).await?;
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
            self.upload(kind, content).await?;
        }
        io::write_cursor(pool, &name, &watermark).await?;
        if !days.is_empty() {
            log::info!("push memory: uploaded {} day files", days.len());
        }
        Ok(())
    }

    /// Seals `content` when encryption is enabled and uploads it under this
    /// device's canonical file name for `kind`.
    async fn upload(&self, kind: FileKind, content: Vec<u8>) -> Result<()> {
        let name = FileName {
            device_id: self.inner.self_id.clone(),
            kind,
        }
        .to_file_name();
        let body = seal_if_needed(self.key, &name, content)?;
        self.cloud.upsert_by_name(&name, &body).await?;
        Ok(())
    }
}

/// Deletes legacy cloud files left by older versions once per process startup;
/// failures are logged and retried on the next round.
// TODO(ADR-0003, ADR-0004): remove once active devices have upgraded past the
// releases that stopped publishing these files.
async fn delete_legacy_cloud_files_once(inner: &Arc<Inner>, cloud: &CloudBackend) {
    if inner
        .legacy_cloud_files_checked
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    match delete_legacy_cloud_files(inner, cloud).await {
        Ok(()) => inner
            .legacy_cloud_files_checked
            .store(true, std::sync::atomic::Ordering::SeqCst),
        Err(e) => {
            log::warn!("push: old cloud files not removed, retrying next tick: {e}")
        }
    }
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

/// Uploads this device's plaintext version file when its content differs from
/// the last uploaded fingerprint (ADR-0024). Kept unencrypted so peers without
/// a passphrase can read it; clearing push fingerprints forces a re-upload.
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
