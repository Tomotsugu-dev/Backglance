//! The cloud storage sync runs on. Files live in one flat folder and are
//! addressed by name; the operations of [`CloudBackend`] are all the engine
//! needs, and every backend must give them the same meaning.

pub mod drive;
#[cfg(test)]
mod test_util;
pub mod webdav;

use std::time::Duration;

use rusqlite::OptionalExtension;

use crate::error::{Error, Result};
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::file_name::{Dataset, FileName};

use drive::DriveClient;
use webdav::WebDavClient;

/// Cloud file metadata (id + name + modified time), without the file content.
#[derive(Debug, Clone)]
pub struct FileMeta {
    /// The backend's own handle for the file, assigned when the file is created
    /// and opaque to us. Download, overwrite and delete address the file by it.
    pub id: String,
    /// The name Hindsight gave the file, `device.<device id>.<kind>.json`. It is
    /// what pull reads to tell what the file holds and which device wrote it.
    pub name: String,
    /// Time in RFC3339 format.
    pub modified_time: String,
    /// WebDAV peer push sequence number when this file was uploaded; always
    /// `None` for Google Drive.
    pub push_count: Option<u64>,
    /// File size in bytes; reserved for future diagnostics / "cloud usage" display.
    #[allow(dead_code)]
    pub size: Option<u64>,
}

/// In-memory progress for a single pull round (discarded once the round ends;
/// durable progress lives in `sync_cursor`).
///
/// Used only by Google Drive: Drive relies on time cursors and must know that
/// earlier files are handled (merged or intentionally skipped) before advancing
/// a cursor. WebDAV tracks bookmarks per file and leaves this empty.
#[derive(Default)]
pub struct RoundProgress {
    /// All cloud files listed in this round, sorted by modification time ascending.
    files: Vec<ListedFile>,
}

struct ListedFile {
    id: String,
    /// `None` when the file name does not match any known sync file format.
    dataset: Option<Dataset>,
    /// Raw RFC3339 modification time returned by the backend.
    modified_time: String,
    handled: bool,
}

impl RoundProgress {
    /// Initializes round progress against per-dataset `cursors` and returns
    /// `(files to handle, RoundProgress)`.
    ///
    /// Files modified at or before their dataset's cursor are treated as
    /// already handled in prior rounds. Files outside `cursors` are excluded
    /// from the work list but kept in `files` so cursor advancement can pass
    /// over their timestamps.
    fn start(files: Vec<FileMeta>, cursors: &[(Dataset, String)]) -> (Vec<FileMeta>, Self) {
        let mut to_handle = Vec::new();
        let mut listed = Vec::new();
        for file in files {
            let dataset = FileName::parse(&file.name).map(|name| name.kind.dataset());
            let cursor = cursors.iter().find(|(d, _)| Some(*d) == dataset);
            let handled = cursor.is_some_and(|(_, cursor)| file.modified_time <= *cursor);
            listed.push(ListedFile {
                id: file.id.clone(),
                dataset,
                modified_time: file.modified_time.clone(),
                handled,
            });
            if cursor.is_some() && !handled {
                to_handle.push(file);
            }
        }
        (to_handle, Self { files: listed })
    }

    /// Marks `file_id` as handled and returns its dataset, or `None` if the ID
    /// is unknown or its file name cannot be parsed.
    fn mark_handled(&mut self, file_id: &str) -> Option<Dataset> {
        let file = self.files.iter_mut().find(|f| f.id == file_id)?;
        file.handled = true;
        file.dataset
    }

