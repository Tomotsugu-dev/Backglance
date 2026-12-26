//! 上传、删除本机的文件，并在一轮推送结束时把这些改动写进本机的 manifest。

use std::collections::BTreeSet;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::layout::{flat_name_to_path, temporary_upload_path};
use super::manifest::{manifest_path, Manifest};
use super::{UploadMethod, WebDavClient, TIME_PRECISION};
use crate::error::{Error, Result};
use crate::repo::sync::{outbox, sync_cursor};
use crate::storage::SqliteResultExt;
use crate::sync::cloud::clear_all_push_fingerprints;

impl WebDavClient {
    /// Uploads one sync file to this device's own directory and adds it to this
    /// round's changes, which [`Self::end_push_round`] writes into the manifest.
    /// `name` is the engine's flat file name (shape defined in
    /// [`flat_name_to_path`]); a name that does not match is an error.
    /// Returns the path relative to the sync root.
    pub(crate) async fn upsert_by_name(&self, name: &str, content: &[u8]) -> Result<String> {
        let Some(path) = flat_name_to_path(name) else {
            return Err(Error::InvalidInputDyn(format!(
                "not a sync file name: {name}"
            )));
        };
        self.upload(&path, content).await?;
        if let Some(device_relative_path) = self.path_to_device_relative_path(&path) {
            let mut pending = self.load_pending().await?;
            pending.removed.remove(device_relative_path);
            pending.uploaded.insert(device_relative_path.to_string());
            self.store_pending(&pending).await?;
        }
        Ok(path)
    }

    pub(crate) async fn delete(&self, file_id: &str) -> Result<()> {
        self.dav.delete_file(file_id).await?;
        if let Some(device_relative_path) = self.path_to_device_relative_path(file_id) {
            let mut pending = self.load_pending().await?;
            pending.uploaded.remove(device_relative_path);
            pending.removed.insert(device_relative_path.to_string());
            self.store_pending(&pending).await?;
        }
        Ok(())
    }

    /// 删除指定设备在 WebDAV 上的数据目录，保留根目录下的 `manifest.*.json`（ADR-0023）。
    pub(crate) async fn delete_device_files(&self, device_id: &str) -> Result<u64> {
        self.dav.delete_dir(device_id).await?;
        if device_id == self.self_id {
            self.clear_pending().await?;
        }
        Ok(1)
    }

    /// WebDAV cannot do it yet: this device's own files cannot be listed, so the
    /// command would delete nothing and still report success; deleting another
    /// device's files means changing its manifest, which only that device may write
    /// (ADR-0008).
    pub(crate) async fn remove_device(
        &self,
        _device_id: &str,
        _tombstone_name: &str,
        _tombstone_body: &[u8],
    ) -> Result<u64> {
        Err(Error::Other(
            "Clearing cloud data is not supported on WebDAV yet".into(),
        ))
    }

