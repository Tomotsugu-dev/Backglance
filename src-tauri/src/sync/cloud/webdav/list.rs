//! Implements [`WebDavClient::list`] and [`WebDavClient::mark_handled`]: tracks
//! per-peer, per-file pull bookmarks and lists unhandled remote sync files
//! (ADR-0026).
//!
//! Whether a file has been handled is determined solely by its push sequence
//! number (`push_count`) in the peer's manifest; the manifest's server
//! modification time is used only to detect whether that same peer's manifest
//! changed, skipping the download when unchanged.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::dav::RootFile;
use super::layout::path_to_flat_name;
use super::manifest::{manifest_path, manifest_to_device_id, Manifest};
use super::WebDavClient;
use crate::error::{Error, Result};
use crate::repo::sync::sync_cursor;
use crate::sync::cloud::{FailureKind, FileMeta};
use crate::sync::file_name::{Dataset, FileName};

impl WebDavClient {
    /// Lists unhandled sync files across all peer devices for `datasets`, sorted
    /// by manifest server modification time ascending.
    pub(crate) async fn list(&self, datasets: &[Dataset]) -> Result<Vec<FileMeta>> {
        let mut files = Vec::new();
        for peer in self.peer_manifests().await? {
            files.extend(self.list_peer(&peer, datasets).await?);
        }
        files.sort_by(|a, b| a.modified_time.cmp(&b.modified_time));
        Ok(files)
    }

    /// Records `file`'s push sequence number in its peer and dataset bookmark
    /// and persists immediately so progress survives mid-round exits.
    ///
    /// Ignores entries without a device path prefix, an unrecognized file name,
    /// or a `push_count`.
    pub(crate) async fn mark_handled(&self, file: &FileMeta) -> Result<()> {
        let (Some((device_id, path)), Some(name), Some(push_count)) = (
            file.id.split_once('/'),
            FileName::parse(&file.name),
            file.push_count,
        ) else {
            return Ok(());
        };
        let mut bookmarks = self.read_bookmarks(device_id).await?;
        bookmarks
            .entry(name.kind.dataset().name().to_string())
            .or_default()
            .handled
            .insert(path.to_string(), push_count);
        self.write_bookmarks(device_id, &bookmarks).await
    }

    /// Lists the remote sync root once and returns manifest summaries for peer devices (device ID
    /// and server modification time only; contents are not downloaded).
    ///
    /// Returns an empty list if the sync root does not exist yet (new account). Skips non-manifest
    /// files, this device's own manifest, and entries without a server modification time.
    async fn peer_manifests(&self) -> Result<Vec<PeerManifest>> {
        let Some(root_files) = self.dav.list_root().await? else {
            // New account: no device has pushed yet.
            return Ok(Vec::new());
        };
        let mut peers = Vec::new();
        for RootFile { path, modified } in root_files {
            let Some(device_id) = manifest_to_device_id(&path) else {
                continue;
            };
            if device_id == self.self_id {
                continue;
            }
            let Some(modified_time) = modified else {
                log::warn!("webdav: manifest of {device_id} has no modified time, skipped");
                continue;
            };
            peers.push(PeerManifest {
                device_id: device_id.to_string(),
                modified_time,
            });
        }
        Ok(peers)
    }