    /// Returns the latest RFC3339 timestamp (inclusive) that `dataset`'s cursor
    /// can safely advance to, or `None` if no advancement is possible.
    ///
    /// If every file for `dataset` in this round is handled, returns the last
    /// listed file's timestamp; otherwise returns the latest timestamp strictly
    /// earlier than the first unhandled file of `dataset`. Unrecognized files
    /// and files from other datasets do not block advancement.
    fn handled_until(&self, dataset: Dataset) -> Option<&str> {
        let first_unhandled = self
            .files
            .iter()
            .position(|f| !f.handled && f.dataset == Some(dataset));
        let Some(first_unhandled) = first_unhandled else {
            return self.files.last().map(|f| f.modified_time.as_str());
        };
        // Next round lists only files strictly after the cursor, so we must stop
        // strictly before the first unhandled file; stopping at its timestamp
        // would skip it permanently.
        let stop = self.files[first_unhandled].modified_time.as_str();
        self.files[..first_unhandled]
            .iter()
            .rev()
            .map(|f| f.modified_time.as_str())
            .find(|t| *t < stop)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The credential no longer works: the user has to sign in again.
    CredentialInvalid,
    /// The cloud is out of space: retrying cannot upload anything until the user
    /// frees space or upgrades.
    OutOfSpace,
    /// The cloud account has expired (Nutstore): retrying cannot upload anything
    /// until the user renews it.
    AccountExpired,
    /// The server asks us to slow down (429, 503): send no more requests this
    /// round and try again in the next one (ADR-0007 error table).
    ServerBusy,
    /// Anything else: the next round retries on its own.
    Transient,
}

/// The cloud behind sync. The sync engine holds one, and push, pull and the
/// cloud-clearing commands reach the cloud only through its methods.
pub struct CloudBackend(Backend);

enum Backend {
    Drive(DriveClient),
    /// WebDAV: Nutstore, Nextcloud and the like (ADR-0007, ADR-0008).
    WebDav(Box<WebDavClient>),
}

impl From<DriveClient> for CloudBackend {
    fn from(client: DriveClient) -> Self {
        CloudBackend(Backend::Drive(client))
    }
}

impl From<WebDavClient> for CloudBackend {
    fn from(client: WebDavClient) -> Self {
        CloudBackend(Backend::WebDav(Box::new(client)))
    }
}

impl CloudBackend {
    /// Builds the backend at startup: WebDAV when `auth_state` records WebDAV and
    /// its address, Drive otherwise. A Drive that is not signed in skips every
    /// round (ADR-0011 §2).
    pub async fn from_auth_state(pool: DbPool, self_id: String) -> Self {
        match Self::saved_backend(pool.clone(), self_id).await {
            Ok(cloud) => cloud,
            Err(e) => {
                log::warn!("sync: the saved backend cannot be built, using Drive: {e}");
                DriveClient::new(pool).into()
            }
        }
    }

