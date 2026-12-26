//! `Drive` talks to the Google Drive REST API:
//!
//!   GET    https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=...
//!   GET    https://www.googleapis.com/drive/v3/files/<id>?alt=media
//!   POST   https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart
//!   PATCH  https://www.googleapis.com/upload/drive/v3/files/<id>?uploadType=media
//!   DELETE https://www.googleapis.com/drive/v3/files/<id>
//!
//! Its folder is `appDataFolder`: hidden from the user, private to the OAuth
//! client, shared by every device signed into the same account with the same
//! client id.
//!
//! [`DriveClient`] manages its own credentials and pull progress: it reads the
//! access token from `auth_state` before each request (refreshing once on 401)
//! and persists per-dataset pull cursors in `sync_cursor`. The outbox, push
//! fingerprints, and activity tables belong to the sync engine.

pub mod auth;
mod auth_callback;
#[cfg(test)]
mod fake;

#[cfg(test)]
pub use fake::InMemoryDriveStore;

use std::future::Future;
use std::time::Duration;

use rand::Rng;
use serde::Deserialize;
use serde_json::json;

use crate::error::{Error, Result};
use crate::repo::sync::sync_cursor;
use crate::storage::DbPool;
use crate::sync::cloud::{http_client, FailureKind, FileMeta, RoundProgress};
use crate::sync::file_name::{Dataset, FileKind, FileName};

const DRIVE_BASE: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";

/// Drive's sync cadence: 5 minutes.
const DRIVE_PUSH_INTERVAL: Duration = Duration::from_secs(300);
const DRIVE_PULL_INTERVAL: Duration = Duration::from_secs(300);

/// One entry of Google's file listing, as it arrives. `size` comes as a string
/// and is missing for folders; the rest of the engine sees the converted
/// `FileMeta` instead.
#[derive(Debug, Deserialize)]
struct RawFile {
    id: String,
    name: String,
    #[serde(rename = "modifiedTime")]
    modified_time: String,
    #[serde(default)]
    size: Option<String>,
}

/// One page of Google's file listing.
#[derive(Debug, Deserialize)]
struct ListResp {
    #[serde(default)]
    files: Vec<RawFile>,
    /// Present only when more files remain; the next request sends it back as
    /// `pageToken` to get the following page.
    #[serde(rename = "nextPageToken", default)]
    next_page_token: Option<String>,
}

fn failure_kind(e: &Error) -> FailureKind {
    match e {
        // 400 and 401 are Google saying it no longer accepts this refresh token:
        // the user revoked the grant, or the token expired.
        Error::OAuthHttp {
            operation: "refresh",
            status,
            ..
        } if *status == 400 || *status == 401 => FailureKind::CredentialInvalid,
        // AES cannot decrypt: the local key or the ciphertext is damaged, and
        // signing in again is the only way out.
        Error::Crypto(_) => FailureKind::CredentialInvalid,
        // Scope missing: the token has no drive.appdata permission, and only
        // the consent page can grant it.
        Error::DriveScopeInsufficient => FailureKind::CredentialInvalid,
        // Everything else is retried by the next tick.
        _ => FailureKind::Transient,
    }
}

/// Drive's names in `sync_cursor` have no prefix: they existed before each
/// backend got its own.
fn pull_cursor_name(dataset: Dataset) -> String {
    // `Core` used this name before cursors were split by dataset. Keep it so
    // existing databases find their old row instead of downloading every
    // cloud file again after an upgrade.
    if dataset == Dataset::Core {
        return "drive_files".to_string();
    }
    // Newer datasets keep separate pull progress under a namespaced key.
    format!("pull.{}", dataset.name())
}

fn push_fingerprint_name(dataset: Dataset) -> String {
    format!("push.{}", dataset.name())
}

/// Google Drive sync backend. Uses `pool` to read and write `auth_state`
/// (access token) and `sync_cursor` (per-dataset pull cursors).
pub struct DriveClient {
    pool: DbPool,
    server: Server,
}

impl DriveClient {
    pub(crate) fn new(pool: DbPool) -> Self {
        Self {
            pool,
            server: Server::Http,
        }
    }

