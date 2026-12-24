//! Implements [`WebDavClient::list`]: lists peers' sync files not yet merged on this device and
//! maintains per-peer, per-dataset pull bookmarks (ADR-0009 §4).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::dav::RootFile;
use super::layout::path_to_flat_name;
use super::manifest::{manifest_to_device_id, Manifest};
use super::{WebDavClient, TIME_PRECISION};
use crate::error::{Error, Result};
use crate::repo::sync::sync_cursor;
use crate::sync::cloud::{rewind_cursor, FileMeta};
use crate::sync::file_name::{Dataset, FileName};

impl WebDavClient {
    /// Returns the peers' files this device has not merged yet, each with the time
    /// its manifest was last modified on the server.
    ///
    /// Also updates the bookmarks: when a dataset has nothing left to merge from a
    /// manifest, its bookmark records that manifest, and the next round does not
    /// download it for that dataset (ADR-0009 §4).
    pub(crate) async fn list(&self, streams: &[(Dataset, &str)]) -> Result<Vec<FileMeta>> {
        let Some(root_files) = self.dav.list_root().await? else {
            // A new account: nobody has pushed, so there is nothing to pull.
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for RootFile { path, modified } in root_files {
            let Some(device_id) = manifest_to_device_id(&path) else {
                continue;
            };
            if device_id == self.self_id {
                continue;
            }
            let Some(manifest_time) = modified else {
                log::warn!("webdav: manifest of {device_id} has no modified time, skipped");
                continue;
            };

            // The running datasets that have not recorded this version yet.
            let mut bookmarks = self.read_bookmarks(device_id).await?;
            let behind: Vec<(Dataset, &str)> = streams
                .iter()
                .copied()
                .filter(|(dataset, _)| {
                    bookmarks
                        .get(dataset.name())
                        .is_none_or(|b| b.manifest_time != manifest_time)
                })
                .collect();
            if behind.is_empty() {
                continue;
            }
            // An incomplete listing must not advance the streams' cursors.
            let Some(bytes) = self.dav.read(&path).await? else {
                return Err(Error::Other(format!(
                    "webdav: manifest of {device_id} is gone"
                )));
            };
            let manifest = match Manifest::parse(&bytes) {
                Ok(m) => m,
                Err(e) => {
                    log::warn!("webdav: manifest of {device_id} skipped: {e}");
                    continue;
                }
            };

            // All files of one version are reported at `manifest_time`, and the
            // engine stores a dataset's local cursor rewound one second (#56), so
            // once a dataset merged this version its local cursor reads
            // `merged_cursor`. A dataset there or past it gets a bookmark and no
            // files; one short of it gets the files above its bookmark's count.
            let merged_cursor = rewind_cursor(&manifest_time, TIME_PRECISION)?;
            // Dataset → the count its bookmark holds; files above it get merged.
            let mut need_merge: HashMap<Dataset, u64> = HashMap::new();
            let mut bookmark_changed = false;
            for (dataset, local_cursor) in &behind {
                let has_files = manifest.files.keys().any(|file| {
                    path_to_flat_name(&format!("{device_id}/{file}"))
                        .and_then(|name| FileName::parse(&name))
                        .is_some_and(|name| name.kind.dataset() == *dataset)
                });
                // An empty dataset has nothing to merge from this manifest.
                if !has_files || *local_cursor >= merged_cursor.as_str() {
                    bookmarks.insert(
                        dataset.name().to_string(),
                        Bookmark {
                            processed: manifest.latest_push_count(),
                            manifest_time: manifest_time.clone(),
                        },
                    );
                    bookmark_changed = true;
                } else {
                    let processed = bookmarks.get(dataset.name()).map_or(0, |b| b.processed);
                    need_merge.insert(*dataset, processed);
                }
            }
            if bookmark_changed {
                self.write_bookmarks(device_id, &bookmarks).await?;
            }

            for (file, push_count) in &manifest.files {
                let file_path = format!("{device_id}/{file}");
                let Some(name) = path_to_flat_name(&file_path) else {
                    log::debug!("webdav: {file_path} is not a sync file, skipped");
                    continue;
                };
                let Some(dataset) = FileName::parse(&name).map(|f| f.kind.dataset()) else {
                    log::debug!("webdav: {name} is not a file this version knows, skipped");
                    continue;
                };
                let Some(processed) = need_merge.get(&dataset) else {
                    continue;
                };
                if push_count <= processed {
                    continue;
                }
                out.push(FileMeta {
                    id: file_path,
                    name,
                    modified_time: manifest_time.clone(),
                    size: None,
                });
            }
        }
        out.sort_by(|a, b| a.modified_time.cmp(&b.modified_time));
        Ok(out)
    }
}

// ─────────────── Bookmarks ───────────────

/// How far one dataset got with one peer's manifest file: `processed` is the
/// push count it merged up to, `manifest_time` the server time of the manifest
/// version that was recorded at. That version is not fetched again for it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Bookmark {
    processed: u64,
    manifest_time: String,
}

impl WebDavClient {
    /// One row per peer holds its bookmarks as JSON, keyed by dataset name
    /// (e.g., `core`). A dataset with no bookmark has not synced with that peer
    /// yet.
    fn bookmarks_name(&self, device_id: &str) -> String {
        format!("{}peer.{device_id}", self.name_prefix)
    }

    async fn read_bookmarks(&self, device_id: &str) -> Result<BTreeMap<String, Bookmark>> {
        match sync_cursor::read(&self.pool, &self.bookmarks_name(device_id)).await? {
            Some(json) => serde_json::from_str(&json).map_err(|e| Error::SyncParse {
                kind: "webdav bookmarks",
                source: e,
            }),
            None => Ok(BTreeMap::new()),
        }
    }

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
