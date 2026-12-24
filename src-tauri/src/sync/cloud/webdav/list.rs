//! Implements [`WebDavClient::list`]: lists peers' sync files not yet merged on this device and
//! maintains per-peer, per-dataset pull bookmarks (ADR-0009 §4).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::dav::RootFile;
use super::layout::path_to_flat_name;
use super::manifest::{manifest_path, manifest_to_device_id, Manifest};
use super::{WebDavClient, TIME_PRECISION};
use crate::error::{Error, Result};
use crate::repo::sync::sync_cursor;
use crate::sync::cloud::{rewind_cursor, FileMeta};
use crate::sync::file_name::{Dataset, FileName};

impl WebDavClient {
    /// Lists unmerged files from all peer devices, sorted by each manifest's server modification
    /// time in ascending order.
    ///
    /// Also advances bookmarks: once a dataset has nothing left to merge from a manifest, that
    /// version is recorded in its bookmark so the next round skips downloading it for that dataset
    /// (ADR-0009 §4).
    pub(crate) async fn list(&self, streams: &[(Dataset, &str)]) -> Result<Vec<FileMeta>> {
        let mut unmerged = Vec::new();
        for peer in self.peer_manifests().await? {
            unmerged.extend(self.list_peer(&peer, streams).await?);
        }
        unmerged.sort_by(|a, b| a.modified_time.cmp(&b.modified_time));
        Ok(unmerged)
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

    /// Lists unmerged files for a single `peer` and advances its local bookmarks when eligible.
    ///
    /// - If every dataset's bookmark already records `peer.modified_time`, returns an empty list
    ///   without downloading the manifest.
    /// - Otherwise downloads the manifest and checks each lagging dataset: if it has no files in
    ///   this manifest or the engine's local cursor has caught up to this version, advances its
    ///   bookmark and returns no files; otherwise returns files with `push_count` above the
    ///   bookmark's `processed` count, leaving the bookmark to advance on the next round once the
    ///   engine merges them and moves its cursor.
    async fn list_peer(
        &self,
        peer: &PeerManifest,
        streams: &[(Dataset, &str)],
    ) -> Result<Vec<FileMeta>> {
        let mut bookmarks = self.read_bookmarks(&peer.device_id).await?;
        let behind = datasets_behind(streams, &bookmarks, &peer.modified_time);
        if behind.is_empty() {
            return Ok(Vec::new());
        }
        let Some(manifest) = self.download_manifest(peer).await? else {
            return Ok(Vec::new());
        };
        let files = sync_files(peer, &manifest);

        // Every file in this manifest carries the manifest's server modification time, and the
        // engine rewinds a dataset's saved local cursor by 1 second (#56), so once this version
        // has been merged the local cursor reaches at least `merged_cursor`.
        let merged_cursor = rewind_cursor(&peer.modified_time, TIME_PRECISION)?;
        // Dataset to merge -> last bookmarked push count; only newer files are returned.
        let mut need_merge: HashMap<Dataset, u64> = HashMap::new();
        let mut bookmark_changed = false;
        for (dataset, local_cursor) in behind {
            let has_files = files.iter().any(|f| f.dataset == dataset);
            // Dataset has no files in this manifest, or the local cursor confirms this version was
            // already merged: advance the bookmark directly.
            if !has_files || local_cursor >= merged_cursor.as_str() {
                bookmarks.insert(
                    dataset.name().to_string(),
                    Bookmark {
                        processed: manifest.latest_push_count(),
                        manifest_time: peer.modified_time.clone(),
                    },
                );
                bookmark_changed = true;
            } else {
                let processed = bookmarks.get(dataset.name()).map_or(0, |b| b.processed);
                need_merge.insert(dataset, processed);
            }
        }
        if bookmark_changed {
            self.write_bookmarks(&peer.device_id, &bookmarks).await?;
        }

        Ok(files
            .into_iter()
            .filter(|f| {
                need_merge
                    .get(&f.dataset)
                    .is_some_and(|processed| f.push_count > *processed)
            })
            .map(|f| f.meta)
            .collect())
    }

    /// Downloads and parses a peer device's manifest.
    ///
    /// - Disappeared after directory listing (`read` returns `None`): returns `Err` to abort this
    ///   round so an incomplete listing cannot advance the engine's cursors.
    /// - Parse failure: logs a warning and returns `Ok(None)` to skip only this peer.
    async fn download_manifest(&self, peer: &PeerManifest) -> Result<Option<Manifest>> {
        let device_id = &peer.device_id;
        let Some(bytes) = self.dav.read(&manifest_path(device_id)).await? else {
            return Err(Error::Other(format!(
                "webdav: manifest of {device_id} is gone"
            )));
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
    /// Monotonically increasing peer push sequence number when this file was last uploaded.
    push_count: u64,
    meta: FileMeta,
}

/// Filters `streams` (`(dataset, engine local cursor)`) to those whose bookmark has not recorded
/// `manifest_time` yet.
///
/// Keeps datasets with no bookmark (first sync) or whose bookmarked time differs from
/// `manifest_time`; equality is checked rather than ordering because `manifest_time` serves only
/// as a version token and any change on the server requires re-checking.
fn datasets_behind<'a>(
    streams: &[(Dataset, &'a str)],
    bookmarks: &BTreeMap<String, Bookmark>,
    manifest_time: &str,
) -> Vec<(Dataset, &'a str)> {
    streams
        .iter()
        .copied()
        .filter(|(dataset, _)| {
            bookmarks
                .get(dataset.name())
                .is_none_or(|b| b.manifest_time != manifest_time)
        })
        .collect()
}

/// Converts paths in `manifest` into [`PeerFile`] entries, skipping non-sync files and file types
/// unknown to this version.
///
/// Sets every entry's `FileMeta.modified_time` to `peer.modified_time` (the manifest's server
/// modification time) so `list_peer` can later check completion against `merged_cursor`.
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
            push_count: *push_count,
            meta: FileMeta {
                id: file_path,
                name,
                modified_time: peer.modified_time.clone(),
                size: None,
            },
        });
    }
    files
}