    /// Lists unhandled files for a single `peer` in `datasets` and compacts or
    /// advances its bookmarks against the current manifest.
    ///
    /// Returns immediately without downloading the manifest if every requested
    /// dataset's bookmark already records `peer.modified_time`. Otherwise
    /// downloads the manifest, filters out handled files, and advances the
    /// contiguous watermark `processed` (recording `manifest_time` once no
    /// unhandled files remain so future rounds skip the download).
    async fn list_peer(&self, peer: &PeerManifest, datasets: &[Dataset]) -> Result<Vec<FileMeta>> {
        let mut bookmarks = self.read_bookmarks(&peer.device_id).await?;
        let behind = datasets_behind(datasets, &bookmarks, &peer.modified_time);
        if behind.is_empty() {
            return Ok(Vec::new());
        }
        let Some(manifest) = self.download_manifest(peer).await? else {
            return Ok(Vec::new());
        };

        let before = bookmarks.clone();
        let mut files = sync_files(peer, &manifest);
        files.retain(|f| behind.contains(&f.dataset));
        for dataset in behind {
            let bookmark = bookmarks.entry(dataset.name().to_string()).or_default();
            // Peer push counts increase monotonically; a bookmark ahead of the
            // manifest means the peer's manifest was deleted and restarted from
            // 1, so reset the bookmark and pull everything again.
            if bookmark.is_ahead_of(&manifest) {
                *bookmark = Bookmark::default();
            }
            files.retain(|f| f.dataset != dataset || !bookmark.has_handled(f));
            let unhandled = files.iter().filter(|f| f.dataset == dataset);
            match unhandled.map(|f| f.push_count).min() {
                Some(oldest) => bookmark.move_processed_before(oldest),
                None => *bookmark = Bookmark::finished(&manifest, &peer.modified_time),
            }
        }
        if bookmarks != before {
            self.write_bookmarks(&peer.device_id, &bookmarks).await?;
        }
        Ok(files.into_iter().map(|f| f.meta).collect())
    }

    /// Downloads and parses `peer`'s manifest.
    ///
    /// Logs a warning and returns `Ok(None)` on 404, transient errors, or parse
    /// failures so only this peer is skipped and retried next round. Non-transient
    /// errors (e.g. invalid credentials or rate limiting) return `Err` to abort
    /// the round because other peers would fail the same way.
    async fn download_manifest(&self, peer: &PeerManifest) -> Result<Option<Manifest>> {
        let device_id = &peer.device_id;
        let bytes = match self.dav.read(&manifest_path(device_id)).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                log::warn!("webdav: manifest of {device_id} is gone, skipped");
                return Ok(None);
            }
            Err(e) if self.failure_kind(&e) == FailureKind::Transient => {
                log::warn!("webdav: manifest of {device_id} skipped: {e}");
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        match Manifest::parse(&bytes) {
            Ok(manifest) => Ok(Some(manifest)),
            Err(e) => {
                log::warn!("webdav: manifest of {device_id} skipped: {e}");
                Ok(None)
            }
        }
    }
}

/// Summary of a peer's manifest discovered while listing the sync root (body not yet downloaded).
struct PeerManifest {
    device_id: String,
    /// Server-reported modification time, used to detect a new manifest version.
    modified_time: String,
}

/// A single peer sync file parsed from a manifest.
struct PeerFile {
    dataset: Dataset,
    /// Relative path recorded in the manifest (without device ID prefix, e.g. `categories.json`).
    path: String,
    /// Monotonically increasing peer push sequence number when this file was last uploaded.
    push_count: u64,
    meta: FileMeta,
}

/// Filters `datasets` to those whose bookmark has not recorded `manifest_time` yet.
///
/// Keeps datasets with no bookmark (first sync) or whose bookmarked time differs from
/// `manifest_time`; equality is checked rather than ordering because `manifest_time` serves only
/// as a version token and any change on the server requires re-checking.
fn datasets_behind(
    datasets: &[Dataset],
    bookmarks: &BTreeMap<String, Bookmark>,
    manifest_time: &str,
) -> Vec<Dataset> {
    datasets
        .iter()
        .copied()
        .filter(|dataset| {
            bookmarks
                .get(dataset.name())
                .is_none_or(|b| b.manifest_time != manifest_time)
        })
        .collect()
}

/// Converts paths in `manifest` into [`PeerFile`] entries, skipping non-sync files and file types
/// unknown to this version.
fn sync_files(peer: &PeerManifest, manifest: &Manifest) -> Vec<PeerFile> {
    let mut files = Vec::new();
    for (file, push_count) in &manifest.files {
        let file_path = format!("{}/{file}", peer.device_id);
        let Some(name) = path_to_flat_name(&file_path) else {
            log::debug!("webdav: {file_path} is not a sync file, skipped");
            continue;
        };
        let Some(dataset) = FileName::parse(&name).map(|f| f.kind.dataset()) else {
            log::debug!("webdav: {name} is not a file this version knows, skipped");
            continue;
        };
        files.push(PeerFile {
            dataset,
            path: file.clone(),
            push_count: *push_count,
            meta: FileMeta {
                id: file_path,
                name,
                modified_time: peer.modified_time.clone(),
                push_count: Some(*push_count),
                size: None,
            },
        });
    }
    files
}

