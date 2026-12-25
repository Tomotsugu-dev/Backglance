//! Single-dataset pull flow: [`PullRound::pull_dataset`] filters the round's
//! file list for one dataset, downloads, decrypts, and merges matching files in
//! order, and notifies the backend as each file is handled.

use std::sync::atomic::Ordering;

use super::kinds::Merger;
use super::PullRound;
use crate::error::Result;
use crate::repo::sync::sync_versions;
use crate::storage::DbPool;
use crate::sync::cloud::{FailureKind, FileMeta, RoundProgress};
use crate::sync::engine::encryption::{open_file, OpenResult};
use crate::sync::file_name::{Dataset, FileKind, FileName};

impl PullRound<'_> {
    /// Filters and merges remote files in `files` belonging to `dataset`,
    /// returning the [`FileKind`]s merged this round.
    ///
    /// - Files written by this device are marked handled without merging (so a
    ///   self-tombstone never deletes local data).
    /// - Any non-404 download or merge failure on a version file closes `gate`;
    ///   once closed, data files are skipped without being marked handled so
    ///   later rounds retry them (ADR-0024).
    pub(super) async fn pull_dataset(
        &self,
        dataset: Dataset,
        files: &[FileMeta],
        progress: &mut RoundProgress,
        gate: &mut VersionGate,
    ) -> Result<Vec<FileKind>> {
        let inner = self.inner;
        let cloud = self.cloud;
        let merger = Merger::new(&inner.pool, self.mem, &self.settings.ignore_rules);
        let mut merged: Vec<FileKind> = Vec::new();

        let mut behind_checked = false;
        let mut group_file_failed = false;
        for f in merge_order(files) {
            let Some(name) = name_in_dataset(f, dataset) else {
                continue;
            };
            // This device's own files are never merged: its rows are the originals. Its
            // own tombstone in particular must not be: removing this device while keeping
            // local data uploads one, and applying it would delete that data here.
            if name.device_id == inner.self_id {
                cloud.mark_handled(progress, f).await?;
                continue;
            }
            // Version gate (ADR-0024): check once before the first data file (version files are not
            // gated, and datasets with nothing to merge skip the DB query). Stop if a peer is newer
            // or a version file failed this round; remaining files stay unhandled until this device
            // upgrades or reads the version file next round.
            if name.kind != FileKind::Version && !behind_checked {
                behind_checked = true;
                if gate.is_closed(&inner.pool).await? {
                    break;
                }
            }

            match self.pull_file(&merger, f, &name, gate).await {
                Outcome::Merged => {
                    // If an app-group file failed this round, member rows can be
                    // rejected by foreign-key constraints; leave member files
                    // unhandled so the next round retries them with the groups.
                    if !(group_file_failed && name.kind == FileKind::AppGroupMembers) {
                        cloud.mark_handled(progress, f).await?;
                    }
                    merged.push(name.kind);
                }
                Outcome::Skipped => cloud.mark_handled(progress, f).await?,
                Outcome::Failed => group_file_failed |= name.kind == FileKind::AppGroups,
                Outcome::Throttled => break,
            }
        }
        Ok(merged)
    }

    /// Downloads, opens, and merges a single file, returning its [`Outcome`].
    ///
    /// Records any non-404 version-file download or merge failure on `gate`.
    async fn pull_file(
        &self,
        merger: &Merger<'_>,
        f: &FileMeta,
        name: &FileName,
        gate: &mut VersionGate,
    ) -> Outcome {
        let cloud = self.cloud;
        let downloaded = cloud.download(&f.id).await;
        // Ignore 404s when marking version files unread: a deleted version file
        // will keep returning 404 and would otherwise stall sync indefinitely.
        if downloaded.is_err() && name.kind == FileKind::Version {
            gate.version_file_failed();
        }
        let raw = match downloaded {
            Ok(Some(b)) => b,
            // In encrypted mode, skip 404s (e.g. concurrent clears or stale
            // manifest entries) and advance past them to avoid retrying forever
            // (ADR-0023).
            // TODO: unencrypted 404s are still retried per ADR-0008, which can
            // loop on stale WebDAV manifest entries; update ADR-0008 before
            // relaxing that case.
            Ok(None) if self.key.is_some() => {
                log::debug!("pull: {} vanished (404), skipping", f.name);
                return Outcome::Skipped;
            }
            Ok(None) => {
                log::warn!("download of {} failed: it is gone from the cloud", f.name);
                return Outcome::Failed;
            }
            // Server throttled: stop downloading the rest of this dataset this round.
            Err(e) if cloud.failure_kind(&e) == FailureKind::ServerBusy => {
                log::warn!("download of {} failed, the server is busy: {e}", f.name);
                return Outcome::Throttled;
            }
            Err(e) => {
                log::warn!("download of {} failed: {e}", f.name);
                return Outcome::Failed;
            }
        };

        let body = match open_file(self.key, &f.name, raw) {
            OpenResult::Ready(plain) => plain,
            OpenResult::Unreadable => {
                log::warn!("pull: skipped unreadable ciphertext {}", f.name);
                self.inner
                    .unreadable_ciphertext
                    .store(true, Ordering::Relaxed);
                return Outcome::Skipped;
            }
        };

        if let Err(e) = merger.merge(name, &body).await {
            log::warn!("merge of {} failed: {e}", f.name);
            if name.kind == FileKind::Version {
                gate.version_file_failed();
            }
            return Outcome::Failed;
        }
        Outcome::Merged
    }
}