    /// Applies [`PendingChanges`] to this device's manifest (read via
    /// [`Self::read_own_manifest`]) and uploads the result to the sync root.
    /// Returns immediately without sending a request if there are no pending
    /// changes.
    ///
    /// This round's push count is `max(cloud manifest's latest push count, local
    /// push_count) + 1`, keeping push counts monotonic even if the manifest was
    /// deleted or restored from an older backup. Uploaded files receive this
    /// push count; deleted files are removed from the manifest.
    ///
    /// If the cloud manifest is missing while a local `push_count` is already
    /// recorded, the manifest was deleted externally, so all local files are
    /// re-queued for upload before the new manifest is written (ADR-0027).
    ///
    /// Pending changes are cleared only after the manifest upload succeeds; on
    /// failure, the next round retries with the same pending changes.
    pub(crate) async fn end_push_round(&self) -> Result<()> {
        let pending = self.load_pending().await?;
        if pending.is_empty() {
            return Ok(());
        }
        let cloud_manifest = self.read_own_manifest().await?;
        let last_push_count = self.load_push_count().await?;
        if cloud_manifest.is_none() && last_push_count > 0 {
            // Must run before uploading the new manifest: once a manifest exists
            // in the cloud again, a mid-round exit would hide that it was deleted.
            log::info!("webdav: own manifest is gone, uploading every file again");
            self.requeue_every_file().await?;
        }

        let mut manifest = cloud_manifest.unwrap_or_else(Manifest::new);
        let push_count = manifest.latest_push_count().max(last_push_count) + 1;
        for file in &pending.uploaded {
            manifest.files.insert(file.clone(), push_count);
        }
        for file in &pending.removed {
            manifest.files.remove(file);
        }
        let bytes = manifest.to_bytes()?;

        // Ensure that at least one second has passed since
        // the last manifest upload. (Ensures server time difference for consecutive uploads.)
        let mut last_attempt = self.last_manifest_attempt.lock().await;
        if let Some(at) = *last_attempt {
            if at.elapsed() < TIME_PRECISION {
                tokio::time::sleep(TIME_PRECISION - at.elapsed()).await;
            }
        }
        // Persist before uploading so the local count is never lower than the
        // cloud manifest if the upload succeeds but the response is lost.
        self.store_push_count(push_count).await?;
        let uploaded = self.upload(&manifest_path(&self.self_id), &bytes).await;
        *last_attempt = Some(Instant::now());
        uploaded?;

        self.clear_pending().await
    }

    /// Atomically re-enqueues all outbox files and clears push fingerprints
    /// (AI summaries, chat, screen memory, and version) so every local file is
    /// uploaded again.
    async fn requeue_every_file(&self) -> Result<()> {
        let self_id = self.self_id.clone();
        self.pool
            .0
            .call(move |conn| {
                let tx = conn.transaction().db()?;
                outbox::requeue_every_file(&tx, &self_id).db()?;
                clear_all_push_fingerprints(&tx).db()?;
                tx.commit().db()?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Reads this device's manifest fresh from the cloud without caching it
    /// locally.
    ///
    /// Returns `Ok(None)` only when the server reports the file is missing; read
    /// failures must remain errors rather than `None`, otherwise the caller would
    /// treat the manifest as deleted and re-upload every file.
    ///
    /// With [`UploadMethod::TempThenMove`], a missing file falls back to the
    /// `.tmp-` copy: some servers delete the target of a `MOVE` before moving, and
    /// a failure in between leaves only that copy, which is the newest version.
    async fn read_own_manifest(&self) -> Result<Option<Manifest>> {
        let path = manifest_path(&self.self_id);
        let mut content = self.dav.read(&path).await?;
        if content.is_none() && self.upload_method == UploadMethod::TempThenMove {
            content = self.dav.read(&temporary_upload_path(&path)).await?;
        }
        content.map(|bytes| Manifest::parse(&bytes)).transpose()
    }

    /// Uploads a file to the WebDAV server by its [`UploadMethod`], so that
    /// other devices read either the old content or the new, never half of it.
    async fn upload(&self, path: &str, content: &[u8]) -> Result<()> {
        match self.upload_method {
            UploadMethod::DirectPut => self.dav.write(path, content).await,
            UploadMethod::TempThenMove => {
                let temporary = temporary_upload_path(path);
                self.dav.write(&temporary, content).await?;
                self.dav.rename(&temporary, path).await
            }
        }
    }

    /// Root-relative path → device-relative path, which is the key in the
    /// manifest: `<own device id>/categories.json` gives `categories.json`.
    /// Returns `None` for anything outside this device's directory (another
    /// device's file, the manifest itself).
    fn path_to_device_relative_path<'a>(&self, path: &'a str) -> Option<&'a str> {
        path.strip_prefix(&format!("{}/", self.self_id))
            .filter(|rest| !rest.is_empty())
    }
}

// ─────────────── Pending changes ───────────────

/// This device's own files uploaded or deleted and not yet written into the
/// manifest file. Every change goes straight to the `pending`
/// row of `sync_cursor`, so closing the app loses nothing;
/// [`WebDavClient::end_push_round`] clears it once the manifest file is written.
/// Paths are relative to the device directory, like the manifest file's keys.
#[derive(Default, Serialize, Deserialize)]
struct PendingChanges {
    uploaded: BTreeSet<String>,
    removed: BTreeSet<String>,
}

impl PendingChanges {
    fn is_empty(&self) -> bool {
        self.uploaded.is_empty() && self.removed.is_empty()
    }
}

impl WebDavClient {
    fn pending_changes_name(&self) -> String {
        format!("{}pending", self.name_prefix)
    }