// ─────────────── Bookmarks ───────────────

/// Pull bookmark for one dataset on a single peer device.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Bookmark {
    /// Highest peer push sequence number already merged.
    processed: u64,
    /// Manifest server modification time when this bookmark was recorded; while unchanged on the
    /// server, subsequent rounds skip downloading this manifest for the dataset.
    manifest_time: String,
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

    /// Serializes `device_id`'s bookmark map as JSON and writes it to `sync_cursor`.
    async fn write_bookmarks(
        &self,
        device_id: &str,
        bookmarks: &BTreeMap<String, Bookmark>,
    ) -> Result<()> {
        sync_cursor::write(
            &self.pool,
            &self.bookmarks_name(device_id),
            &serde_json::to_string(bookmarks)?,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::sync::cloud::webdav::tests::{client, list_core, seed_manifest, EPOCH};
    use crate::sync::cloud::webdav::{Call, FakeDav};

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
        assert!(list_core(&client, EPOCH).await.is_empty());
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

        let files = list_core(&client, EPOCH).await;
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

    /// 引擎的游标过了 manifest 文件时间减一秒 → 推进本机记录、这轮不报；之后空转只剩一个 PROPFIND。
    /// 游标没过（有文件合并失败）→ 下轮重新 GET、重报。
    #[tokio::test]
    async fn advances_only_when_the_engine_got_past_the_manifest() {
        let dav = Arc::new(FakeDav::new());
        let t = seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        let client = client(&dav).await;
        assert_eq!(list_core(&client, EPOCH).await.len(), 1);

        // 合并失败：游标还在 EPOCH → 重报
        assert_eq!(list_core(&client, EPOCH).await.len(), 1);

        // 合并成功：游标 = t 退一秒 → 推进，不报
        let cursor = rewind_cursor(&t, TIME_PRECISION).unwrap();
        assert!(list_core(&client, &cursor).await.is_empty());
        assert_eq!(
            client.read_bookmarks("abc").await.unwrap()[Dataset::Core.name()],
            Bookmark {
                processed: 1,
                manifest_time: t.clone()
            }
        );

        // 之后每轮只有一个 PROPFIND
        let before = dav.calls().await.len();
        assert!(list_core(&client, &cursor).await.is_empty());
        let calls = dav.calls().await;
        assert_eq!(&calls[before..], &[Call::Propfind("".into())]);
    }

    /// 没在跑的数据集，书签不动。核心跑过这一版之后 AI 才开：AI 的游标还在 EPOCH，
    /// 只报 AI 的文件，核心的不再报；AI 也跑过之后，空转只剩一个 PROPFIND。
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
        let names: Vec<String> = list_core(&client, EPOCH)
            .await
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, vec!["device.abc.categories.json"]);
        let cursor = rewind_cursor(&t, TIME_PRECISION).unwrap();
        assert!(list_core(&client, &cursor).await.is_empty());

        // AI 开了：只报 AI 的文件
        let files = client
            .list(&[(Dataset::Core, &cursor), (ai, EPOCH)])
            .await
            .unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.abc.ai_summaries.json"]);
        assert_eq!(files[0].modified_time, t);

        // AI 也推进后：一个 GET 都不发
        client
            .list(&[(Dataset::Core, &cursor), (ai, &cursor)])
            .await
            .unwrap();
        let before = dav.calls().await.len();
        assert!(client
            .list(&[(Dataset::Core, &cursor), (ai, &cursor)])
            .await
            .unwrap()
            .is_empty());
        assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
    }

    /// 对端又 push 了：只报 push 次数比本机记的大的文件。
    #[tokio::test]
    async fn a_later_push_reports_only_the_changed_files() {
        let dav = Arc::new(FakeDav::new());
        let t1 = seed_manifest(
            &dav,
            "abc",
            &[
                ("categories.json", 1),
                ("activities/2026/2026-09-20.ndjson", 2),
            ],
        )
        .await;
        let client = client(&dav).await;
        list_core(&client, EPOCH).await;
        let cursor = rewind_cursor(&t1, TIME_PRECISION).unwrap();
        list_core(&client, &cursor).await; // 推进到 2

        let t2 = seed_manifest(
            &dav,
            "abc",
            &[
                ("categories.json", 3),
                ("activities/2026/2026-09-20.ndjson", 2),
            ],
        )
        .await;
        let files = list_core(&client, &cursor).await;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "device.abc.categories.json");
        assert_eq!(files[0].modified_time, t2);
    }

    /// manifest 文件坏了：跳过这台设备、别的照常，不整轮失败。
    #[tokio::test]
    async fn a_broken_manifest_skips_that_peer_only() {
        let dav = Arc::new(FakeDav::new());
        dav.seed_file("manifest.bad.json", b"<html>").await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        let client = client(&dav).await;
        let files = list_core(&client, EPOCH).await;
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
            client.list(&[(Dataset::Core, EPOCH)]).await,
            Err(Error::WebDavHttp { status: 500, .. })
        ));

        dav.fail_propfinds(None).await;
        assert_eq!(list_core(&client, EPOCH).await.len(), 1);
    }

    /// 列出来的 manifest 文件，去下载时已经没有了：整轮报错，下一轮再来。只跳过它的话，
    /// 别的设备的文件会把进度推到它前面，它的改动就再也读不到了。
    #[tokio::test]
    async fn a_manifest_gone_after_the_listing_is_an_error() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        let client = client(&dav).await;

        dav.fail_gets_under(Some(("manifest.abc.json", 404))).await;
        assert!(client.list(&[(Dataset::Core, EPOCH)]).await.is_err());

        dav.fail_gets_under(None).await;
        assert_eq!(list_core(&client, EPOCH).await.len(), 2);
    }

    /// 服务器没给修改时间的 manifest 文件：跳过这台设备，连 GET 都不发；别的设备照常。
    #[tokio::test]
    async fn a_manifest_without_a_modified_time_skips_that_peer_only() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        seed_manifest(&dav, "good", &[("categories.json", 1)]).await;
        dav.drop_modified_time_of("manifest.abc.json").await;
        let client = client(&dav).await;

        let files = list_core(&client, EPOCH).await;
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
        let t = seed_manifest(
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

        let files = list_core(&client, EPOCH).await;
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["device.abc.categories.json"]);

        let cursor = rewind_cursor(&t, TIME_PRECISION).unwrap();
        assert!(list_core(&client, &cursor).await.is_empty());
        let before = dav.calls().await.len();
        assert!(list_core(&client, &cursor).await.is_empty());
        assert_eq!(&dav.calls().await[before..], &[Call::Propfind("".into())]);
    }

    /// 几台设备的文件按时间从早到晚报，不按服务器列出来的顺序：引擎的游标靠这个顺序，
    /// 停在第一个没合并的文件之前。
    #[tokio::test]
    async fn files_of_several_peers_come_oldest_first() {
        let dav = Arc::new(FakeDav::new());
        let older = seed_manifest(&dav, "zzz", &[("categories.json", 1)]).await;
        let newer = seed_manifest(&dav, "abc", &[("categories.json", 1)]).await;
        assert!(older < newer);
        let client = client(&dav).await;

        let files = list_core(&client, EPOCH).await;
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
        assert!(list_core(&client, EPOCH).await.is_empty());
    }
}
