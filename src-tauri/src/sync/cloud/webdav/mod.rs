//! The WebDAV backend (ADR-0007, ADR-0008). [`WebDavClient`] is what the
//! engine sees: it reads the peers' manifests to find changes, downloads and
//! deletes. Its names in `sync_cursor` all start with `webdav.<host>.`
//! (ADR-0011 §3). The bookmarks and the changes not yet written into the
//! manifest file are its own; the engine never reads them.

pub(crate) mod account_hash;
mod dav;
#[cfg(test)]
mod fake;
pub mod layout;
mod list;
mod manifest;
mod propfind;
mod upload;

#[cfg(test)]
pub(crate) use fake::{Answer, Call, FakeDav};

use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use tokio::sync::Mutex;

use account_hash::cursor_name_prefix;
use dav::{Dav, HttpDav};

use crate::error::{Error, Result};
use crate::storage::{DbPool, SqliteResultExt};
use crate::sync::cloud::FailureKind;
use crate::sync::file_name::Dataset;
use crate::sync::local_key::{aes_decrypt, derive_master_key};

/// WebDAV Server only provides modification times with second precision (ADR-0007 §4).
const TIME_PRECISION: Duration = Duration::from_secs(1);

/// Sync interval (ADR-0007 §3): Nutstore limits
/// the number of requests, both push and pull are 5 minutes.
const PUSH_INTERVAL: Duration = Duration::from_secs(300);
const PULL_INTERVAL: Duration = Duration::from_secs(300);

/// How a file already on the server is replaced so that other devices never
/// read half of it. Servers differ here (ADR-0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UploadMethod {
    /// `PUT` straight onto the file name. Nutstore swaps a file in only after
    /// the whole body has arrived, and its `MOVE` refuses to overwrite.
    DirectPut,
    /// `PUT` to a `.tmp-` name, then `MOVE` onto the file name. For servers
    /// whose `PUT` can leave a half-written file behind, such as Nextcloud.
    TempThenMove,
}

/// Nutstore's WebDAV host.
const NUTSTORE_HOST: &str = "dav.jianguoyun.com";

/// The upload method a server needs, told by its host.
fn upload_method_for(host: &str) -> UploadMethod {
    if host == NUTSTORE_HOST {
        UploadMethod::DirectPut
    } else {
        UploadMethod::TempThenMove
    }
}

/// Checks, before connecting, that the sync root exists for this user name and
/// password, and creates it if it is missing.
///
/// # Errors
///
/// - [`Error::WebDavHttp`] with status 401: the user name or password is wrong.
/// - [`Error::WebDavCannotCreateFolder`]: the server does not create a folder at
///   this address.
pub(crate) async fn prepare_sync_root(server_url: &str, user: &str, password: &str) -> Result<()> {
    let http = HttpDav::new(server_url)?;
    http.set_credentials(user.to_string(), password.to_string());
    Dav::Http(http).ensure_root().await
}

/// The WebDAV backend. `pool` serves two purposes: reading the credentials from
/// `auth_state` at the start of each round, and reading and writing this
/// device's own rows in `sync_cursor` — its progress on each peer's manifest
/// (`peer.*`), pending changes not yet written into its own manifest
/// (`pending`), and the push count used for its last manifest (`push_count`).
pub(crate) struct WebDavClient {
    dav: Dav,
    upload_method: UploadMethod,
    pool: DbPool,
    self_id: String,
    /// The prefix of this server's names in `sync_cursor`, e.g.,
    /// `webdav.dav.jianguoyun.com.`.
    name_prefix: String,
    /// When the last manifest upload attempt ended. A failed attempt counts: the
    /// server may have written the file and only the response was lost.
    last_manifest_attempt: Mutex<Option<Instant>>,
}

impl WebDavClient {
    pub(crate) fn new(
        dav: Dav,
        upload_method: UploadMethod,
        pool: DbPool,
        self_id: String,
        name_prefix: String,
    ) -> Self {
        Self {
            dav,
            upload_method,
            pool,
            self_id,
            name_prefix,
            last_manifest_attempt: Mutex::new(None),
        }
    }