    /// 测试用：文件存在 `store` 里，不走网络。几台设备传同一个 `store`，就是共用一个
    /// Drive。token 照样从 `pool` 的 `auth_state` 读，测试要先塞一个。
    #[cfg(test)]
    pub(crate) fn with_fake_drive(store: std::sync::Arc<InMemoryDriveStore>, pool: DbPool) -> Self {
        Self {
            pool,
            server: Server::Fake(store),
        }
    }

    pub(super) fn push_interval(&self) -> Duration {
        DRIVE_PUSH_INTERVAL
    }

    pub(super) fn pull_interval(&self) -> Duration {
        DRIVE_PULL_INTERVAL
    }

    pub(super) async fn ensure_credential(&self) -> Result<bool> {
        match auth::ensure_valid_token(&self.pool).await {
            Ok(_) => Ok(true),
            Err(Error::NotSignedIn) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub(super) fn failure_kind(&self, e: &Error) -> FailureKind {
        failure_kind(e)
    }

    pub(super) fn push_fingerprint_name(&self, dataset: Dataset) -> String {
        push_fingerprint_name(dataset)
    }

    pub(super) fn version_fingerprint_name(&self) -> String {
        "push.version".into()
    }

    /// Lists unhandled remote files for `datasets` along with this round's
    /// [`RoundProgress`].
    ///
    /// Drive only supports time-range queries, so this performs one listing from
    /// the earliest dataset cursor and filters each dataset's files past its own
    /// cursor. Also advances cursors immediately for datasets with no new files
    /// so later rounds do not re-list from stale cursors.
    pub(super) async fn list(
        &self,
        datasets: &[Dataset],
    ) -> Result<(Vec<FileMeta>, RoundProgress)> {
        let mut cursors = Vec::new();
        for dataset in datasets {
            let name = pull_cursor_name(*dataset);
            let cursor = sync_cursor::read_or_epoch(&self.pool, &name).await?;
            cursors.push((*dataset, cursor));
        }
        let earliest = cursors.iter().map(|(_, cursor)| cursor.as_str()).min();
        let listed = self.list_since(earliest.unwrap_or("")).await?;
        let (files, progress) = RoundProgress::start(listed, &cursors);
        // Datasets with no new files this round will never trigger `mark_handled`,
        // so advance their cursors now to avoid redundant listings next round.
        for dataset in datasets {
            self.advance_cursor(*dataset, &progress).await?;
        }
        Ok((files, progress))
    }

    /// Marks `file` as handled and advances its dataset's pull cursor if all
    /// preceding files in that dataset are also handled.
    pub(super) async fn mark_handled(
        &self,
        progress: &mut RoundProgress,
        file: &FileMeta,
    ) -> Result<()> {
        match progress.mark_handled(&file.id) {
            Some(dataset) => self.advance_cursor(dataset, progress).await,
            None => Ok(()),
        }
    }

    /// Advances `dataset`'s pull cursor to the latest contiguously handled
    /// timestamp from this round; does not write if it is not newer than the
    /// stored cursor.
    async fn advance_cursor(&self, dataset: Dataset, progress: &RoundProgress) -> Result<()> {
        let Some(time) = progress.handled_until(dataset) else {
            return Ok(());
        };
        let name = pull_cursor_name(dataset);
        let cursor = sync_cursor::read_or_epoch(&self.pool, &name).await?;
        // Never move this dataset's cursor backward when another lagging dataset
        // caused earlier files to be listed.
        if time > cursor.as_str() {
            sync_cursor::write(&self.pool, &name, time).await?;
        }
        Ok(())
    }

    /// Lists all cloud files modified strictly after `modified_after` in
    /// ascending order of modification time; an empty string lists all files.
    pub(super) async fn list_since(&self, modified_after: &str) -> Result<Vec<FileMeta>> {
        self.with_token_retry(|tok| {
            let after = modified_after.to_string();
            async move { self.server.list(&tok, &after).await }
        })
        .await
    }

    /// Download a file's content from Drive by its file ID.
    ///
    /// Returns the raw file content, or `None` if the file is no longer on Drive.
    pub(super) async fn download(&self, file_id: &str) -> Result<Option<Vec<u8>>> {
        let downloaded = self
            .with_token_retry(|tok| {
                let id = file_id.to_string();
                async move { self.server.download(&tok, &id).await }
            })
            .await;
        match downloaded {
            Ok(content) => Ok(Some(content)),
            Err(Error::DriveHttp { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Upload a file to Drive, updating an existing file with the same name or
    /// creating a new one when no match exists.
    ///
    /// Returns the Drive file ID.
    pub(super) async fn upsert_by_name(&self, name: &str, content: &[u8]) -> Result<String> {
        self.with_token_retry(|tok| {
            let name = name.to_string();
            let content = content.to_vec();
            async move { self.server.upsert_by_name(&tok, &name, &content).await }
        })
        .await
    }

    pub(super) async fn delete(&self, file_id: &str) -> Result<()> {
        self.with_token_retry(|tok| {
            let id = file_id.to_string();
            async move { self.server.delete(&tok, &id).await }
        })
        .await
    }

    /// 删除指定设备在 Drive 中的全部 `device.<id>.*` 文件；任意非 404 错误直接返回 `Err` 以便重试。
    ///
    /// 墓碑留着：还没拉到它的设备要靠它删掉这台设备的旧记录。
    pub(super) async fn delete_device_files(&self, device_id: &str) -> Result<u64> {
        let prefix = FileName::device_prefix(device_id);
        let tombstone = FileName {
            device_id: device_id.to_string(),
            kind: FileKind::Tombstone,
        }
        .to_file_name();
        let files = self.list_since("").await?;
        let mut deleted = 0u64;
        for f in files
            .iter()
            .filter(|f| f.name.starts_with(&prefix) && f.name != tombstone)
        {
            self.delete(&f.id).await?;
            deleted += 1;
        }
        Ok(deleted)
    }

    pub(super) async fn end_push_round(&self) -> Result<()> {
        Ok(())
    }

    /// 上传已准备好的墓碑文件，再删除该设备其余云端文件。
    pub(super) async fn remove_device(
        &self,
        device_id: &str,
        tombstone_name: &str,
        tombstone_body: &[u8],
    ) -> Result<u64> {
        self.upsert_by_name(tombstone_name, tombstone_body)
            .await
            .map_err(|e| Error::Other(format!("上传 tombstone 失败（云端未动，请重试）: {e}")))?;

        let prefix = FileName::device_prefix(device_id);
        let files = self.list_since("").await?;
        let mut deleted = 0u64;
        for f in files
            .iter()
            .filter(|f| f.name.starts_with(&prefix) && f.name != tombstone_name)
        {
            match self.delete(&f.id).await {
                Ok(()) => deleted += 1,
                Err(e) => log::warn!("remove device from cloud: delete {} failed: {e}", f.name),
            }
        }
        Ok(deleted)
    }

    /// Why the retry exists: `ensure_valid_token` only checks the expiry time
    /// stored locally, and Google can reject a token before that — wake from
    /// sleep, clock drift, rotation on Google's side.
    ///
    /// `force_refresh` writes the new token to `auth_state`, so the later calls
    /// of the same round read it back from there.
    async fn with_token_retry<F, Fut, T>(&self, mut op: F) -> Result<T>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let token = auth::ensure_valid_token(&self.pool).await?;
        match op(token.access_token).await {
            Err(Error::DriveHttp {
                status: 401,
                stage,
                body,
            }) => {
                log::info!("drive {stage}: 401, refreshing the access token and retrying once");
                log::debug!("drive {stage}: 401 body: {body}");
                let fresh = auth::force_refresh(&self.pool).await?;
                op(fresh.access_token).await
            }
            other => other,
        }
    }
}

// ─────────────── Drive REST calls ───────────────

/// Which server the requests go to: Google, or in tests a fake one in memory.
enum Server {
    /// Stores no HTTP client: each operation builds its own. A client reads the
    /// system proxy only when it is built, so a stored one would keep using the
    /// old proxy after the user changes it.
    Http,
    #[cfg(test)]
    Fake(std::sync::Arc<InMemoryDriveStore>),
}

impl Server {
    async fn list(&self, token: &str, modified_after: &str) -> Result<Vec<FileMeta>> {
        match self {
            Server::Http => http_list_appdata_files(&http_client(), token, modified_after).await,
            #[cfg(test)]
            Server::Fake(store) => store.list_appdata_files(modified_after).await,
        }
    }

    async fn download(&self, token: &str, file_id: &str) -> Result<Vec<u8>> {
        match self {
            Server::Http => http_download(&http_client(), token, file_id).await,
            #[cfg(test)]
            Server::Fake(store) => store.download(file_id).await,
        }
    }

    async fn upsert_by_name(&self, token: &str, name: &str, content: &[u8]) -> Result<String> {
        match self {
            Server::Http => http_upsert_by_name(&http_client(), token, name, content).await,
            #[cfg(test)]
            Server::Fake(store) => store.upsert_by_name(name, content).await,
        }
    }

    async fn delete(&self, token: &str, file_id: &str) -> Result<()> {
        match self {
            Server::Http => http_delete(&http_client(), token, file_id).await,
            #[cfg(test)]
            Server::Fake(store) => store.delete(file_id).await,
        }
    }
}

async fn http_list_appdata_files(
    client: &reqwest::Client,
    token: &str,
    modified_after: &str,
) -> Result<Vec<FileMeta>> {
    let mut out = Vec::new();
    let mut page_token: Option<String> = None;

    let q = if modified_after.is_empty() {
        "trashed = false".to_string()
    } else {
        format!("trashed = false and modifiedTime > '{}'", modified_after)
    };

    loop {
        let mut req = client
            .get(format!("{DRIVE_BASE}/files"))
            .bearer_auth(token)
            .query(&[
                ("spaces", "appDataFolder"),
                ("fields", "files(id,name,modifiedTime,size),nextPageToken"),
                ("pageSize", "1000"),
                ("orderBy", "modifiedTime"),
                ("q", q.as_str()),
            ]);
        if let Some(ref t) = page_token {
            req = req.query(&[("pageToken", t.as_str())]);
        }

        let resp = req.send().await.map_err(net_err("list"))?;
        if !resp.status().is_success() {
            return Err(http_err("Drive list", resp).await);
        }
        let parsed: ListResp = resp.json().await.map_err(parse_err("list"))?;

        for f in parsed.files {
            out.push(FileMeta {
                id: f.id,
                name: f.name,
                modified_time: f.modified_time,
                push_count: None,
                size: f.size.and_then(|s| s.parse::<u64>().ok()),
            });
        }

        match parsed.next_page_token {
            Some(t) => page_token = Some(t),
            None => break,
        }
    }

    Ok(out)
}

async fn http_find_by_name(
    client: &reqwest::Client,
    token: &str,
    name: &str,
) -> Result<Option<FileMeta>> {
    // A quote or backslash in the name would break the query, so escape them.
    let escaped = name.replace('\\', "\\\\").replace('\'', "\\'");
    let q = format!(
        "name = '{}' and 'appDataFolder' in parents and trashed = false",
        escaped
    );

    let resp = client
        .get(format!("{DRIVE_BASE}/files"))
        .bearer_auth(token)
        .query(&[
            ("spaces", "appDataFolder"),
            ("fields", "files(id,name,modifiedTime,size)"),
            ("pageSize", "1"),
            ("q", q.as_str()),
        ])
        .send()
        .await
        .map_err(net_err("find"))?;
    if !resp.status().is_success() {
        return Err(http_err("Drive find_by_name", resp).await);
    }
    let parsed: ListResp = resp.json().await.map_err(parse_err("find"))?;
    Ok(parsed.files.into_iter().next().map(|f| FileMeta {
        id: f.id,
        name: f.name,
        modified_time: f.modified_time,
        push_count: None,
        size: f.size.and_then(|s| s.parse::<u64>().ok()),
    }))
}

async fn http_download(client: &reqwest::Client, token: &str, file_id: &str) -> Result<Vec<u8>> {
    let resp = client
        .get(format!("{DRIVE_BASE}/files/{file_id}"))
        .bearer_auth(token)
        .query(&[("alt", "media")])
        .send()
        .await
        .map_err(net_err("download"))?;
    if !resp.status().is_success() {
        return Err(http_err("Drive download", resp).await);
    }
    let bytes = resp.bytes().await.map_err(net_err("download body"))?;
    Ok(bytes.to_vec())
}

async fn http_upsert_by_name(
    client: &reqwest::Client,
    token: &str,
    name: &str,
    content: &[u8],
) -> Result<String> {
    if let Some(existing) = http_find_by_name(client, token, name).await? {
        http_update_media(client, token, &existing.id, content).await?;
        Ok(existing.id)
    } else {
        http_create_multipart(client, token, name, content).await
    }
}

async fn http_create_multipart(
    client: &reqwest::Client,
    token: &str,
    name: &str,
    content: &[u8],
) -> Result<String> {
    // multipart/related 边界
    let boundary = format!("hindsight_{}", rand::thread_rng().gen::<u128>());
    let metadata = json!({
        "name": name,
        "parents": ["appDataFolder"],
    })
    .to_string();

    let mut body: Vec<u8> = Vec::with_capacity(content.len() + metadata.len() + 256);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
    body.extend_from_slice(metadata.as_bytes());
    body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = client
        .post(format!("{UPLOAD_BASE}/files"))
        .bearer_auth(token)
        .query(&[("uploadType", "multipart"), ("fields", "id")])
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/related; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(net_err("create"))?;
    if !resp.status().is_success() {
        return Err(http_err("Drive create_multipart", resp).await);
    }
    let v: serde_json::Value = resp.json().await.map_err(parse_err("create"))?;
    Ok(v.get("id")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string())
}

async fn http_update_media(
    client: &reqwest::Client,
    token: &str,
    file_id: &str,
    content: &[u8],
) -> Result<()> {
    let resp = client
        .patch(format!("{UPLOAD_BASE}/files/{file_id}"))
        .bearer_auth(token)
        .query(&[("uploadType", "media")])
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(content.to_vec())
        .send()
        .await
        .map_err(net_err("update"))?;
    if !resp.status().is_success() {
        return Err(http_err("Drive update_media", resp).await);
    }
    Ok(())
}

async fn http_delete(client: &reqwest::Client, token: &str, file_id: &str) -> Result<()> {
    let resp = client
        .delete(format!("{DRIVE_BASE}/files/{file_id}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(net_err("delete"))?;
    if !resp.status().is_success() && resp.status().as_u16() != 404 {
        return Err(http_err("Drive delete", resp).await);
    }
    Ok(())
}

// ─────────────── Error helpers ───────────────

fn net_err(_stage: &'static str) -> impl Fn(reqwest::Error) -> Error {
    // reqwest::Error 直接走 #[from]，stage 体现在调用栈的 chain 里足够定位
    Error::from
}

fn parse_err(_stage: &'static str) -> impl Fn(reqwest::Error) -> Error {
    Error::from
}

async fn http_err(stage: &'static str, resp: reqwest::Response) -> Error {
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if status == 403 && body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") {
        // 显式 variant，让上层 push/pull 能 match 然后归类成"需要重新登录"
        return Error::DriveScopeInsufficient;
    }
    Error::DriveHttp {
        stage,
        status,
        body,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::repo::test_util::fresh_test_pool;

    fn oauth(operation: &'static str, status: u16) -> Error {
        Error::OAuthHttp {
            operation,
            status,
            body: String::new(),
        }
    }

    /// 游标的名字钉死：老用户的数据库里存的就是这些，改一个就找不到原来那一行。
    #[test]
    fn pull_cursor_names_never_change() {
        use Dataset::{AiSummaries, Chat, Core, Memory, SiteRules, SuperCategories, Version};
        assert_eq!(
            [
                Version,
                Core,
                SiteRules,
                SuperCategories,
                AiSummaries,
                Chat,
                Memory
            ]
            .map(pull_cursor_name),
            [
                "pull.version",
                "drive_files",
                "pull.site_rules",
                "pull.super_categories",
                "pull.ai_summaries",
                "pull.chat",
                "pull.memory"
            ]
        );
    }

    /// Core 的 b 重新上传过，还没处理完。SiteRules 的游标更早，所以旧的 a 也列了出来：
    /// 能移到的时间只有 a 的，但 Core 的游标不能退回去。b 处理完以后才往后移。
    #[tokio::test]
    async fn the_cursor_never_moves_back_when_another_dataset_is_behind() {
        let pool = fresh_test_pool().await;
        let drive = DriveClient::with_fake_drive(Default::default(), pool.clone());
        let file = |name: &str, time: &str| FileMeta {
            id: name.to_string(),
            name: name.to_string(),
            modified_time: time.to_string(),
            push_count: None,
            size: None,
        };
        let files = vec![
            file("device.a.categories.json", "2026-05-15T10:01:00Z"),
            file("device.b.categories.json", "2026-05-15T10:03:00Z"),
        ];
        let core_cursor = "2026-05-15T10:02:00Z";
        sync_cursor::write(&pool, "drive_files", core_cursor)
            .await
            .unwrap();
        let cursors = [
            (Dataset::Core, core_cursor.to_string()),
            (Dataset::SiteRules, "2026-05-15T10:00:00Z".to_string()),
        ];
        let (_, mut progress) = RoundProgress::start(files, &cursors);
        assert_eq!(
            progress.handled_until(Dataset::Core),
            Some("2026-05-15T10:01:00Z")
        );

        drive
            .advance_cursor(Dataset::Core, &progress)
            .await
            .unwrap();
        let cursor = sync_cursor::read(&pool, "drive_files").await.unwrap();
        assert_eq!(cursor.as_deref(), Some(core_cursor));

        progress.mark_handled("device.b.categories.json");
        drive
            .advance_cursor(Dataset::Core, &progress)
            .await
            .unwrap();
        let cursor = sync_cursor::read(&pool, "drive_files").await.unwrap();
        assert_eq!(cursor.as_deref(), Some("2026-05-15T10:03:00Z"));
    }

    /// 要用户重新登录的只有三种：refresh 被 Google 拒（400 / 401）、本地解不开密、
    /// 权限不够。其余的，包括第一次换 token 时的 401 和 Drive 的 500，都等下一轮重试。
    #[test]
    fn failure_kind_asks_to_sign_in_only_for_a_dead_credential() {
        use FailureKind::{CredentialInvalid, Transient};
        assert_eq!(failure_kind(&oauth("refresh", 400)), CredentialInvalid);
        assert_eq!(failure_kind(&oauth("refresh", 401)), CredentialInvalid);
        assert_eq!(
            failure_kind(&Error::Crypto("aes decrypt")),
            CredentialInvalid
        );
        assert_eq!(
            failure_kind(&Error::DriveScopeInsufficient),
            CredentialInvalid
        );
        assert_eq!(failure_kind(&oauth("token", 401)), Transient);
        assert_eq!(failure_kind(&oauth("refresh", 500)), Transient);
        let drive_500 = Error::DriveHttp {
            stage: "Drive list",
            status: 500,
            body: String::new(),
        };
        assert_eq!(failure_kind(&drive_500), Transient);
    }

    /// 软件开着的时候换了代理，后面的请求要走新的。代理用环境变量换，整个进程都会受影响，
    /// 所以放到单独的子进程里跑。
    #[test]
    fn drive_follows_a_proxy_change() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "--ignored",
            "sync::cloud::drive::tests::proxy_change_in_its_own_process",
        ]);
        for name in ["ALL_PROXY", "HTTPS_PROXY", "NO_PROXY"] {
            child.env_remove(name).env_remove(name.to_lowercase());
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
    }

    /// 两个假代理都在本机，对每个连接回 502，所以请求到不了 Google。
    #[tokio::test]
    #[ignore = "由 drive_follows_a_proxy_change 在子进程里跑"]
    async fn proxy_change_in_its_own_process() {
        let (old_proxy, old_hits) = fake_proxy().await;
        let (new_proxy, new_hits) = fake_proxy().await;
        let hits = || {
            (
                old_hits.load(Ordering::SeqCst),
                new_hits.load(Ordering::SeqCst),
            )
        };
        std::env::set_var("HTTPS_PROXY", &old_proxy);
        let server = DriveClient::new(fresh_test_pool().await).server;

        assert!(server.download("token", "id").await.is_err());
        assert_eq!(hits(), (1, 0));

        std::env::set_var("HTTPS_PROXY", &new_proxy);
        assert!(server.list("token", "").await.is_err());
        assert!(server.download("token", "id").await.is_err());
        assert!(server.upsert_by_name("token", "name", b"").await.is_err());
        assert!(server.delete("token", "id").await.is_err());
        assert_eq!(hits(), (1, 4), "（旧代理，新代理）收到的连接数");
    }

    /// 返回代理的地址，和它收到的、要连 Google 的连接数。
    async fn fake_proxy() -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let len = stream.read(&mut request).await.unwrap();
                if request[..len].starts_with(b"CONNECT www.googleapis.com:443") {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let reply = b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n";
                stream.write_all(reply).await.unwrap();
            }
        });
        (url, hits)
    }
}
