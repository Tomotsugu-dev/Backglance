//! Pulls remote sync files written by other devices and merges them into the
//! local databases.
//!
//! Each round lists cloud files once, processes enabled datasets in order
//! (version dataset first; ADR-0024), advances per-dataset cursors, and purges
//! newly-private data. Per-file-kind merges live under `kinds/` behind [`Merger`].
//!
//! # Invariants
//!
//! Every per-kind `merge` must be idempotent: a dataset's cursor stops strictly
//! before the first failed or unhandled file, so files merged after it are
//! merged again on the next round.

mod kinds;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::encryption::{open_file, OpenResult, SyncKey};
use super::io;
use super::Inner;
use crate::capture::ignore::IgnoreRule;
use crate::error::Result;
use crate::memory::MemoryDb;
use crate::repo::purge::{purge, PurgeReport, PurgeTarget};
use crate::repo::sync_versions;
use crate::sync::cloud::{rewind_cursor, CloudBackend, FailureKind};
use crate::sync::file_name::{Dataset, FileKind, FileName};
use kinds::Merger;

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
pub(super) async fn pull_locked(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
) -> Result<()> {
    let self_id = inner.self_id.as_str();
    if self_id.is_empty() {
        log::debug!("sync pull skipped: self_id is empty (device not initialized)");
        return Ok(());
    }
    // Read optional-dataset switches and ignore rules; fall back to defaults
    // (all optional datasets off) if settings cannot be loaded.
    let cfg = crate::repo::settings::load(&inner.pool)
        .await
        .unwrap_or_default();
    // Snapshot the memory database handle once; if it closes mid-round, a second
    // lookup could disagree with the datasets enabled here.
    let mem = inner.mem.get();
    let mut streams: Vec<(Dataset, String)> = Vec::new();
    for dataset in super::enabled_datasets(&cfg, mem.is_some()) {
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

    let mut merged: Vec<FileKind> = Vec::new();
    // The version dataset runs first; if any peer's version file fails to load,
    // subsequent datasets observe `versions_unread` and stop merging (ADR-0024).
    let mut versions_unread = false;
    for (dataset, cursor) in &streams {
        merged.extend(
            pull_stream(
                inner,
                cloud,
                key,
                mem,
                *dataset,
                cursor,
                &files,
                self_id,
                &cfg.ignore_rules,
                &mut versions_unread,
            )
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
        purge_private(inner, self_id).await?;
    }
    Ok(())
}

/// Purges local data newly classified under the `private` category after
/// merging app groups or website rules.
async fn purge_private(inner: &Arc<Inner>, self_id: &str) -> Result<()> {
    // Propagate settings errors instead of falling back to defaults: an empty
    // default screenshot path would target the wrong directory.
    let root = crate::repo::settings::load(&inner.pool)
        .await?
        .screenshot_path;
    let target = PurgeTarget::Private;
    let mem = inner.mem.settled().await;
    let report = purge(&inner.pool, mem, Path::new(&root), self_id, &target).await?;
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

/// Pulls one dataset from the shared `files` listing: merges remote files
/// belonging to `dataset` that are newer than `cursor`, advances its cursor,
/// and returns the merged [`FileKind`]s.
///
/// Sets `versions_unread` if a peer's version file fails to download (other
/// than 404) or merge; when set, data files are skipped so the cursor stops
/// before them (ADR-0024).
#[allow(clippy::too_many_arguments)]
async fn pull_stream(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    key: Option<&SyncKey>,
    mem: Option<&MemoryDb>,
    dataset: Dataset,
    cursor: &str,
    files: &[crate::sync::cloud::FileMeta],
    self_id: &str,
    ignore_rules: &[IgnoreRule],
    versions_unread: &mut bool,
) -> Result<Vec<FileKind>> {
    let merger = Merger::new(&inner.pool, mem, ignore_rules);
    let mut merged: Vec<FileKind> = Vec::new();
    // Parallel to `files`: `true` once merged or safely skipped for this dataset.
    let mut handled = vec![false; files.len()];

    // Group files go first: `app_group_members.group_id` is a foreign key, so a
    // member merged before its group is rejected, and the cursor then moves past
    // the file for good. Indices are sorted rather than `files` itself because
    // `handled[i]` must stay in the list order the cursor is computed from.
    let order: Vec<usize> = {
        let rank = |name: &str| -> u8 {
            match FileName::parse(name) {
                Some(FileName {
                    kind: FileKind::AppGroups,
                    ..
                }) => 0,
                _ => 1,
            }
        };
        let mut idx: Vec<usize> = (0..files.len()).collect();
        idx.sort_by_key(|&i| rank(&files[i].name));
        idx
    };
    let mut behind_checked = false;
    for &i in &order {
        let f = &files[i];
        let Some(name) = FileName::parse(&f.name) else {
            // Unknown file name (likely from a newer version): skip and let the cursor pass.
            handled[i] = true;
            continue;
        };
        // Belongs to another dataset or already merged in an earlier round.
        if name.kind.dataset() != dataset || f.modified_time.as_str() <= cursor {
            handled[i] = true;
            continue;
        }
        // This device's own files are never merged: its rows are the originals. Its
        // own tombstone in particular must not be: removing this device while keeping
        // local data uploads one, and applying it would delete that data here.
        if name.device_id == self_id {
            handled[i] = true;
            continue;
        }
        // Version gate (ADR-0024): check once before the first data file (version files are not
        // gated, and datasets with nothing to merge skip the DB query). Stop if a peer is newer
        // or a version file failed this round; remaining files stay unhandled so the cursor
        // stops before them until this device upgrades or reads the version file next round.
        if name.kind != FileKind::Version && !behind_checked {
            behind_checked = true;
            if *versions_unread || sync_versions::update_required(&inner.pool).await?.is_some() {
                break;
            }
        }

        let downloaded = cloud.download(&f.id).await;
        // Ignore 404s when marking version files unread: a deleted version file
        // will keep returning 404 and would otherwise stall sync indefinitely.
        if let Err(e) = &downloaded {
            if name.kind == FileKind::Version && !cloud.is_not_found(e) {
                *versions_unread = true;
            }
        }
        let raw = match downloaded {
            Ok(b) => b,
            // In encrypted mode, skip 404s (e.g. concurrent clears or stale
            // manifest entries) and advance past them to avoid retrying forever
            // (ADR-0023).
            // TODO: unencrypted 404s are still retried per ADR-0008, which can
            // loop on stale WebDAV manifest entries; update ADR-0008 before
            // relaxing that case.
            Err(e) if key.is_some() && cloud.is_not_found(&e) => {
                log::debug!("pull: {} vanished (404), skipping", f.name);
                handled[i] = true;
                continue;
            }
            // The server asks us to slow down: download nothing more this round,
            // and the cursor stops here.
            Err(e) if cloud.failure_kind(&e) == FailureKind::ServerBusy => {
                log::warn!("download of {} failed, the server is busy: {e}", f.name);
                break;
            }
            Err(e) => {
                log::warn!("download of {} failed: {e}", f.name);
                continue;
            }
        };

        let body = match open_file(key, &f.name, raw) {
            OpenResult::Ready(plain) => plain,
            OpenResult::Unreadable => {
                log::warn!("pull: skipped unreadable ciphertext {}", f.name);
                inner.unreadable_ciphertext.store(true, Ordering::Relaxed);
                handled[i] = true;
                continue;
            }
        };

        if let Err(e) = merger.merge(&name, &body).await {
            log::warn!("merge of {} failed: {e}", f.name);
            if name.kind == FileKind::Version {
                *versions_unread = true;
            }
            continue;
        }
        handled[i] = true;
        merged.push(name.kind);
    }

    // The next list asks for files modified after the cursor, so it may only move
    // past handled files, and only to a time strictly before the first unhandled
    // one: a failed file sharing that time would never be listed again.
    let first_unhandled_time = files
        .iter()
        .zip(handled.iter())
        .find(|(_, ok)| !**ok)
        .map(|(f, _)| f.modified_time.clone());
    let cursor_advance = files
        .iter()
        .zip(handled.iter())
        .take_while(|(_, ok)| **ok)
        .map(|(f, _)| f.modified_time.clone())
        .filter(|t| match &first_unhandled_time {
            Some(fu) => t.as_str() < fu.as_str(),
            None => true,
        })
        .last();
    if let Some(t) = cursor_advance {
        let t = rewind_cursor(&t, cloud.time_precision())?;
        // Never move this dataset's cursor backward when another dataset is behind.
        if t.as_str() > cursor {
            let name = cloud.pull_cursor_name(dataset);
            io::write_cursor(&inner.pool, &name, &t).await?;
        }
    }
    Ok(merged)
}