    /// 测试用：连假服务器，按通用服务器的做法上传。几台设备传同一个 `dav`，就是共用
    /// 一个服务器。
    #[cfg(test)]
    pub(crate) fn with_fake_server(
        dav: std::sync::Arc<FakeDav>,
        pool: DbPool,
        self_id: String,
    ) -> Self {
        Self::new(
            Dav::Fake(dav),
            UploadMethod::TempThenMove,
            pool,
            self_id,
            "webdav.fake.".into(),
        )
    }

    pub(crate) fn connect(server_url: &str, pool: DbPool, self_id: String) -> Result<Self> {
        let http = HttpDav::new(server_url)?;
        let upload_method = upload_method_for(http.host());
        let name_prefix = cursor_name_prefix(server_url)?;
        Ok(Self::new(
            Dav::Http(http),
            upload_method,
            pool,
            self_id,
            name_prefix,
        ))
    }

    /// Reads the saved user name and password, so that later requests to the
    /// server carry them.
    ///
    /// Also builds a new HTTP client, so that those requests use the current
    /// system proxy.
    ///
    /// Returns `false` when either one is not saved.
    ///
    /// # Errors
    ///
    /// The saved password cannot be decrypted, for example because the local key
    /// has changed (the database was copied to another machine, or the system was
    /// reinstalled): [`Error::Crypto`]
    pub(crate) async fn ensure_credential(&self) -> Result<bool> {
        let Some((user, password_enc)) = read_credentials(&self.pool).await? else {
            return Ok(false);
        };
        let password = aes_decrypt(&derive_master_key()?, &password_enc)?;
        let password = String::from_utf8(password)
            .map_err(|_| Error::Crypto("webdav password utf-8 decode"))?;
        self.dav.set_credentials(user, password);
        self.dav.renew_client();
        Ok(true)
    }

    pub(crate) fn push_interval(&self) -> Duration {
        PUSH_INTERVAL
    }

    pub(crate) fn pull_interval(&self) -> Duration {
        PULL_INTERVAL
    }

    pub(crate) fn failure_kind(&self, e: &Error) -> FailureKind {
        match e {
            // The saved password does not decrypt: the local key has changed (the
            // database was copied to another machine, or the system was
            // reinstalled). Entering the password again is the only way out.
            Error::Crypto(_) => FailureKind::CredentialInvalid,
            _ => dav::failure_kind(e),
        }
    }

    pub(crate) fn push_fingerprint_name(&self, dataset: Dataset) -> String {
        format!("{}push.{}", self.name_prefix, dataset.name())
    }

    pub(crate) fn version_fingerprint_name(&self) -> String {
        format!("{}push.version", self.name_prefix)
    }

    pub(crate) async fn download(&self, file_id: &str) -> Result<Option<Vec<u8>>> {
        self.dav.read(file_id).await
    }
}

// ─────────────── Credentials in auth_state ───────────────

/// The user name and the encrypted password (ADR-0011 §4). Signed in only when
/// both are there.
async fn read_credentials(pool: &DbPool) -> Result<Option<(String, Vec<u8>)>> {
    let credentials: Option<(Option<String>, Option<Vec<u8>>)> = pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT webdav_user, webdav_password_enc FROM auth_state WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()
        })
        .await?;
    Ok(match credentials {
        Some((Some(user), Some(password_enc))) => Some((user, password_enc)),
        _ => None,
    })
}