    async fn saved_backend(pool: DbPool, self_id: String) -> Result<Self> {
        let webdav_url: Option<String> = pool
            .0
            .call(|conn| {
                conn.query_row(
                    "SELECT webdav_url FROM auth_state
                      WHERE id = 1 AND backend = 'webdav' AND webdav_url IS NOT NULL",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .db()
            })
            .await?;
        match webdav_url {
            Some(url) => Ok(WebDavClient::connect(&url, pool, self_id)?.into()),
            None => Ok(DriveClient::new(pool).into()),
        }
    }

    /// How long the background loop sleeps between ticks. Every tick pushes;
    /// a tick also pulls once `pull_interval` has passed since the last pull.
    /// A backend that counts requests (WebDAV, ADR-0007 §3) sets minutes.
    pub fn push_interval(&self) -> Duration {
        match &self.0 {
            Backend::Drive(c) => c.push_interval(),
            Backend::WebDav(c) => c.push_interval(),
        }
    }

    /// The least time between two pulls; see [`Self::push_interval`].
    pub fn pull_interval(&self) -> Duration {
        match &self.0 {
            Backend::Drive(c) => c.pull_interval(),
            Backend::WebDav(c) => c.pull_interval(),
        }
    }

    /// Readies the credential this round needs, reading the local credential
    /// table and refreshing when that is due.
    ///
    /// `Ok(false)` means the user is not signed in to this backend: push and
    /// pull skip the round and it does not count as a failure. `Err` means a
    /// credential is there but no usable one came of it, a refused refresh for
    /// instance; the round fails and the Devices page shows the error.
    pub async fn ensure_credential(&self) -> Result<bool> {
        match &self.0 {
            Backend::Drive(c) => c.ensure_credential().await,
            Backend::WebDav(c) => c.ensure_credential().await,
        }
    }

    /// Sorts an error from a sync round into a [`FailureKind`]. It never looks
    /// at the error's text, so the result is safe to log.
    pub fn failure_kind(&self, e: &Error) -> FailureKind {
        match &self.0 {
            Backend::Drive(c) => c.failure_kind(e),
            Backend::WebDav(c) => c.failure_kind(e),
        }
    }

    /// Returns the `sync_cursor` key for optional `dataset`'s push fingerprint;
    /// each backend uses a distinct namespace so backends never read one
    /// another's progress (ADR-0011 §3).
    pub fn push_fingerprint_name(&self, dataset: Dataset) -> String {
        match &self.0 {
            Backend::Drive(c) => c.push_fingerprint_name(dataset),
            Backend::WebDav(c) => c.push_fingerprint_name(dataset),
        }
    }

    /// Returns the `sync_cursor` key for this device's version-file push
    /// fingerprint (ADR-0024). Shares the `push.` prefix with dataset
    /// fingerprints so [`clear_all_push_fingerprints`] clears it too.
    pub fn version_fingerprint_name(&self) -> String {
        match &self.0 {
            Backend::Drive(c) => c.version_fingerprint_name(),
            Backend::WebDav(c) => c.version_fingerprint_name(),
        }
    }

    /// Lists unhandled remote files for `datasets` in ascending order of
    /// modification time, together with this round's [`RoundProgress`].
    ///
    /// Each backend persists its own pull progress; call [`Self::mark_handled`]
    /// after each file finishes processing.
    pub async fn list(&self, datasets: &[Dataset]) -> Result<(Vec<FileMeta>, RoundProgress)> {
        match &self.0 {
            Backend::Drive(c) => c.list(datasets).await,
            Backend::WebDav(c) => Ok((c.list(datasets).await?, RoundProgress::default())),
        }
    }

    /// Records `file` as handled (merged or intentionally skipped) and advances
    /// durable pull progress as appropriate for the backend.
    pub async fn mark_handled(&self, progress: &mut RoundProgress, file: &FileMeta) -> Result<()> {
        match &self.0 {
            Backend::Drive(c) => c.mark_handled(progress, file).await,
            Backend::WebDav(c) => c.mark_handled(file).await,
        }
    }

    /// Lists all files in the cloud regardless of pull progress, used when
    /// cleaning up stale files written by this device.
    ///
    /// WebDAV always returns an empty list because its listing reads peer
    /// manifests and does not include this device's own files.
    pub async fn list_all(&self) -> Result<Vec<FileMeta>> {
        match &self.0 {
            Backend::Drive(c) => c.list_since("").await,
            Backend::WebDav(_) => Ok(Vec::new()),
        }
    }

    /// 删除指定设备在云端的全部数据文件（开启/更换口令/关闭加密时清理本机旧文件用）。
    /// 不动其他设备的文件，也保留 WebDAV manifest 和墓碑。
    pub async fn delete_device_files(&self, device_id: &str) -> Result<u64> {
        match &self.0 {
            Backend::Drive(c) => c.delete_device_files(device_id).await,
            Backend::WebDav(c) => c.delete_device_files(device_id).await,
        }
    }

    /// 上传已序列化（并按需加密）的墓碑文件，再删除该设备其余云端文件。
    pub async fn remove_device(
        &self,
        device_id: &str,
        tombstone_name: &str,
        tombstone_body: &[u8],
    ) -> Result<u64> {
        match &self.0 {
            Backend::Drive(c) => {
                c.remove_device(device_id, tombstone_name, tombstone_body)
                    .await
            }
            Backend::WebDav(c) => {
                c.remove_device(device_id, tombstone_name, tombstone_body)
                    .await
            }
        }
    }

    /// Downloads a file's whole content into memory. Returns `None` if the file is
    /// no longer in the cloud: another device can delete it after the listing and
    /// before the download.
    pub async fn download(&self, file_id: &str) -> Result<Option<Vec<u8>>> {
        match &self.0 {
            Backend::Drive(c) => c.download(file_id).await,
            Backend::WebDav(c) => c.download(file_id).await,
        }
    }

    /// Writes a file by name: replaces the content when the name exists,
    /// creates the file otherwise. Either way the modification time moves to
    /// now. Returns the file's id.
    pub async fn upsert_by_name(&self, name: &str, content: &[u8]) -> Result<String> {
        match &self.0 {
            Backend::Drive(c) => c.upsert_by_name(name, content).await,
            Backend::WebDav(c) => c.upsert_by_name(name, content).await,
        }
    }

    /// Deletes a file for good; there is no trash to recover it from. Deleting
    /// a file that is already gone counts as success.
    pub async fn delete(&self, file_id: &str) -> Result<()> {
        match &self.0 {
            Backend::Drive(c) => c.delete(file_id).await,
            Backend::WebDav(c) => c.delete(file_id).await,
        }
    }

    /// The end of a push round, whether it succeeded or not. WebDAV writes its
    /// manifest here (ADR-0008); the others have nothing to do.
    pub async fn end_push_round(&self) -> Result<()> {
        match &self.0 {
            Backend::Drive(c) => c.end_push_round().await,
            Backend::WebDav(c) => c.end_push_round().await,
        }
    }
}

/// 清除 `sync_cursor` 中所有云后端的可选数据集推送水位线（Drive 的 `push.*` 与
/// WebDAV 的 `webdav.<host>.push.*`），使下一轮推送重新上传可选数据集。
///
/// 放在 `sync::cloud` 紧邻后端游标命名规则处，避免上层硬编码各后端的命名格式。
pub(crate) fn clear_all_push_fingerprints(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM sync_cursor
          WHERE entity LIKE 'push.%' OR entity LIKE 'webdav.%.push.%'",
        [],
    )?;
    Ok(())
}

/// Maximum time to wait for a connection to the server.
const MAX_WAIT_TO_CONNECT: Duration = Duration::from_secs(30);
/// Maximum time to wait for the server to respond.
const MAX_WAIT_FOR_REPLY: Duration = Duration::from_secs(300);

/// Builds an HTTP client with timeouts: requests will fail if the server does not respond.
pub(crate) fn http_client() -> reqwest::Client {
    build_http_client(MAX_WAIT_FOR_REPLY)
}

fn build_http_client(max_wait_for_reply: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(MAX_WAIT_TO_CONNECT)
        .read_timeout(max_wait_for_reply)
        .build()
        .expect("failed to build HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use Dataset::{AiSummaries, Chat, Core, Memory, SiteRules};

    /// 服务器接了连接却一直不回：请求要在读超时后失败，不能一直等下去。
    #[tokio::test]
    async fn request_fails_when_server_never_answers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            // 拿住连接不放，也不回任何东西
            let (_sock, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let request = build_http_client(Duration::from_millis(300))
            .get(format!("http://127.0.0.1:{port}/"))
            .send();
        let result = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .expect("5 秒内请求还在等，没有超时");
        assert!(result.unwrap_err().is_timeout());
    }

    fn file(name: &str, time: &str) -> FileMeta {
        FileMeta {
            id: format!("id-{name}"),
            name: name.to_string(),
            modified_time: time.to_string(),
            push_count: None,
            size: None,
        }
    }

    /// 造一轮的进度：每个文件是 `(数据集, 修改时间, 处理完没有)`。
    fn progress(files: &[(Option<Dataset>, &str, bool)]) -> RoundProgress {
        let files = files.iter().enumerate();
        RoundProgress {
            files: files
                .map(|(i, (dataset, time, handled))| ListedFile {
                    id: i.to_string(),
                    dataset: *dataset,
                    modified_time: time.to_string(),
                    handled: *handled,
                })
                .collect(),
        }
    }

    /// 要处理的只有：这一轮要同步的数据集里，晚于自己游标的文件。
    #[test]
    fn a_round_starts_with_files_newer_than_the_cursor_of_their_dataset() {
        let files = vec![
            file("device.b.categories.json", "09:59"),
            file("device.b.meta.json", "10:00"),
            file("device.b.site_rules.json", "10:00"),
            file("device.b.chat.json", "10:01"),
            file("device.b.a_future_kind.json", "10:01"),
            file("device.b.icons.json", "10:01"),
        ];
        let cursors = [
            (Core, "10:00".to_string()),
            (SiteRules, "09:00".to_string()),
        ];
        let (to_handle, _) = RoundProgress::start(files, &cursors);
        let names: Vec<&str> = to_handle.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["device.b.site_rules.json", "device.b.icons.json"]);
    }

    /// 标上处理完以后，游标就能越过它。
    #[test]
    fn marking_a_file_lets_the_cursor_pass_it() {
        let files = vec![
            file("device.b.categories.json", "10:00"),
            file("device.b.icons.json", "10:01"),
        ];
        let cursors = [(Core, "09:00".to_string())];
        let (to_handle, mut progress) = RoundProgress::start(files, &cursors);
        assert_eq!(progress.handled_until(Core), None);
        assert_eq!(progress.mark_handled(&to_handle[0].id), Some(Core));
        assert_eq!(progress.handled_until(Core), Some("10:00"));
    }

    /// 设计稿 2-pull.md 第 3 节的例子：f1、f2 处理完，f3 失败，游标停在 f2 的 10:01。
    /// f3 后面的 f4、f5 合并成功也不越过。
    #[test]
    fn handled_until_stops_before_the_first_unhandled_file() {
        let progress = progress(&[
            (Some(Core), "10:00", true),
            (Some(Core), "10:01", true),
            (Some(Core), "10:02", false),
            (Some(Core), "10:02", true),
            (Some(Core), "10:03", true),
        ]);
        assert_eq!(progress.handled_until(Core), Some("10:01"));
    }

    /// f2 处理完了，但和失败的 f3 时间相同：游标退到 f1 的时间。
    /// 游标停在 10:01 的话，下一轮只列晚于 10:01 的文件，f3 就再也列不到了。
    #[test]
    fn handled_until_stays_before_a_failed_file_with_the_same_time() {
        let progress = progress(&[
            (Some(Core), "10:00", true),
            (Some(Core), "10:01", true),
            (Some(Core), "10:01", false),
        ]);
        assert_eq!(progress.handled_until(Core), Some("10:00"));
    }

    /// 第一个文件就没处理完，游标不动。
    #[test]
    fn handled_until_is_none_when_the_first_file_is_unhandled() {
        let progress = progress(&[(Some(Core), "10:00", false), (Some(Core), "10:01", true)]);
        assert_eq!(progress.handled_until(Core), None);
    }

    /// 全部处理完，游标走到最后一个文件。
    #[test]
    fn handled_until_reaches_the_last_file_when_every_file_is_handled() {
        let progress = progress(&[(Some(Core), "10:00", true), (Some(Core), "10:01", true)]);
        assert_eq!(progress.handled_until(Core), Some("10:01"));
    }

    /// 别的数据集没处理完的文件、认不出的文件名，都挡不住这个数据集的游标。
    #[test]
    fn handled_until_ignores_other_datasets_and_unknown_files() {
        let progress = progress(&[
            (Some(Core), "10:00", false),
            (None, "10:01", false),
            (Some(SiteRules), "10:02", true),
            (Some(Core), "10:03", false),
        ]);
        assert_eq!(progress.handled_until(SiteRules), Some("10:03"));
        assert_eq!(progress.handled_until(Core), None);
    }

    /// 推送指纹的名字钉死，老用户的数据库里存的就是这些。
    /// 坚果云的名字都带自己的前缀，跟 Drive 的不会重。
    #[tokio::test]
    async fn each_backend_has_its_own_names() {
        let drive = CloudBackend::from(DriveClient::new(fresh_test_pool().await));
        assert_eq!(
            [AiSummaries, Chat, Memory].map(|d| drive.push_fingerprint_name(d)),
            ["push.ai_summaries", "push.chat", "push.memory"]
        );
        assert_eq!(drive.version_fingerprint_name(), "push.version");

        let nutstore = CloudBackend::from(
            WebDavClient::connect(
                "https://dav.jianguoyun.com/dav/",
                fresh_test_pool().await,
                "me".into(),
            )
            .unwrap(),
        );
        assert_eq!(
            nutstore.push_fingerprint_name(Chat),
            "webdav.dav.jianguoyun.com.push.chat"
        );
        assert_eq!(
            nutstore.version_fingerprint_name(),
            "webdav.dav.jianguoyun.com.push.version"
        );
    }

    /// 启动时按 `auth_state` 建后端：记着 WebDAV 和地址才建 WebDAV，其余都是 Drive。
    #[tokio::test]
    async fn startup_builds_the_saved_backend() {
        let pool = fresh_test_pool().await;
        let set = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                pool.0
                    .call(move |conn| {
                        conn.execute(sql, []).db()?;
                        Ok(())
                    })
                    .await
                    .unwrap()
            }
        };
        let build = || CloudBackend::from_auth_state(pool.clone(), "me".into());

        // 从没同步过
        assert!(matches!(build().await.0, Backend::Drive(_)));

        set("UPDATE auth_state SET backend = 'webdav', webdav_url = 'https://dav.jianguoyun.com/dav/'")
            .await;
        let nutstore = build().await;
        assert!(matches!(nutstore.0, Backend::WebDav(_)));
        assert_eq!(
            nutstore.version_fingerprint_name(),
            "webdav.dav.jianguoyun.com.push.version"
        );

        // 记着 WebDAV，地址却建不出来（不是 HTTPS）：当成 Drive
        set("UPDATE auth_state SET webdav_url = 'http://dav.example.com/dav/'").await;
        assert!(matches!(build().await.0, Backend::Drive(_)));

        // 记着 WebDAV 却没有地址：建不出来，当成 Drive
        set("UPDATE auth_state SET webdav_url = NULL").await;
        assert!(matches!(build().await.0, Backend::Drive(_)));

        // 换回了 Drive，WebDAV 的地址还留着
        set("UPDATE auth_state SET backend = 'drive', webdav_url = 'https://dav.jianguoyun.com/dav/'")
            .await;
        assert!(matches!(build().await.0, Backend::Drive(_)));
    }
}