// ─────────────── Bookmarks ───────────────

/// Pull bookmark for one dataset on a single peer device.
///
/// Versions 0.14.3 and earlier read the same row, so `processed` and
/// `manifest_time` must continue to be written in a compatible format.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Bookmark {
    /// Highest contiguously handled push sequence number (inclusive: every file
    /// with `push_count <= processed` is handled).
    processed: u64,
    /// Server modification time of the last manifest version fully handled for
    /// this dataset, or empty if none has been completed yet. While unchanged,
    /// subsequent rounds skip downloading the manifest.
    manifest_time: String,
    /// Individually handled files above `processed`: `relative path -> handled push_count`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    handled: BTreeMap<String, u64>,
}

impl Bookmark {
    /// Builds a bookmark marking all of `manifest` as handled: advances
    /// `processed` to the latest push count, clears per-file entries, and
    /// records `manifest_time`.
    fn finished(manifest: &Manifest, manifest_time: &str) -> Self {
        Self {
            processed: manifest.latest_push_count(),
            manifest_time: manifest_time.to_string(),
            handled: BTreeMap::new(),
        }
    }

    /// Returns `true` if `file`'s current version is already covered by either
    /// `processed` or its per-file `handled` entry. Re-uploading a file bumps
    /// its `push_count` and makes it unhandled again.
    fn has_handled(&self, file: &PeerFile) -> bool {
        let handled = self.handled.get(&file.path).copied().unwrap_or(0);
        file.push_count <= self.processed.max(handled)
    }

    /// Returns `true` if this bookmark's highest recorded push count exceeds
    /// `manifest`'s latest push count (indicating the peer rebuilt its manifest).
    fn is_ahead_of(&self, manifest: &Manifest) -> bool {
        let handled = self.handled.values().copied().max().unwrap_or(0);
        self.processed.max(handled) > manifest.latest_push_count()
    }

    /// Advances the contiguous watermark `processed` to `oldest_unhandled - 1`
    /// and prunes per-file `handled` entries now covered by `processed`.
    fn move_processed_before(&mut self, oldest_unhandled: u64) {
        let processed = self.processed.max(oldest_unhandled - 1);
        self.processed = processed;
        self.handled.retain(|_, push_count| *push_count > processed);
    }
}

impl WebDavClient {
    /// Returns the `sync_cursor` key holding `device_id`'s bookmarks (`{prefix}peer.{device_id}`).
    fn bookmarks_name(&self, device_id: &str) -> String {
        format!("{}peer.{device_id}", self.name_prefix)
    }

    /// Reads `device_id`'s bookmark map (keyed by dataset name, stored as JSON in `sync_cursor`);
    /// returns an empty map if none exists yet.
    async fn read_bookmarks(&self, device_id: &str) -> Result<BTreeMap<String, Bookmark>> {
        match sync_cursor::read(&self.pool, &self.bookmarks_name(device_id)).await? {
            Some(json) => serde_json::from_str(&json).map_err(|e| Error::SyncParse {
                kind: "webdav bookmarks",
                source: e,
            }),
            None => Ok(BTreeMap::new()),
        }
    }