/// 测试用：存下用户名和用本机密钥加密的密码，下一次 `ensure_credential` 就会读到。
#[cfg(test)]
pub(crate) async fn save_test_credentials(pool: &DbPool, user: &str, password: &str) {
    let key = derive_master_key().unwrap();
    let password_enc = crate::sync::local_key::aes_encrypt(&key, password.as_bytes()).unwrap();
    let user = user.to_string();
    pool.0
        .call(move |conn| {
            conn.execute(
                "UPDATE auth_state SET webdav_user = ?1, webdav_password_enc = ?2 WHERE id = 1",
                rusqlite::params![user, password_enc],
            )
            .db()?;
            Ok(())
        })
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::dav::DavOps;
    use super::fake::FakeDav;
    use super::manifest::{manifest_path, Manifest};
    use super::*;
    use crate::repo::test_util::fresh_test_pool;
    use crate::sync::cloud::test_util::{run_in_own_process, FakeProxy};
    use crate::sync::cloud::FileMeta;

    pub(super) async fn client(dav: &Arc<FakeDav>) -> WebDavClient {
        WebDavClient::with_fake_server(dav.clone(), fresh_test_pool().await, "me".into())
    }

    /// 只跑核心数据集的一轮拉取，列出要处理的文件。
    pub(super) async fn list_core(client: &WebDavClient) -> Vec<FileMeta> {
        client.list(&[Dataset::Core]).await.unwrap()
    }

    /// 把这些文件都标成处理完了。
    pub(super) async fn mark_all(client: &WebDavClient, files: &[FileMeta]) {
        for file in files {
            client.mark_handled(file).await.unwrap();
        }
    }

    pub(super) async fn seed_manifest(
        dav: &FakeDav,
        device: &str,
        files: &[(&str, u64)],
    ) -> String {
        let mut m = Manifest::new();
        for (f, n) in files {
            m.files.insert((*f).to_string(), *n);
        }
        dav.seed_file(&manifest_path(device), &m.to_bytes().unwrap())
            .await
    }

    pub(super) async fn cloud_manifest(dav: &FakeDav, device: &str) -> Manifest {
        Manifest::parse(&dav.file(&manifest_path(device)).await.unwrap()).unwrap()
    }

    /// 推送和拉取都是 5 分钟一次：坚果云限制请求次数（ADR-0007 §3）。
    #[tokio::test]
    async fn push_and_pull_run_every_five_minutes() {
        let client = client(&Arc::new(FakeDav::new())).await;
        let five_minutes = Duration::from_secs(5 * 60);
        assert_eq!(client.push_interval(), five_minutes);
        assert_eq!(client.pull_interval(), five_minutes);
    }

    // ───── 登录 ─────

    /// 没存密码：已经退出，这一轮不同步。
    #[tokio::test]
    async fn no_saved_password_means_signed_out() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        assert!(!client.ensure_credential().await.unwrap());
    }

    /// 存着能解开的密码：解出来的用户名和密码交给这一轮的请求。
    #[tokio::test]
    async fn saved_credentials_reach_the_requests() {
        let client = WebDavClient::connect(
            "https://dav.jianguoyun.com/dav/",
            fresh_test_pool().await,
            "me".into(),
        )
        .unwrap();
        save_test_credentials(&client.pool, "you@example.com", "app-password").await;
        assert!(client.ensure_credential().await.unwrap());
        let Dav::Http(http) = &client.dav else {
            panic!("connect builds an HTTP client");
        };
        assert_eq!(
            http.credentials(),
            ("you@example.com".to_string(), "app-password".to_string())
        );
    }

    /// 软件开着的时候换了代理，下一轮同步的请求要走新的。代理用环境变量换，整个进程都会受
    /// 影响，所以放到单独的子进程里跑。
    #[test]
    fn webdav_follows_a_proxy_change() {
        run_in_own_process("sync::cloud::webdav::tests::proxy_change_in_its_own_process");
    }

    #[tokio::test]
    #[ignore = "由 webdav_follows_a_proxy_change 在子进程里跑"]
    async fn proxy_change_in_its_own_process() {
        let old_proxy = FakeProxy::start("dav.example.com").await;
        let new_proxy = FakeProxy::start("dav.example.com").await;
        let hits = || (old_proxy.hits(), new_proxy.hits());
        std::env::set_var("HTTPS_PROXY", &old_proxy.url);
        let pool = fresh_test_pool().await;
        save_test_credentials(&pool, "me", "app-password").await;
        let client =
            WebDavClient::connect("https://dav.example.com/dav/", pool, "me".into()).unwrap();

        assert!(client.ensure_credential().await.unwrap());
        assert!(client.download("a/categories.json").await.is_err());
        assert_eq!(hits(), (1, 0));

        std::env::set_var("HTTPS_PROXY", &new_proxy.url);
        assert!(client.ensure_credential().await.unwrap());
        assert!(client.dav.list_root().await.is_err());
        assert!(client.download("a/categories.json").await.is_err());
        let name = "device.me.categories.json";
        assert!(client.upsert_by_name(name, b"{}").await.is_err());
        assert!(client.delete("me/categories.json").await.is_err());
        assert_eq!(hits(), (1, 4), "（旧代理，新代理）收到的连接数");
    }

    /// 密码是别的机器的密钥加密的（库被拷了过来）：解不开，报凭证失效，让用户重新填。
    #[tokio::test]
    async fn a_password_encrypted_elsewhere_is_a_dead_credential() {
        let dav = Arc::new(FakeDav::new());
        let client = client(&dav).await;
        let encrypted_elsewhere =
            crate::sync::local_key::aes_encrypt(&[9; 32], b"app-password").unwrap();
        client
            .pool
            .0
            .call(move |conn| {
                conn.execute(
                    "UPDATE auth_state SET webdav_user = 'me', webdav_password_enc = ?1
                      WHERE id = 1",
                    [encrypted_elsewhere],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();

        let err = client.ensure_credential().await.unwrap_err();
        assert_eq!(client.failure_kind(&err), FailureKind::CredentialInvalid);
    }

    /// connect 按用户填的地址定上传方式：坚果云直接 PUT，其他一律临时名加 MOVE。
    #[tokio::test]
    async fn connect_picks_the_upload_method_from_the_address() {
        let pool = fresh_test_pool().await;
        let nutstore =
            WebDavClient::connect("https://dav.jianguoyun.com/dav/", pool.clone(), "me".into())
                .unwrap();
        assert_eq!(nutstore.upload_method, UploadMethod::DirectPut);
        let other = WebDavClient::connect(
            "https://cloud.example.com/remote.php/dav/files/a/",
            pool,
            "me".into(),
        )
        .unwrap();
        assert_eq!(other.upload_method, UploadMethod::TempThenMove);
    }

    // ───── 真机探测 ─────
    //
    // 打真服务器，平时不跑：
    //   HINDSIGHT_WEBDAV_URL=https://dav.jianguoyun.com/dav/ \
    //   HINDSIGHT_WEBDAV_USER=<账号> HINDSIGHT_WEBDAV_PASSWORD=<应用密码> \
    //   cargo test webdav::tests::probe_ -- --ignored
    // 每次跑都在 `<地址>/hindsight-probe/` 下新建一个子目录，只在里面读写，跑完删掉子目录，
    // 不碰真的同步根目录。坚果云不许删 `/dav/` 下的顶层目录，`hindsight-probe/` 本身会留着，
    // 要删就在网页上删。

    fn probe_account() -> (String, String, String) {
        let var =
            |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("真机探测要先设环境变量 {k}"));
        (
            var("HINDSIGHT_WEBDAV_URL"),
            var("HINDSIGHT_WEBDAV_USER"),
            var("HINDSIGHT_WEBDAV_PASSWORD"),
        )
    }

    /// 这一次探测的目录 `<地址>/hindsight-probe/<name>-<毫秒时间戳>/`，新建、空的。返回它，
    /// 当作客户端的「用户填的地址」；同步根目录是它下面的 `hindsight/`，还不存在，跟新账号一样。
    async fn probe_setup(url: &str, name: &str, user: &str, pass: &str) -> String {
        let parent = format!("{}/hindsight-probe/", url.trim_end_matches('/'));
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let base = format!("{parent}{name}-{run}/");
        let mkcol = |dir: String| {
            reqwest::Client::new()
                .request(reqwest::Method::from_bytes(b"MKCOL").unwrap(), dir)
                .basic_auth(user, Some(pass))
                .send()
        };
        // 已经有了：坚果云回 201，别家回 405，都行
        let resp = mkcol(parent).await.unwrap();
        assert!(
            resp.status().is_success() || resp.status().as_u16() == 405,
            "建探测目录失败：{}",
            resp.status()
        );
        let resp = mkcol(base.clone()).await.unwrap();
        assert!(
            resp.status().is_success(),
            "建探测目录失败：{}",
            resp.status()
        );
        base
    }

    async fn probe_cleanup(base: &str, user: &str, pass: &str) {
        let _ = reqwest::Client::new()
            .delete(base)
            .basic_auth(user, Some(pass))
            .send()
            .await;
    }

    /// 服务器回的状态码；成功是 `None`，不是服务器回的错误直接失败。
    fn status_of<T>(r: Result<T>) -> Option<u16> {
        match r {
            Ok(_) => None,
            Err(Error::WebDavHttp { status, .. }) => Some(status),
            Err(e) => panic!("不是服务器回的状态码：{e}"),
        }
    }

    /// 假服务器照搬的规则，在真服务器上逐条核对：404 / 405 / 409、按这台服务器的上传方式
    /// 替换已有的文件、删不存在的算成功、`PROPFIND` 的 href 和时间格式。
    #[tokio::test]
    #[ignore = "打真服务器：要网络和三个环境变量"]
    async fn probe_real_server_follows_the_fake_servers_rules() {
        let (url, user, pass) = probe_account();
        let base = probe_setup(&url, "rules", &user, &pass).await;
        let dav = HttpDav::new(&base).unwrap();
        dav.set_credentials(user.clone(), pass.clone());

        // 新账号：根目录还不存在
        assert_eq!(status_of(dav.propfind("").await), Some(404));
        dav.mkcol("").await.unwrap();
        // 已有的目录再 MKCOL：RFC 4918 说回 405，坚果云回 201。客户端两种都当「已经有了」
        assert!(matches!(status_of(dav.mkcol("").await), None | Some(405)));

        // 父目录不存在：PUT 的标准回答是 409，飞牛回 403，旧的 Go 服务器回 404
        assert!(matches!(
            status_of(dav.put("a/b.json", b"x".to_vec()).await),
            Some(403 | 404 | 409)
        ));
        assert_eq!(status_of(dav.mkcol("a/b").await), Some(409));

        // 按这台服务器的上传方式替换已有的文件，读到的是新内容
        dav.mkcol("a").await.unwrap();
        dav.put("a/b.json", b"old".to_vec()).await.unwrap();
        match upload_method_for(dav.host()) {
            UploadMethod::DirectPut => dav.put("a/b.json", b"new".to_vec()).await.unwrap(),
            UploadMethod::TempThenMove => {
                dav.put("a/.tmp-b.json", b"new".to_vec()).await.unwrap();
                dav.mv("a/.tmp-b.json", "a/b.json").await.unwrap();
                assert_eq!(status_of(dav.get("a/.tmp-b.json").await), Some(404));
            }
        }
        assert_eq!(dav.get("a/b.json").await.unwrap(), b"new");
        // 删不存在的文件：客户端把 404 当成删成功，服务器回成功也行
        assert!(matches!(
            status_of(dav.delete("a/missing.json").await),
            None | Some(404)
        ));

        // 列根目录：只有文件，没有目录 `a`；名字带空格也还原得成相对路径，带秒级 UTC 时间
        dav.put("a b.json", b"{}".to_vec()).await.unwrap();
        let files = Dav::Http(dav).list_root().await.unwrap().unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["a b.json"]);
        let modified = files[0].modified.as_deref().expect("文件有修改时间");
        assert!(modified.ends_with('Z'), "{modified}");
        let t = chrono::DateTime::parse_from_rfc3339(modified).unwrap();
        let drift = chrono::Utc::now() - t.with_timezone(&chrono::Utc);
        assert!(
            drift.num_minutes().abs() < 10,
            "服务器时间差太多：{modified}"
        );

        probe_cleanup(&base, &user, &pass).await;
    }

    /// 连接：密码对就建好同步根目录，再连一次也通过；密码错了，服务器回 401。
    #[tokio::test]
    #[ignore = "打真服务器：要网络和三个环境变量"]
    async fn probe_connecting_creates_the_root_and_tells_a_wrong_password() {
        let (url, user, pass) = probe_account();
        let base = probe_setup(&url, "connect", &user, &pass).await;

        prepare_sync_root(&base, &user, &pass).await.unwrap();
        prepare_sync_root(&base, &user, &pass).await.unwrap();
        assert_eq!(
            status_of(prepare_sync_root(&base, &user, "wrong-password").await),
            Some(401)
        );

        probe_cleanup(&base, &user, &pass).await;
    }

    /// 地址里的文件夹不存在：连接时就报「建不了文件夹」，不等到上传。
    #[tokio::test]
    #[ignore = "打真服务器：要网络和三个环境变量"]
    async fn probe_connecting_fails_when_the_folder_in_the_address_is_missing() {
        let (url, user, pass) = probe_account();
        let base = probe_setup(&url, "missing", &user, &pass).await;

        let result = prepare_sync_root(&format!("{base}no/such/folder/"), &user, &pass).await;

        probe_cleanup(&base, &user, &pass).await;
        assert!(
            matches!(result, Err(Error::WebDavCannotCreateFolder { .. })),
            "{result:?}"
        );
    }

    /// 两台设备走真服务器，从新账号开始：A 上传、写 manifest 文件，B 列出来、下载；
    /// A 再改一次，B 拿到新内容。
    #[tokio::test]
    #[ignore = "打真服务器：要网络和三个环境变量"]
    async fn probe_two_clients_sync_through_the_real_server() {
        let (url, user, pass) = probe_account();
        let base = probe_setup(&url, "sync", &user, &pass).await;
        let signed_in = |id: &'static str| {
            let (base, user, pass) = (base.clone(), user.clone(), pass.clone());
            async move {
                let pool = fresh_test_pool().await;
                save_test_credentials(&pool, &user, &pass).await;
                let client = WebDavClient::connect(&base, pool, id.to_string()).unwrap();
                assert!(client.ensure_credential().await.unwrap());
                client
            }
        };
        let a = signed_in("probe-a").await;
        let b = signed_in("probe-b").await;

        assert!(list_core(&b).await.is_empty());
        a.upsert_by_name("device.probe-a.categories.json", b"[]")
            .await
            .unwrap();
        a.end_push_round().await.unwrap();

        let first = list_core(&b).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name, "device.probe-a.categories.json");
        assert_eq!(b.download(&first[0].id).await.unwrap().unwrap(), b"[]");
        mark_all(&b, &first).await;

        // 隔一秒以上再写，服务器时间才会不同
        tokio::time::sleep(Duration::from_millis(1100)).await;
        a.upsert_by_name("device.probe-a.categories.json", b"[1]")
            .await
            .unwrap();
        a.end_push_round().await.unwrap();

        let second = list_core(&b).await;
        assert_eq!(second.len(), 1);
        assert!(second[0].modified_time > first[0].modified_time);
        assert_eq!(b.download(&second[0].id).await.unwrap().unwrap(), b"[1]");

        probe_cleanup(&base, &user, &pass).await;
    }

    // ─────────────── #280：服务器限流时回什么 ───────────────

    /// 一次请求的结果和引擎对它的归类：成功；服务器回的状态码加响应体开头；或者不是
    /// 服务器回的错误（超时、连接断开）。归成 `Transient` 的失败，outbox 行会加一次重试。
    fn outcome<T>(r: &Result<T>) -> String {
        match r {
            Ok(_) => "ok".to_string(),
            Err(e) => {
                let kind = super::dav::failure_kind(e);
                match e {
                    Error::WebDavHttp { status, body, .. } => {
                        let head: String = body.chars().take(300).collect();
                        format!("HTTP {status} → {kind:?}  body: {head:?}")
                    }
                    other => format!("不是状态码 → {kind:?}  {other:?}"),
                }
            }
        }
    }

    /// 跑一次请求，打印结果和耗时。
    async fn timed<T>(label: &str, request: impl std::future::Future<Output = Result<T>>) {
        let started = Instant::now();
        let r = request.await;
        println!(
            "{label}: {}  ({:.1}s)",
            outcome(&r),
            started.elapsed().as_secs_f64()
        );
    }

    /// 把账号打到被限流，记下封锁期间 push 和 pull 用到的每种请求回什么、引擎归成哪一类。
    /// 只打印，不断言：要看的就是服务器实际的回应。跑完这个账号的 WebDAV 会被封一段时间。
    ///   cargo test webdav::tests::probe_what_a_blocked -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "打真服务器：会触发限流，账号的 WebDAV 要被封一段时间"]
    async fn probe_what_a_blocked_server_answers() {
        const KB: usize = 1024;
        const MB: usize = 1024 * KB;
        /// 连续请求的上限：到这个数还没被封就停。
        const FLOOD_MAX: u32 = 2000;
        let body = |bytes: usize| vec![b'x'; bytes];

        let (url, user, pass) = probe_account();
        let base = probe_setup(&url, "blocked", &user, &pass).await;
        println!("[probe] base: {base}");
        let dav = HttpDav::new(&base).unwrap();
        dav.set_credentials(user.clone(), pass.clone());

        // 封锁之前：各种大小的上传正常时的结果和耗时
        dav.mkcol("").await.unwrap();
        dav.mkcol("dir").await.unwrap();
        dav.put("seed.json", body(KB)).await.unwrap();
        for (name, size) in [("0B", 0), ("300KB", 300 * KB), ("1MB", MB), ("8MB", 8 * MB)] {
            let path = format!("before-{name}.bin");
            timed(&format!("[before] put {name}"), dav.put(&path, body(size))).await;
        }

        // 连续列目录，直到第一个失败
        let started = Instant::now();
        let mut blocked = false;
        for n in 1..=FLOOD_MAX {
            let r = dav.propfind("").await;
            if r.is_err() {
                println!(
                    "[flood] request {n} failed after {:.0}s: {}",
                    started.elapsed().as_secs_f64(),
                    outcome(&r)
                );
                blocked = true;
                break;
            }
            if n % 100 == 0 {
                println!(
                    "[flood] {n} requests ok, {:.0}s",
                    started.elapsed().as_secs_f64()
                );
            }
        }
        if !blocked {
            println!("[flood] {FLOOD_MAX} requests and no block");
            probe_cleanup(&base, &user, &pass).await;
            return;
        }

        // 封锁期间：每种请求
        timed("[blocked] propfind", dav.propfind("")).await;
        timed("[blocked] get", dav.get("seed.json")).await;
        timed("[blocked] put new 1KB", dav.put("new.json", body(KB))).await;
        timed(
            "[blocked] put overwrite 1KB",
            dav.put("seed.json", body(KB)),
        )
        .await;
        for i in 1..=3 {
            let path = format!("blocked-300KB-{i}.bin");
            timed("[blocked] put new 300KB", dav.put(&path, body(300 * KB))).await;
        }
        timed(
            "[blocked] put new 1MB",
            dav.put("blocked-1MB.bin", body(MB)),
        )
        .await;
        timed(
            "[blocked] put new 8MB",
            dav.put("blocked-8MB.bin", body(8 * MB)),
        )
        .await;
        timed(
            "[blocked] put, parent missing",
            dav.put("nodir/f.json", body(KB)),
        )
        .await;
        timed("[blocked] mkcol new", dav.mkcol("dir2")).await;
        timed("[blocked] mkcol existing", dav.mkcol("dir")).await;
        timed("[blocked] mkcol, parent missing", dav.mkcol("nodir/sub")).await;
        timed("[blocked] delete", dav.delete("before-0B.bin")).await;

        // 封锁期间：push 上传一个文件、pull 列一次的整条路径
        let pool = fresh_test_pool().await;
        save_test_credentials(&pool, &user, &pass).await;
        let client = WebDavClient::connect(&base, pool, "probe-a".to_string()).unwrap();
        assert!(client.ensure_credential().await.unwrap());
        timed(
            "[blocked] push: upsert_by_name, day file",
            client.upsert_by_name(
                "device.probe-a.activities.2026-11-12.ndjson",
                &body(300 * KB),
            ),
        )
        .await;
        timed("[blocked] pull: list", client.list(&[Dataset::Core])).await;
        println!("[probe] done; the probe directory stays until the block lifts: {base}");
    }

    /// 封锁什么时候解除：每两分钟列一次探测目录，到不再失败为止，最多一小时。设了
    /// `HINDSIGHT_PROBE_BASE`（上一个探测打印的目录）就在解除后把它删掉。
    ///   cargo test webdav::tests::probe_when_the_block -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "打真服务器：最多跑一小时"]
    async fn probe_when_the_block_lifts() {
        let (url, user, pass) = probe_account();
        // 探测目录下没有 `hindsight/`：没被封时列它回 404
        let parent = format!("{}/hindsight-probe/", url.trim_end_matches('/'));
        let dav = HttpDav::new(&parent).unwrap();
        dav.set_credentials(user.clone(), pass.clone());

        let started = Instant::now();
        for _ in 0..30 {
            let r = dav.propfind("").await;
            let minutes = started.elapsed().as_secs_f64() / 60.0;
            if matches!(r, Ok(_) | Err(Error::WebDavHttp { status: 404, .. })) {
                println!("[lift] {minutes:.0} min: not blocked");
                if let Ok(base) = std::env::var("HINDSIGHT_PROBE_BASE") {
                    probe_cleanup(&base, &user, &pass).await;
                    println!("[lift] removed {base}");
                }
                return;
            }
            println!("[lift] {minutes:.0} min: {}", outcome(&r));
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
        println!("[lift] still blocked after an hour");
    }
}