    async fn load_pending(&self) -> Result<PendingChanges> {
        match sync_cursor::read(&self.pool, &self.pending_changes_name()).await? {
            Some(json) => serde_json::from_str(&json).map_err(|e| Error::SyncParse {
                kind: "webdav pending changes",
                source: e,
            }),
            None => Ok(PendingChanges::default()),
        }
    }

    async fn store_pending(&self, pending: &PendingChanges) -> Result<()> {
        sync_cursor::write(
            &self.pool,
            &self.pending_changes_name(),
            &serde_json::to_string(pending)?,
        )
        .await
    }

    async fn clear_pending(&self) -> Result<()> {
        sync_cursor::delete(&self.pool, &self.pending_changes_name()).await
    }
}

// ─────────────── Push count ───────────────

impl WebDavClient {
    fn push_count_name(&self) -> String {
        format!("{}push_count", self.name_prefix)
    }

    /// Loads the push count used for this device's last manifest, or `0` if none
    /// has been recorded yet.
    async fn load_push_count(&self) -> Result<u64> {
        match sync_cursor::read(&self.pool, &self.push_count_name()).await? {
            Some(json) => serde_json::from_str(&json).map_err(|e| Error::SyncParse {
                kind: "webdav push count",
                source: e,
            }),
            None => Ok(0),
        }
    }

    async fn store_push_count(&self, push_count: u64) -> Result<()> {
        sync_cursor::write(&self.pool, &self.push_count_name(), &push_count.to_string()).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::storage::DbPool;
    use crate::sync::cloud::webdav::dav::{failure_kind, Dav};
    use crate::sync::cloud::webdav::tests::{client, cloud_manifest, seed_manifest};
    use crate::sync::cloud::webdav::{Call, FakeDav};
    use crate::sync::cloud::FailureKind;

    /// 待登记改动的名字带这台服务器的前缀。
    #[tokio::test]
    async fn pending_name_starts_with_the_host() {
        let client = WebDavClient::connect(
            "https://dav.jianguoyun.com/dav/",
            fresh_test_pool().await,
            "me".into(),
        )
        .unwrap();
        assert_eq!(
            client.pending_changes_name(),
            "webdav.dav.jianguoyun.com.pending"
        );
    }

    /// 第一次上传：PUT 撞 409 → 从根目录起逐级 MKCOL（根目录已有，405 跳过）→ 再 PUT → MOVE；
    /// 临时文件不留。
    /// 同目录第二次上传：只有 PUT + MOVE。
    #[tokio::test]
    async fn upsert_creates_missing_directories_then_moves_into_place() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        let day = "me/activities/2026/2026-09-20.ndjson";
        let temp = "me/activities/2026/.tmp-2026-09-20.ndjson";

        let id = client
            .upsert_by_name("device.me.activities.2026-09-20.ndjson", b"rows")
            .await
            .unwrap();
        assert_eq!(id, day);
        assert_eq!(
            dav.calls().await,
            vec![
                Call::Put(temp.into()),
                Call::Mkcol("".into()),
                Call::Mkcol("me".into()),
                Call::Mkcol("me/activities".into()),
                Call::Mkcol("me/activities/2026".into()),
                Call::Put(temp.into()),
                Call::Move(temp.into(), day.into()),
            ]
        );
        assert_eq!(dav.file(day).await.as_deref(), Some(&b"rows"[..]));
        assert!(dav.file(temp).await.is_none());

        let before = dav.calls().await.len();
        client
            .upsert_by_name("device.me.activities.2026-09-21.ndjson", b"more")
            .await
            .unwrap();
        let calls = dav.calls().await;
        assert_eq!(
            &calls[before..],
            &[
                Call::Put("me/activities/2026/.tmp-2026-09-21.ndjson".into()),
                Call::Move(
                    "me/activities/2026/.tmp-2026-09-21.ndjson".into(),
                    "me/activities/2026/2026-09-21.ndjson".into()
                ),
            ]
        );
    }