/// Outcome of pulling a single file, determining whether it is marked handled
/// and whether pulling continues for the rest of the dataset.
enum Outcome {
    /// Merged successfully; mark as handled.
    Merged,
    /// Does not need merging or retrying; mark as handled.
    Skipped,
    /// Failed this round; leave unhandled to retry next round and continue with
    /// subsequent files.
    Failed,
    /// Server rate-limited; leave unhandled and stop pulling further files in
    /// this dataset for this round.
    Throttled,
}

/// Per-round version gate shared across datasets (ADR-0024).
///
/// When closed, data-file merges are blocked so this device will not merge
/// files written by a newer client version.
#[derive(Default)]
pub(super) struct VersionGate {
    versions_unread: bool,
}

impl VersionGate {
    /// Marks that a peer's version file failed to download or merge this round,
    /// closing the gate so data merges fail closed until the next round.
    fn version_file_failed(&mut self) {
        self.versions_unread = true;
    }

    /// Returns `true` when the gate is closed and data-file merges must stop:
    /// either a peer's version file failed this round, or a known peer has a
    /// higher sync version than this device.
    async fn is_closed(&self, pool: &DbPool) -> Result<bool> {
        Ok(self.versions_unread || sync_versions::update_required(pool).await?.is_some())
    }
}

/// Reorders `files` by merge dependency: [`FileKind::AppGroups`] files come
/// first, with all other files preserving their original relative order.
///
/// `app_group_members.group_id` has a foreign-key constraint: merging members
/// before their groups would reject those rows, and marking the member file
/// handled would lose them permanently.
fn merge_order(files: &[FileMeta]) -> Vec<&FileMeta> {
    let is_group_file = |f: &FileMeta| {
        FileName::parse(&f.name).is_some_and(|name| name.kind == FileKind::AppGroups)
    };
    let (mut ordered, others): (Vec<_>, Vec<_>) = files.iter().partition(|f| is_group_file(f));
    ordered.extend(others);
    ordered
}

/// Parses `f`'s file name and verifies it belongs to `dataset`; returns `None`
/// for other datasets or unrecognized file names (e.g. from newer versions).
fn name_in_dataset(f: &FileMeta, dataset: Dataset) -> Option<FileName> {
    FileName::parse(&f.name).filter(|name| name.kind.dataset() == dataset)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(name: &str, modified_time: &str) -> FileMeta {
        FileMeta {
            id: format!("id-{name}"),
            name: name.into(),
            modified_time: modified_time.into(),
            push_count: None,
            size: None,
        }
    }

    /// 应用组文件排最前；应用组之间、其余文件之间都保持列表里的顺序。
    /// 认不出的文件名排在其余文件里，不排到前面。
    #[test]
    fn merge_order_puts_app_groups_first() {
        let files = [
            meta("device.b.app_group_members.json", "2026-12-14T10:01:00Z"),
            meta(
                "device.b.activities.2026-12-13.ndjson",
                "2026-12-14T10:02:00Z",
            ),
            meta("device.b.app_groups.json", "2026-12-14T10:03:00Z"),
            meta("readme.txt", "2026-12-14T10:04:00Z"),
            meta("device.c.app_groups.json", "2026-12-14T10:05:00Z"),
        ];
        let names: Vec<&str> = merge_order(&files)
            .into_iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "device.b.app_groups.json",
                "device.c.app_groups.json",
                "device.b.app_group_members.json",
                "device.b.activities.2026-12-13.ndjson",
                "readme.txt",
            ]
        );
    }

    /// 只认自己数据集的文件：别的数据集的、认不出文件名的（多半是新版本加的种类）都不要。
    #[test]
    fn name_in_dataset_returns_only_files_of_the_dataset() {
        let time = "2026-12-14T10:01:00Z";
        let day_file = meta("device.b.activities.2026-12-13.ndjson", time);
        assert_eq!(
            name_in_dataset(&day_file, Dataset::Core),
            Some(FileName {
                device_id: "b".into(),
                kind: FileKind::Activities("2026-12-13".parse().unwrap()),
            })
        );
        for name in ["device.b.chat.json", "device.b.notes.json"] {
            assert_eq!(name_in_dataset(&meta(name, time), Dataset::Core), None);
        }
    }
}
