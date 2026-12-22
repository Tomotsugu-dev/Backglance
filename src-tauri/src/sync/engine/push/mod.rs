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
use super::Inner;
use crate::error::Result;
use crate::memory::MemoryDb;
use crate::repo::settings::Settings;
use crate::repo::sync::{sync_cursor, sync_versions};
use crate::sync::cloud::CloudBackend;
use crate::sync::file_name::{Dataset, FileKind, FileName};
use crate::sync::payload::VersionPayload;
use kinds::Builder;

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
        if sync_cursor::read_or_epoch(pool, &name).await? == watermark {
            return Ok(());
        }
        self.upload(&FileKind::AiSummaries).await?;
        sync_cursor::write(pool, &name, &watermark).await?;
        log::info!("push ai_summaries: uploaded");
        Ok(())
    }

    async fn push_chat(&self, builder: &Builder<'_>) -> Result<()> {
        let pool = &self.inner.pool;
        let watermark = builder.fingerprint(Dataset::Chat).await?;
        let name = self.cloud.push_fingerprint_name(Dataset::Chat);
        if sync_cursor::read_or_epoch(pool, &name).await? == watermark {
            return Ok(());
        }
        self.upload(&FileKind::Chat).await?;
        sync_cursor::write(pool, &name, &watermark).await?;
        log::info!("push chat: uploaded");
        Ok(())
    }

    async fn push_memory(&self, builder: &Builder<'_>) -> Result<()> {
        let pool = &self.inner.pool;
        let watermark = builder.fingerprint(Dataset::Memory).await?;
        let name = self.cloud.push_fingerprint_name(Dataset::Memory);
        let prev = sync_cursor::read_or_epoch(pool, &name).await?;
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
            self.upload(&FileKind::Memory(date)).await?;
        }
        sync_cursor::write(pool, &name, &watermark).await?;
        if !days.is_empty() {
            log::info!("push memory: uploaded {} day files", days.len());
        }
        Ok(())
    }

    /// Builds the whole content of the file `kind` and uploads it.
    async fn upload(&self, kind: &FileKind) -> Result<()> {
        let content = self.build_content(kind).await?;
        self.cloud
            .upsert_by_name(&self.file_name(kind), &content)
            .await?;
        Ok(())
    }

    /// Builds the whole content to upload for the file `kind`, and seals it
    /// when encryption is on.
    async fn build_content(&self, kind: &FileKind) -> Result<Vec<u8>> {
        let plain = Builder::new(&self.inner.pool, self.mem, &self.inner.self_id)
            .build(kind)
            .await?;
        seal_if_needed(self.key, &self.file_name(kind), plain)
    }

    fn file_name(&self, kind: &FileKind) -> String {
        FileName {
            device_id: self.inner.self_id.clone(),
            kind: kind.clone(),
        }
        .to_file_name()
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
    if sync_cursor::read_or_epoch(&inner.pool, &fingerprint).await? == content {
        return Ok(());
    }
    let name = FileName {
        device_id: inner.self_id.clone(),
        kind: FileKind::Version,
    }
    .to_file_name();
    cloud.upsert_by_name(&name, content.as_bytes()).await?;
    sync_cursor::write(&inner.pool, &fingerprint, &content).await?;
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
