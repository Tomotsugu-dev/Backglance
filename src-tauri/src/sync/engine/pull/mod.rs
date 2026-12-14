//! Pulls remote sync files written by other devices and merges them into the
//! local databases.
//!
//! Each round lists cloud files once, processes enabled datasets in order
//! (version dataset first; ADR-0024), advances per-dataset cursors, and purges
//! newly-private data. Per-file-kind merges live under `kinds/` behind
//! [`Merger`](kinds::Merger).
//!
//! # Invariants
//!
//! Every per-kind `merge` must be idempotent: a dataset's cursor stops strictly
//! before the first failed or unhandled file, so files merged after it are
//! merged again on the next round.

mod dataset;
mod kinds;

use std::path::Path;
use std::sync::Arc;

use super::encryption::SyncKey;
use super::io;
use super::Inner;
use crate::error::Result;
use crate::memory::MemoryDb;
use crate::repo::purge::{purge, PurgeReport, PurgeTarget};
use crate::repo::settings::Settings;
use crate::sync::cloud::{CloudBackend, FileMeta};
use crate::sync::file_name::{Dataset, FileKind};

/// Shared context for all datasets in a single pull round, constructed by
/// [`Self::run`] after loading settings and listing remote files.
pub(super) struct PullRound<'a> {
    inner: &'a Arc<Inner>,
    cloud: &'a CloudBackend,
    key: Option<&'a SyncKey>,
    mem: Option<&'a MemoryDb>,
    settings: Settings,
    files: Vec<FileMeta>,
}

impl<'a> PullRound<'a> {
    /// Runs one pull round: lists remote files once for all enabled datasets,
    /// merges each dataset in order (version dataset first; ADR-0024), advances
    /// cursors, and purges newly-private data if classification rules changed.
    ///
    /// Returns `Ok(())` immediately if `inner.self_id` is empty (uninitialized).
    ///
    /// # Preconditions
    ///
    /// - Caller holds `Inner::flush_gate` (non-reentrant; keeps `cloud` and `key`
    ///   fixed for the round).
    /// - Credentials are ready via [`CloudBackend::ensure_credential`], and `key`
    ///   comes from this round's encryption preparation.
    pub(super) async fn run(
        inner: &'a Arc<Inner>,
        cloud: &'a CloudBackend,
        key: Option<&'a SyncKey>,
    ) -> Result<()> {
        if inner.self_id.is_empty() {
            log::debug!("sync pull skipped: self_id is empty (device not initialized)");
            return Ok(());
        }
        // Read optional-dataset switches and ignore rules; fall back to defaults
        // (all optional datasets off) if settings cannot be loaded.
        let settings = crate::repo::settings::load(&inner.pool)
            .await
            .unwrap_or_default();
        // Snapshot the memory database handle once; if it closes mid-round, a second
        // lookup could disagree with the datasets enabled here.
        let mem = inner.mem.get();
        let mut streams: Vec<(Dataset, String)> = Vec::new();
        for dataset in super::enabled_datasets(&settings, mem.is_some()) {
            let name = cloud.pull_cursor_name(dataset);
            streams.push((dataset, io::read_cursor(&inner.pool, &name).await?));
        }

        // List cloud files once for all enabled datasets; each dataset then filters
        // for files newer than its own cursor.
        let cursors: Vec<(Dataset, &str)> = streams
            .iter()
            .map(|(dataset, cursor)| (*dataset, cursor.as_str()))
            .collect();
        let files = cloud.list(&cursors).await?;
        if files.is_empty() {
            return Ok(());
        }
        let round = PullRound {
            inner,
            cloud,
            key,
            mem,
            settings,
            files,
        };

        let mut merged: Vec<FileKind> = Vec::new();
        // The version dataset runs first; if any peer's version file fails to load,
        // subsequent datasets observe `versions_unread` and stop merging (ADR-0024).
        let mut versions_unread = false;
        for (dataset, cursor) in &streams {
            merged.extend(
                round
                    .pull_dataset(*dataset, cursor, &mut versions_unread)
                    .await?,
            );
        }
        if !merged.is_empty() {
            log::info!("sync pull done, merged {} remote files", merged.len());
        }
        let should_purge_private = merged.iter().any(|kind| {
            matches!(
                kind,
                FileKind::AppGroups | FileKind::AppGroupMembers | FileKind::SiteRules
            )
        });
        if should_purge_private {
            round.purge_private().await?;
        }
        Ok(())
    }

    /// Purges local data newly classified under the `private` category after
    /// merging app groups or website rules.
    async fn purge_private(&self) -> Result<()> {
        let inner = self.inner;
        // Propagate settings errors instead of falling back to defaults: an empty
        // default screenshot path would target the wrong directory.
        let root = crate::repo::settings::load(&inner.pool)
            .await?
            .screenshot_path;
        let target = PurgeTarget::Private;
        let mem = inner.mem.settled().await;
        let report = purge(&inner.pool, mem, Path::new(&root), &inner.self_id, &target).await?;
        if report != PurgeReport::default() {
            log::info!(
                "sync pull: deleted {} private activity rows, {} screenshots and {} screen-memory sessions",
                report.activities,
                report.screenshots,
                report.memory_sessions
            );
        }
        Ok(())
    }
}