    /// Serializes `device_id`'s bookmark map as JSON into `sync_cursor` and
    /// deletes legacy `pull.*` time cursors from 0.14.3 and earlier in the same
    /// transaction (so downgrading does not let stale cursors skip unhandled files).
    async fn write_bookmarks(
        &self,
        device_id: &str,
        bookmarks: &BTreeMap<String, Bookmark>,
    ) -> Result<()> {
        sync_cursor::write_and_delete_prefix(
            &self.pool,
            &self.bookmarks_name(device_id),
            &serde_json::to_string(bookmarks)?,
            &format!("{}pull.", self.name_prefix),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::sync::cloud::webdav::tests::{client, list_core, mark_all, seed_manifest};
    use crate::sync::cloud::webdav::{Call, FakeDav};

    fn manifest(files: &[(&str, u64)]) -> Manifest {
        let mut manifest = Manifest::new();
        for (path, push_count) in files {
            manifest.files.insert(path.to_string(), *push_count);
        }
        manifest
    }

    fn bookmark(processed: u64, handled: &[(&str, u64)]) -> Bookmark {
        Bookmark {
            processed,
            manifest_time: String::new(),
            handled: handled.iter().map(|(p, n)| (p.to_string(), *n)).collect(),
        }
    }

    /// 处理过没有，看推送次数：在 `processed` 以内，或者 `handled` 里记过这一次。
    /// 处理过的是旧内容，不算。
    #[test]
    fn a_file_is_handled_only_up_to_its_recorded_push() {
        let bookmark = bookmark(3, &[("icons.json", 5)]);
        for (path, push_count, expected) in [
            ("categories.json", 3, true),
            ("categories.json", 4, false),
            ("icons.json", 5, true),
            ("icons.json", 6, false),
        ] {
            let peer = PeerManifest {
                device_id: "abc".into(),
                modified_time: String::new(),
            };
            let files = sync_files(&peer, &manifest(&[(path, push_count)]));
            assert_eq!(
                bookmark.has_handled(&files[0]),
                expected,
                "{path} {push_count}"
            );
        }
    }

    /// 更早的推送都处理完了，就收进 `processed`，`handled` 里只留后面的。
    #[test]
    fn moving_processed_keeps_only_the_files_handled_after_it() {
        let mut mark = bookmark(0, &[("a.json", 1), ("b.json", 2), ("c.json", 4)]);
        mark.move_processed_before(3);
        assert_eq!(mark, bookmark(2, &[("c.json", 4)]));

        // `processed` 不往回走
        mark.move_processed_before(1);
        assert_eq!(mark.processed, 2);
    }

    /// 清单里最大的次数比书签里的小，书签才算超前；一样大时不算。
    #[test]
    fn a_bookmark_is_ahead_only_of_a_manifest_with_a_lower_push_count() {
        for (mark, latest, ahead) in [
            (bookmark(5, &[]), 4, true),
            (bookmark(0, &[("a.json", 5)]), 4, true),
            (bookmark(5, &[]), 5, false),
            (bookmark(0, &[("a.json", 5)]), 5, false),
        ] {
            let manifest = manifest(&[("a.json", latest)]);
            assert_eq!(mark.is_ahead_of(&manifest), ahead, "{mark:?}");
        }
    }

    /// 一台对端一行，里面按数据集各一个书签，写进去读出来一样；没有记录时是空的。
    #[tokio::test]
    async fn bookmarks_roundtrip_in_sync_cursor() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        assert!(client.read_bookmarks("abc").await.unwrap().is_empty());
        let mut marks = BTreeMap::new();
        marks.insert(
            Dataset::Core.name().to_string(),
            Bookmark {
                processed: 4,
                manifest_time: "2026-05-15T10:00:03Z".into(),
                handled: BTreeMap::from([("categories.json".to_string(), 5)]),
            },
        );
        client.write_bookmarks("abc", &marks).await.unwrap();
        assert_eq!(client.read_bookmarks("abc").await.unwrap(), marks);
    }

    /// 书签的名字带这台服务器的前缀。
    #[tokio::test]
    async fn bookmarks_name_starts_with_the_host() {
        let client = WebDavClient::connect(
            "https://dav.jianguoyun.com/dav/",
            fresh_test_pool().await,
            "me".into(),
        )
        .unwrap();
        assert_eq!(
            client.bookmarks_name("abc"),
            "webdav.dav.jianguoyun.com.peer.abc"
        );
    }

    /// 云上什么都没有：一轮就一个 PROPFIND，报空。
    #[tokio::test]
    async fn empty_root_costs_one_request() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        assert!(list_core(&client).await.is_empty());
        assert_eq!(dav.calls().await, vec![Call::Propfind("".into())]);
    }