    /// 不是同步文件名的直接拒绝，不打服务器。
    #[tokio::test]
    async fn upsert_rejects_names_the_engine_never_writes() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        assert!(client.upsert_by_name("readme.txt", b"x").await.is_err());
        assert!(dav.calls().await.is_empty());
    }

    /// 一轮 push 的最后一步上传 manifest 文件：本轮上传的文件记成新的 push 次数，别的不动；
    /// 没动过的一轮不上传。
    #[tokio::test]
    async fn end_push_round_writes_the_manifest_with_push_counts() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client
            .upsert_by_name("device.me.activities.2026-09-20.ndjson", b"rows")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(
            m.files,
            [
                ("categories.json".to_string(), 1),
                ("activities/2026/2026-09-20.ndjson".to_string(), 1),
            ]
            .into_iter()
            .collect()
        );
        // manifest 文件自己也走 .tmp- + MOVE
        assert!(dav.calls().await.contains(&Call::Move(
            ".tmp-manifest.me.json".into(),
            "manifest.me.json".into()
        )));

        client
            .upsert_by_name("device.me.categories.json", b"[1]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["categories.json"], 2);
        assert_eq!(m.files["activities/2026/2026-09-20.ndjson"], 1);

        let before = dav.calls().await.len();
        client.end_push_round().await.unwrap();
        assert_eq!(dav.calls().await.len(), before);
    }

    /// 连着两轮都有改动：第二轮等满一秒才传 manifest 文件。同一秒里的两版服务器时间
    /// 一样，对端会把第二版当成处理过。
    #[tokio::test]
    async fn the_next_manifest_upload_waits_for_a_new_second() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();