    /// 第一轮：对端的 manifest 文件没见过 → GET 它，报出全部文件，时间都是 manifest 文件的
    /// 服务器时间。自己的 manifest 文件不碰。
    #[tokio::test]
    async fn first_round_reports_every_file_of_a_new_peer() {
        let dav = Arc::new(FakeDav::new());
        let t = seed_manifest(
            &dav,
            "abc",
            &[
                ("categories.json", 1),
                ("activities/2026/2026-09-20.ndjson", 2),
            ],
        )
        .await;
        seed_manifest(&dav, "me", &[("categories.json", 9)]).await;
        let client = client(&dav).await;

        let files = list_core(&client).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "device.abc.activities.2026-09-20.ndjson",
                "device.abc.categories.json"
            ]
        );
        assert!(files.iter().all(|f| f.modified_time == t));
        assert_eq!(files[0].id, "abc/activities/2026/2026-09-20.ndjson");
        assert_eq!(
            dav.calls().await,
            vec![
                Call::Propfind("".into()),
                Call::Get("manifest.abc.json".into())
            ]
        );
    }

    /// 没标记处理完的文件每轮都报；标记以后不再报，书签记到这一版，之后空转只剩一个 PROPFIND。
    #[tokio::test]
    async fn a_file_is_reported_until_it_is_marked_handled() {
        let dav = Arc::new(FakeDav::new());
        let t = seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        let client = client(&dav).await;
        assert_eq!(list_core(&client).await.len(), 1);

        let files = list_core(&client).await;
        assert_eq!(files.len(), 1);
        mark_all(&client, &files).await;
        assert_eq!(
            client.read_bookmarks("abc").await.unwrap()[Dataset::Core.name()],
            bookmark(0, &[("categories.json", 1)])
        );

        assert!(list_core(&client).await.is_empty());
        assert_eq!(
            client.read_bookmarks("abc").await.unwrap()[Dataset::Core.name()],
            Bookmark {
                processed: 1,
                manifest_time: t.clone(),
                handled: BTreeMap::new(),
            }
        );

        // 之后每轮只有一个 PROPFIND
        let before = dav.calls().await.len();
        assert!(list_core(&client).await.is_empty());
        let calls = dav.calls().await;
        assert_eq!(&calls[before..], &[Call::Propfind("".into())]);
    }

    /// 没在跑的数据集，书签不动。核心跑过这一版之后 AI 才开：只报 AI 的文件，
    /// 核心的不再报；AI 也跑过之后，空转只剩一个 PROPFIND。
    #[tokio::test]
    async fn a_dataset_that_was_off_gets_its_files_when_it_runs() {
        let dav = Arc::new(FakeDav::new());
        let t = seed_manifest(
            &dav,
            "abc",
            &[("categories.json", 1), ("ai_summaries.json", 1)],
        )
        .await;
        let client = client(&dav).await;
        let ai = Dataset::AiSummaries;

        // 只有核心在跑：只报核心的文件
        let files = list_core(&client).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.abc.categories.json"]);
        mark_all(&client, &files).await;
        assert!(list_core(&client).await.is_empty());

        // AI 开了：只报 AI 的文件
        let both = [Dataset::Core, ai];
        let files = client.list(&both).await.unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.abc.ai_summaries.json"]);
        assert_eq!(files[0].modified_time, t);
        mark_all(&client, &files).await;

        // AI 也跑过后：一个 GET 都不发
        assert!(client.list(&both).await.unwrap().is_empty());
        let before = dav.calls().await.len();
        assert!(client.list(&both).await.unwrap().is_empty());
        assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
    }

    /// 对端又 push 了：只报 push 次数比本机记的大的文件。
    #[tokio::test]
    async fn a_later_push_reports_only_the_changed_files() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(
            &dav,
            "abc",
            &[
                ("categories.json", 1),
                ("activities/2026/2026-09-20.ndjson", 2),
            ],
        )
        .await;
        let client = client(&dav).await;
        mark_all(&client, &list_core(&client).await).await;

        let t2 = seed_manifest(
            &dav,
            "abc",
            &[
                ("categories.json", 3),
                ("activities/2026/2026-09-20.ndjson", 2),
            ],
        )
        .await;
        let files = list_core(&client).await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "device.abc.categories.json");
        assert_eq!(files[0].modified_time, t2);
        assert_eq!(
            client.read_bookmarks("abc").await.unwrap()[Dataset::Core.name()],
            bookmark(2, &[]),
            "前两次推送收进 processed"
        );
    }

    /// manifest 文件坏了：跳过这台设备、别的照常，不整轮失败。
    #[tokio::test]
    async fn a_broken_manifest_skips_that_peer_only() {
        let dav = Arc::new(FakeDav::new());
        dav.seed_file("manifest.bad.json", b"<html>").await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        let client = client(&dav).await;
        let files = list_core(&client).await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "device.good.categories.json");
    }

    /// 列根目录出错（不是 404）要报错，不能当成「没有文件」：那样同步坏了也看不出来。
    #[tokio::test]
    async fn a_failed_listing_is_an_error_not_an_empty_account() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        let client = client(&dav).await;

        dav.fail_propfinds(Some(500)).await;
        assert!(matches!(
            client.list(&[Dataset::Core]).await,
            Err(Error::WebDavHttp { status: 500, .. })
        ));

        dav.fail_propfinds(None).await;
        assert_eq!(list_core(&client).await.len(), 1);
    }

    /// 列出来的 manifest 文件，去下载时已经没有了：只跳过这台设备，下一轮再来。
    /// 每台设备各记各的书签，所以不会漏掉它的改动。
    #[tokio::test]
    async fn a_manifest_gone_after_the_listing_skips_that_peer_only() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        let client = client(&dav).await;

        dav.fail_gets_under(Some(("manifest.abc.json", 404))).await;
        let files = list_core(&client).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.good.categories.json"]);

        dav.fail_gets_under(None).await;
        assert_eq!(list_core(&client).await.len(), 2);
    }

    /// 服务器没给修改时间的 manifest 文件：跳过这台设备，连 GET 都不发；别的设备照常。
    #[tokio::test]
    async fn a_manifest_without_a_modified_time_skips_that_peer_only() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        dav.drop_modified_time_of("manifest.abc.json").await;
        let client = client(&dav).await;

        let files = list_core(&client).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.good.categories.json"]);
        assert_eq!(
            dav.calls().await,
            vec![
                Call::Propfind("".into()),
                Call::Get("manifest.good.json".into())
            ]
        );
    }

    /// manifest 里有这个版本不认识的文件（对端的 app 更新，或者不是同步文件）：只跳过它，
    /// 认识的照常报；书签也照常推进，不会每轮重新 GET。
    #[tokio::test]
    async fn files_this_version_does_not_know_are_skipped() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(
            &dav,
            "abc",
            &[
                ("a_future_kind.json", 3),
                ("categories.json", 1),
                ("notes/readme.txt", 2),
            ],
        )
        .await;
        let client = client(&dav).await;

        let files = list_core(&client).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.abc.categories.json"]);

        mark_all(&client, &files).await;
        assert!(list_core(&client).await.is_empty());
        let before = dav.calls().await.len();
        assert!(list_core(&client).await.is_empty());
        assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
    }

    /// 几台设备的文件按时间从早到晚报，不按服务器列出来的顺序。
    #[tokio::test]
    async fn files_of_several_peers_come_oldest_first() {
        let dav = Arc::new(FakeDav::new());
        let older = seed_manifest(&dav, "zzz", &[("categories.json", 1)]).await;
        let newer = seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        assert!(older < newer);
        let client = client(&dav).await;

        let files = list_core(&client).await;
        let listed: Vec<(&str, &str)> = files
            .iter()
            .map(|f| (f.name.as_str(), f.modified_time.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("device.zzz.categories.json", older.as_str()),
                ("device.abc.categories.json", newer.as_str()),
            ]
        );
    }

    /// 列根目录遇到 404 当空的（ADR-0007 错误表：列目录 404 是空目录），不让整轮失败。
    #[tokio::test]
    async fn list_on_a_new_account_is_empty() {
        let dav = Arc::new(FakeDav::without_root());
        let client = client(&dav).await;
        assert!(list_core(&client).await.is_empty());
    }
}