        client
            .upsert_by_name("device.me.icons.json", b"[]")
            .await
            .unwrap();
        let started = Instant::now();
        client.end_push_round().await.unwrap();
        // 等的是一秒减去两轮之间已经过去的那几毫秒
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert_eq!(cloud_manifest(&dav, "me").await.files["icons.json"], 2);
    }

    /// 上传之后 app 关了（manifest 文件还没上传）：再起来的客户端从库里读到本轮改动，
    /// manifest 文件照常上传。
    #[tokio::test]
    async fn pending_changes_survive_a_restart() {
        let dav = Arc::new(FakeDav::new());
        let pool = fresh_test_pool().await;
        let before = WebDavClient::with_fake_server(dav.clone(), pool.clone(), "me".into());
        before
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        drop(before);

        let after = WebDavClient::with_fake_server(dav.clone(), pool, "me".into());
        after.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["categories.json"], 1);

        // 写完就清了：再来一轮什么都不发
        let calls = dav.calls().await.len();
        after.end_push_round().await.unwrap();
        assert_eq!(dav.calls().await.len(), calls);
    }

    /// push 次数从云上的 manifest 文件接着数，不从 1 重来；没动过的文件保持原来的次数。
    #[tokio::test]
    async fn push_count_continues_from_the_cloud_manifest() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "me", &[("icons.json", 5)]).await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["icons.json"], 5);
        assert_eq!(m.files["categories.json"], 6);
    }

    /// manifest 文件传上去了、清 pending 之前崩了：下一轮从云上的 6 往上数，没清掉的旧改动
    /// 和新文件都记成 7。已经处理到 6 的对端两个都会取，不会漏。
    #[tokio::test]
    async fn a_crash_before_clearing_pending_loses_nothing() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        // 上一轮的 manifest 文件已经在云上，pending 却没清
        seed_manifest(&dav, "me", &[("categories.json", 6)]).await;

        client
            .upsert_by_name("device.me.icons.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["categories.json"], 7);
        assert_eq!(m.files["icons.json"], 7);
    }

    /// 删掉自己的文件，下一次上传 manifest 文件时它就不在里面了。
    #[tokio::test]
    async fn delete_drops_the_file_from_the_manifest() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client
            .upsert_by_name("device.me.icons.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();

        client.delete("me/icons.json").await.unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files["categories.json"], 1);
        assert!(dav.file("me/icons.json").await.is_none());
    }

    /// 同一轮里先删再传同一个文件：它还在 manifest 文件里，记成新的 push 次数。
    #[tokio::test]
    async fn a_file_uploaded_again_after_a_delete_stays_in_the_manifest() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "me", &[("categories.json", 5)]).await;
        let client = client(&dav).await;
        client.delete("me/categories.json").await.unwrap();
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        assert_eq!(cloud_manifest(&dav, "me").await.files["categories.json"], 6);
    }

    /// manifest 文件没传上去：本轮改动还在库里，app 重启以后的下一轮照样补传。
    #[tokio::test]
    async fn a_failed_manifest_upload_keeps_the_pending_changes() {
        let dav = Arc::new(FakeDav::new());
        let pool = fresh_test_pool().await;
        let before = WebDavClient::with_fake_server(dav.clone(), pool.clone(), "me".into());
        before
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        dav.fail_puts(Some((500, ""))).await;
        assert!(before.end_push_round().await.is_err());
        assert!(dav.file("manifest.me.json").await.is_none());
        drop(before);

        dav.fail_puts(None).await;
        let after = WebDavClient::with_fake_server(dav.clone(), pool, "me".into());
        after.end_push_round().await.unwrap();
        // 没传上去的那次也占一个次数：服务器可能已经写进去了，只是没收到回复
        assert_eq!(cloud_manifest(&dav, "me").await.files["categories.json"], 2);
    }

    // ───── 清单被用户删掉（ADR-0027）─────

    /// 清单被删掉以后，推送次数接着本机记的往下数；以前的文件都不在新清单里，要等重新上传。
    #[tokio::test]
    async fn the_push_count_continues_after_the_manifest_is_deleted() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        for name in ["device.me.categories.json", "device.me.icons.json"] {
            client.upsert_by_name(name, b"[]").await.unwrap();
            client.end_push_round().await.unwrap();
        }
        assert_eq!(cloud_manifest(&dav, "me").await.latest_push_count(), 2);

        dav.delete_manifest_of("me").await;
        client
            .upsert_by_name("device.me.site_rules.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let files = cloud_manifest(&dav, "me").await.files;
        assert_eq!(files.len(), 1);
        assert_eq!(files["site_rules.json"], 3);
    }

    /// 用户从备份里恢复了旧的清单，次数比本机记的小：接着本机记的往下数。
    #[tokio::test]
    async fn the_push_count_never_goes_back_to_an_older_manifest() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        sync_cursor::write(&client.pool, "webdav.fake.push_count", "9")
            .await
            .unwrap();
        seed_manifest(&dav, "me", &[("icons.json", 5)]).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let files = cloud_manifest(&dav, "me").await.files;
        assert_eq!(files["icons.json"], 5);
        assert_eq!(files["categories.json"], 10);
        // 清单还在，就不用全部重传
        assert!(outbox_entities(&client.pool).await.is_empty());
    }

    /// 什么时候全部重新排队：清单被删了才排，第一次上传、平时上传、读清单出错都不排。
    #[tokio::test]
    async fn every_file_is_queued_again_only_after_the_manifest_is_deleted() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        for round in ["第一次上传", "平时上传"] {
            client
                .upsert_by_name("device.me.categories.json", b"[]")
                .await
                .unwrap();
            client.end_push_round().await.unwrap();
            assert!(outbox_entities(&client.pool).await.is_empty(), "{round}");
        }

        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        dav.fail_gets_under(Some(("manifest.me.json", 503))).await;
        assert!(client.end_push_round().await.is_err());
        assert!(outbox_entities(&client.pool).await.is_empty(), "读清单出错");

        dav.fail_gets_under(None).await;
        dav.delete_manifest_of("me").await;
        client.end_push_round().await.unwrap();
        assert!(
            !outbox_entities(&client.pool).await.is_empty(),
            "清单被删了"
        );
    }

    /// 清单被删掉以后，新清单一直写不上去：每一轮都重新排队，但不会越排越多。
    #[tokio::test]
    async fn queueing_again_does_not_pile_up_while_the_manifest_cannot_be_written() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();

        dav.delete_manifest_of("me").await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        dav.fail_puts(Some((503, ""))).await;
        let mut queued = Vec::new();
        for _ in 0..2 {
            assert!(client.end_push_round().await.is_err());
            queued.push(outbox_entities(&client.pool).await);
        }
        assert!(!queued[0].is_empty());
        assert_eq!(queued[0], queued[1]);
    }

    /// outbox 里每一行的 entity，按 id 排。
    async fn outbox_entities(pool: &DbPool) -> Vec<String> {
        let rows = outbox::read_due(pool, 1000, false).await.unwrap();
        rows.into_iter().map(|row| row.entity).collect()
    }

    /// 没成功的那次 manifest 上传也算一次：服务器可能已经写进去了，只是没收到回复，
    /// 所以下一次照样等满一秒。
    #[tokio::test]
    async fn a_failed_manifest_upload_also_starts_the_one_second_wait() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        dav.fail_puts(Some((500, ""))).await;
        assert!(client.end_push_round().await.is_err());

        dav.fail_puts(None).await;
        let started = Instant::now();
        client.end_push_round().await.unwrap();
        // 等的是一秒减去两次之间已经过去的那几毫秒
        assert!(started.elapsed() >= Duration::from_millis(900));
    }

    /// 读自己的 manifest 文件出错（不是 404）：这一轮报错，云上的不动。当成空的会把它
    /// 重写成只剩这一轮的文件。
    #[tokio::test]
    async fn a_failed_read_of_the_own_manifest_does_not_rewrite_it() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "me", &[("icons.json", 5)]).await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();

        dav.fail_gets_under(Some(("manifest.me.json", 500))).await;
        assert!(client.end_push_round().await.is_err());
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files["icons.json"], 5);

        dav.fail_gets_under(None).await;
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["icons.json"], 5);
        assert_eq!(m.files["categories.json"], 6);
    }

    /// 自己的 manifest 文件读到了但看不懂（坏了，或是更新的版本写的）：报错，不覆盖它。
    #[tokio::test]
    async fn an_unreadable_own_manifest_is_not_overwritten() {
        let newer_version = br#"{"version":2,"files":{"icons.json":5}}"#;
        for body in [&b"<html>"[..], &newer_version[..]] {
            let dav = Arc::new(FakeDav::new());
            dav.seed_file("manifest.me.json", body).await;
            let client = client(&dav).await;
            client
                .upsert_by_name("device.me.categories.json", b"[]")
                .await
                .unwrap();
            assert!(client.end_push_round().await.is_err());
            assert_eq!(dav.file("manifest.me.json").await.as_deref(), Some(body));
        }
    }

    /// 自己的 manifest 文件没了，读 `.tmp-` 那份又出错：报错，不从 1 重新数。
    #[tokio::test]
    async fn a_failed_read_of_the_temporary_copy_is_an_error() {
        let dav = Arc::new(FakeDav::new());
        let mut left = Manifest::new();
        left.files.insert("icons.json".into(), 5);
        dav.seed_file(".tmp-manifest.me.json", &left.to_bytes().unwrap())
            .await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();

        dav.fail_gets_under(Some((".tmp-manifest.me.json", 500)))
            .await;
        assert!(client.end_push_round().await.is_err());
        assert!(dav.file("manifest.me.json").await.is_none());

        dav.fail_gets_under(None).await;
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["icons.json"], 5);
        assert_eq!(m.files["categories.json"], 6);
    }

    /// 删自己的目录：里面的文件没了，还没写进 manifest 文件的改动也跟着清掉；manifest
    /// 文件留着。
    #[tokio::test]
    async fn deleting_the_own_folder_drops_its_pending_changes() {
        let dav = Arc::new(FakeDav::new());
        seed_manifest(&dav, "me", &[("icons.json", 5)]).await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();

        client.delete_device_files("me").await.unwrap();
        assert!(dav.file("me/categories.json").await.is_none());
        assert_eq!(cloud_manifest(&dav, "me").await.files["icons.json"], 5);

        let before = dav.calls().await.len();
        client.end_push_round().await.unwrap();
        assert_eq!(dav.calls().await.len(), before);
    }

    /// 删别的设备的目录：自己还没写进 manifest 文件的改动不受影响。
    #[tokio::test]
    async fn deleting_another_devices_folder_keeps_the_own_pending_changes() {
        let dav = Arc::new(FakeDav::new());
        dav.seed_file("abc/categories.json", b"[]").await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();

        client.delete_device_files("abc").await.unwrap();
        assert!(dav.file("abc/categories.json").await.is_none());
        client.end_push_round().await.unwrap();
        assert_eq!(cloud_manifest(&dav, "me").await.files["categories.json"], 1);
    }

    // ───── 各家服务器的上传方式 ─────

    /// 坚果云的做法：直接 PUT 到真名，第二次上传覆盖旧内容，不用 MOVE。
    #[tokio::test]
    async fn direct_put_replaces_a_file_without_move() {
        let dav = Arc::new(FakeDav::new());
        dav.refuse_move_overwrite(true).await;
        let client = WebDavClient::new(
            Dav::Fake(dav.clone()),
            UploadMethod::DirectPut,
            fresh_test_pool().await,
            "me".into(),
            "webdav.fake.".into(),
        );
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client
            .upsert_by_name("device.me.categories.json", b"[1]")
            .await
            .unwrap();
        assert_eq!(
            dav.file("me/categories.json").await.as_deref(),
            Some(&b"[1]"[..])
        );
        assert_eq!(
            dav.calls().await,
            vec![
                Call::Put("me/categories.json".into()),
                Call::Mkcol("".into()),
                Call::Mkcol("me".into()),
                Call::Put("me/categories.json".into()),
                Call::Put("me/categories.json".into()),
            ]
        );

        // 这种上传不留临时文件：云端没有 manifest 就是没有，不用再去找 `.tmp-` 那份
        client.end_push_round().await.unwrap();
        assert!(!dav
            .calls()
            .await
            .contains(&Call::Get(".tmp-manifest.me.json".into())));
    }

    /// 服务器不许 MOVE 覆盖时，临时名加 MOVE 第二次上传就报错：坏法看得见，旧内容原样。
    #[tokio::test]
    async fn temp_then_move_fails_loudly_where_move_cannot_overwrite() {
        let dav = Arc::new(FakeDav::new());
        dav.refuse_move_overwrite(true).await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        assert!(matches!(
            client
                .upsert_by_name("device.me.categories.json", b"[1]")
                .await,
            Err(Error::WebDavHttp {
                stage: "move",
                status: 409,
                ..
            })
        ));
        assert_eq!(
            dav.file("me/categories.json").await.as_deref(),
            Some(&b"[]"[..])
        );
    }

    /// 服务器 MOVE 时先删了目标、没移过去就失败：自己的 manifest 文件只剩 `.tmp-` 那份，
    /// 从它接着数，不从 1 重来。
    #[tokio::test]
    async fn own_manifest_falls_back_to_its_temporary_copy() {
        let dav = Arc::new(FakeDav::new());
        let mut left = Manifest::new();
        left.files.insert("icons.json".into(), 5);
        dav.seed_file(".tmp-manifest.me.json", &left.to_bytes().unwrap())
            .await;
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        let m = cloud_manifest(&dav, "me").await;
        assert_eq!(m.files["icons.json"], 5);
        assert_eq!(m.files["categories.json"], 6);
    }

    /// 第一次上传连根目录一起建，不然逐级 MKCOL 的第一级就撞 409；manifest 文件也写得进去。
    #[tokio::test]
    async fn the_first_upload_on_a_new_account_creates_the_root() {
        let dav = Arc::new(FakeDav::without_root());
        let client = client(&dav).await;
        client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap();
        client.end_push_round().await.unwrap();
        assert_eq!(
            dav.file("me/categories.json").await.as_deref(),
            Some(&b"[]"[..])
        );
        assert_eq!(cloud_manifest(&dav, "me").await.files["categories.json"], 1);
    }

    /// 父目录不存在时，飞牛的 PUT 回 403，旧的 Go 服务器回 404，都不是标准的 409：
    /// 照样建好目录再传（#456）。
    #[tokio::test]
    async fn upload_creates_folders_when_the_server_answers_403_or_404() {
        for status in [403, 404] {
            let dav = Arc::new(FakeDav::without_root());
            dav.answer_missing_parent_with(status).await;
            let client = client(&dav).await;
            client
                .upsert_by_name("device.me.categories.json", b"[]")
                .await
                .unwrap_or_else(|e| panic!("missing parent answered {status}: {e}"));
            client.end_push_round().await.unwrap();
            assert_eq!(
                dav.file("me/categories.json").await.as_deref(),
                Some(&b"[]"[..])
            );
            assert_eq!(cloud_manifest(&dav, "me").await.files["categories.json"], 1);
        }
    }

    /// 真的没有写权限：建完目录只再传一次，还是 403 就报错，不会一直试。
    #[tokio::test]
    async fn a_put_that_stays_refused_is_retried_once() {
        let dav = Arc::new(FakeDav::new());
        dav.fail_puts(Some((403, "Forbidden"))).await;
        let client = client(&dav).await;
        assert!(matches!(
            client
                .upsert_by_name("device.me.categories.json", b"[]")
                .await,
            Err(Error::WebDavHttp {
                stage: "put",
                status: 403,
                ..
            })
        ));
        assert_eq!(
            dav.calls().await,
            vec![
                Call::Put("me/.tmp-categories.json".into()),
                Call::Mkcol("".into()),
                Call::Mkcol("me".into()),
                Call::Put("me/.tmp-categories.json".into()),
            ]
        );
    }

    /// 坚果云账号过期也是 403，但和目录无关：不建目录，用户看到的还是「账号过期」。
    #[tokio::test]
    async fn an_expired_account_creates_no_folders() {
        let dav = Arc::new(FakeDav::new());
        dav.fail_puts(Some((403, "<s:exception>AccountExpired</s:exception>")))
            .await;
        let client = client(&dav).await;
        let error = client
            .upsert_by_name("device.me.categories.json", b"[]")
            .await
            .unwrap_err();
        assert_eq!(failure_kind(&error), FailureKind::AccountExpired);
        assert_eq!(
            dav.calls().await,
            vec![Call::Put("me/.tmp-categories.json".into())]
        );
    }
}
