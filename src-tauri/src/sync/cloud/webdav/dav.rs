//! The interface to a WebDAV server. Paths are relative to the sync root.

use std::borrow::Cow;
use std::future::Future;

use reqwest::header::CONTENT_TYPE;
use reqwest::Method;
use url::Url;

use super::propfind::{parse_multistatus, DavEntry};
use crate::error::{Error, Result};
use crate::sync::cloud::{http_client, FailureKind};

/// Name of the sync root directory on the server,
/// appended to the user-provided base URL.
const ROOT_DIR: &str = "hindsight/";

/// The server's raw answers: a failure is an [`Error::WebDavHttp`] with its
/// status code. [`Dav`] decides what each code means; other modules use only
/// [`Dav`].
pub(crate) trait DavOps: Send + Sync {
    /// List the contents of the specified directory (`Depth: 1`).
    /// `""` refers to the root directory. The returned `href` includes the server prefix and percent-encoding; stripping the prefix is the client's responsibility.
    fn propfind(&self, dir: &str) -> impl Future<Output = Result<Vec<DavEntry>>> + Send;
    fn get(&self, path: &str) -> impl Future<Output = Result<Vec<u8>>> + Send;
    fn put(&self, path: &str, body: Vec<u8>) -> impl Future<Output = Result<()>> + Send;
    /// move (rename) a file within the same server.
    /// If the target exists, it will be overwritten.
    fn mv(&self, from: &str, to: &str) -> impl Future<Output = Result<()>> + Send;
    /// Create a directory. Returns 405 if it already exists,
    /// 409 if the parent directory does not exist.
    /// The caller should handle these status codes, just like a real server would.
    fn mkcol(&self, dir: &str) -> impl Future<Output = Result<()>> + Send;
    /// Delete a file or directory. Returns 404 if it does not exist.
    /// The `path` of a directory must end with `/`: without it, nginx returns 409.
    fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send;
}

// ─────────────── HttpDav ───────────────

/// Parses the server address the user entered, e.g., `https://dav.jianguoyun.com/dav/`.
/// It must be HTTPS (ADR-0007).
pub(crate) fn parse_server_url(server_url: &str) -> Result<Url> {
    let url = Url::parse(server_url.trim())
        .map_err(|e| Error::InvalidInputDyn(format!("WebDAV URL is invalid: {e}")))?;
    if url.scheme() != "https" {
        return Err(Error::InvalidInputDyn("WebDAV URL must be https".into()));
    }
    Ok(url)
}

/// `PROPFIND`'s request body.
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:getlastmodified/><D:getcontentlength/><D:resourcetype/></D:prop></D:propfind>"#;

pub(crate) struct HttpDav {
    /// See [`Self::renew_client`].
    client: std::sync::Mutex<reqwest::Client>,
    /// URL of the sync root, ending with `/`,
    /// e.g., `https://dav.jianguoyun.com/dav/hindsight/`.
    root: Url,
    /// User name and password. `WebDavClient::ensure_credential` puts them here
    /// at the start of each round, read from `auth_state`; empty until then.
    credentials: std::sync::Mutex<(String, String)>,
}

impl HttpDav {
    /// `server_url` is the server address provided by the user (e.g., `https://dav.jianguoyun.com/dav/`),
    /// must be HTTPS (ADR-0007). The root directory is fixed as [`ROOT_DIR`].
    pub(crate) fn new(server_url: &str) -> Result<Self> {
        let mut base = parse_server_url(server_url)?;
        // `join` follows URL resolution rules: `…/dav` + `hindsight/` gives
        // `…/hindsight/`, because `dav` is taken as a file name and replaced;
        // only `…/dav/` + `hindsight/` gives `…/dav/hindsight/`. Users often
        // enter the address without the trailing slash.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let root = base
            .join(ROOT_DIR)
            .map_err(|e| Error::InvalidInputDyn(format!("WebDAV URL is invalid: {e}")))?;
        Ok(Self {
            client: std::sync::Mutex::new(http_client()),
            root,
            credentials: Default::default(),
        })
    }

    /// Builds a new HTTP client, so that later requests use the current system proxy.
    ///
    /// A client reads the system proxy only when it is built. Once at the start of each round is
    /// enough: the requests of a round share a client, and do not connect again for each file.
    pub(crate) fn renew_client(&self) {
        *self.client.lock().unwrap() = http_client();
    }

    fn client(&self) -> reqwest::Client {
        self.client.lock().unwrap().clone()
    }

    pub(crate) fn set_credentials(&self, user: String, password: String) {
        *self.credentials.lock().unwrap() = (user, password);
    }

    #[cfg(test)]
    pub(crate) fn credentials(&self) -> (String, String) {
        self.credentials.lock().unwrap().clone()
    }

    /// The server's host name, such as `dav.jianguoyun.com`.
    pub(crate) fn host(&self) -> &str {
        self.root.host_str().unwrap_or("")
    }

    /// relative file path → absolute URL.
    fn file_path_to_url(&self, path: &str) -> Result<Url> {
        let path = path.trim_start_matches('/');
        let encoded: Vec<Cow<str>> = path.split('/').map(urlencoding::encode).collect();
        self.root
            .join(&encoded.join("/"))
            .map_err(|e| Error::InvalidInputDyn(format!("WebDAV path is invalid {path}：{e}")))
    }

    /// relative directory path → absolute URL ending with `/`.
    /// `""` is the root itself.
    fn dir_path_to_url(&self, dir: &str) -> Result<Url> {
        let dir = dir.trim_matches('/');
        if dir.is_empty() {
            Ok(self.root.clone())
        } else {
            self.file_path_to_url(&format!("{dir}/"))
        }
    }

    /// Sends the request with Basic auth. A non-2xx status becomes
    /// [`Error::WebDavHttp`]; 207 Multi-Status counts as 2xx.
    async fn send(
        &self,
        stage: &'static str,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let (user, password) = self.credentials.lock().unwrap().clone();
        let resp = req.basic_auth(user, Some(password)).send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Err(Error::WebDavHttp {
            stage,
            status,
            body,
        })
    }
}

impl DavOps for HttpDav {
    async fn propfind(&self, dir: &str) -> Result<Vec<DavEntry>> {
        let req = self
            .client()
            .request(
                Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid method"),
                self.dir_path_to_url(dir)?,
            )
            .header("Depth", "1")
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND_BODY);
        let resp = self.send("propfind", req).await?;
        let bytes = resp.bytes().await?;
        parse_multistatus(&bytes)
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>> {
        let req = self.client().get(self.file_path_to_url(path)?);
        let resp = self.send("get", req).await?;
        Ok(resp.bytes().await?.to_vec())
    }

    async fn put(&self, path: &str, body: Vec<u8>) -> Result<()> {
        let req = self
            .client()
            .put(self.file_path_to_url(path)?)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(body);
        self.send("put", req).await?;
        Ok(())
    }

    async fn mv(&self, from: &str, to: &str) -> Result<()> {
        let req = self
            .client()
            .request(
                Method::from_bytes(b"MOVE").expect("MOVE is a valid method"),
                self.file_path_to_url(from)?,
            )
            .header("Destination", self.file_path_to_url(to)?.as_str())
            .header("Overwrite", "T");
        self.send("move", req).await?;
        Ok(())
    }

    async fn mkcol(&self, dir: &str) -> Result<()> {
        let req = self.client().request(
            Method::from_bytes(b"MKCOL").expect("MKCOL is a valid method"),
            self.dir_path_to_url(dir)?,
        );
        self.send("mkcol", req).await?;
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let req = self.client().delete(self.file_path_to_url(path)?);
        self.send("delete", req).await?;
        Ok(())
    }
}

// ─────────────── Dav ───────────────

/// Sends WebDAV requests and interprets the response status codes.
///
/// An enum rather than a generic, because `CloudBackend` needs a concrete type and
/// end-to-end tests share one fake server between two devices.
pub(crate) enum Dav {
    Http(HttpDav),
    #[cfg(test)]
    Fake(std::sync::Arc<super::fake::FakeDav>),
}

impl Dav {
    /// Sets the user name and password for this round. The fake server does not
    /// check them.
    pub(crate) fn set_credentials(&self, user: String, password: String) {
        match self {
            Dav::Http(d) => d.set_credentials(user, password),
            #[cfg(test)]
            Dav::Fake(_) => {}
        }
    }

    /// See [`HttpDav::renew_client`]. The fake server does not use the network.
    pub(crate) fn renew_client(&self) {
        match self {
            Dav::Http(d) => d.renew_client(),
            #[cfg(test)]
            Dav::Fake(_) => {}
        }
    }

    /// Lists the files in the sync root, excluding subdirectories.
    /// `None` means the root does not exist yet: no device has uploaded anything.
    pub(crate) async fn list_root(&self) -> Result<Option<Vec<RootFile>>> {
        let Some(entries) = none_if_missing(self.propfind("").await)? else {
            return Ok(None);
        };
        let files = entries
            .into_iter()
            .filter(|entry| !entry.is_dir)
            .filter_map(|entry| {
                Some(RootFile {
                    // The listing has one level, so the file name is the path
                    // relative to the sync root.
                    path: href_to_file_name(&entry.href)?,
                    modified: entry.modified,
                })
            })
            .collect();
        Ok(Some(files))
    }

    /// Checks that the sync root exists, and creates it if it is missing.
    ///
    /// # Errors
    ///
    /// [`Error::WebDavCannotCreateFolder`]: the server does not create a folder
    /// at the address the user entered.
    pub(crate) async fn ensure_root(&self) -> Result<()> {
        if self.list_root().await?.is_some() {
            return Ok(());
        }
        match self.mkcol("").await {
            // 405 has two meanings: another device has just created the root, or
            // folders are not allowed here (fnOS, when the address ends at the
            // port). Listing again tells which one it is.
            Err(Error::WebDavHttp { status: 405, .. }) => match self.list_root().await? {
                Some(_) => Ok(()),
                None => Err(Error::WebDavCannotCreateFolder { status: 405 }),
            },
            Err(ref e @ Error::WebDavHttp { status, .. }) if parent_may_be_missing(e) => {
                Err(Error::WebDavCannotCreateFolder { status })
            }
            result => result,
        }
    }

    /// Reads a whole file. `None` means the server answered that there is no such
    /// file. A failed connection or a timeout is an error, not `None`.
    pub(crate) async fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        none_if_missing(self.get(path).await)
    }

    /// Writes a file and replaces the old one if it exists. Creates the parent
    /// directories first if they are missing.
    pub(crate) async fn write(&self, path: &str, content: &[u8]) -> Result<()> {
        match self.put(path, content.to_vec()).await {
            Err(e) if parent_may_be_missing(&e) => {
                self.create_parents(path).await?;
                self.put(path, content.to_vec()).await
            }
            result => result,
        }
    }

    /// Renames a file and replaces the target if it exists. Nutstore does not allow
    /// the replacement and returns an error.
    pub(crate) async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.mv(from, to).await
    }

    /// Deletes a file. Succeeds even if the file does not exist.
    pub(crate) async fn delete_file(&self, path: &str) -> Result<()> {
        none_if_missing(self.delete(path).await).map(|_| ())
    }

    /// Deletes a directory and its contents. Succeeds even if the directory does
    /// not exist.
    pub(crate) async fn delete_dir(&self, dir: &str) -> Result<()> {
        none_if_missing(self.delete(&format!("{dir}/")).await).map(|_| ())
    }

    /// Creates parent directories for a given path, starting from the sync root.
    async fn create_parents(&self, path: &str) -> Result<()> {
        // The sync root first: on a new account it does not exist yet.
        self.create_dir("").await?;
        let parent = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        let mut dir = String::new();
        for segment in parent.split('/').filter(|s| !s.is_empty()) {
            dir = if dir.is_empty() {
                segment.to_string()
            } else {
                format!("{dir}/{segment}")
            };
            self.create_dir(&dir).await?;
        }
        Ok(())
    }

    async fn create_dir(&self, dir: &str) -> Result<()> {
        match self.mkcol(dir).await {
            // If the directory already exists (405), we skip it.
            Err(Error::WebDavHttp { status: 405, .. }) => Ok(()),
            result => result,
        }
    }
}

/// Whether a `PUT` or `MKCOL` may have failed because the parent directory does
/// not exist. The standard answer is 409, but fnOS returns 403
/// (siyuan-note/siyuan#12961), and the Go WebDAV library returned 404 before
/// May 2024.
fn parent_may_be_missing(e: &Error) -> bool {
    let status_fits = matches!(
        e,
        Error::WebDavHttp {
            status: 403 | 404 | 409,
            ..
        }
    );
    // An expired Nutstore account also returns 403. New directories do not help.
    status_fits && failure_kind(e) != FailureKind::AccountExpired
}

/// Converts a 404 error to `None`. Returns other errors unchanged.
fn none_if_missing<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::WebDavHttp { status: 404, .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A file in the sync root.
pub(crate) struct RootFile {
    /// Percent-decoded path relative to the sync root.
    pub path: String,
    /// The last modified time in RFC3339, or `None` if it is missing or invalid.
    pub modified: Option<String>,
}

/// Returns the last segment of an `href`, percent-decoded. Returns `None` if
/// decoding fails.
fn href_to_file_name(href: &str) -> Option<String> {
    let last_segment = href.rsplit('/').next()?;
    Some(urlencoding::decode(last_segment).ok()?.into_owned())
}

/// Classifies an error by its WebDAV status code.
pub(crate) fn failure_kind(e: &Error) -> FailureKind {
    match e {
        // WebDAV 401: the user name or app password is wrong or was revoked.
        // There is no refresh; the user has to enter it again (ADR-0007).
        Error::WebDavHttp { status: 401, .. } => FailureKind::CredentialInvalid,
        // 507: the cloud is out of space (ADR-0007 error table).
        Error::WebDavHttp { status: 507, .. } => FailureKind::OutOfSpace,
        // An expired Nutstore account answers PUT and DELETE with 403 and
        // AccountExpired in the body.
        Error::WebDavHttp {
            status: 403, body, ..
        } if body.contains("AccountExpired") => FailureKind::AccountExpired,
        Error::WebDavHttp {
            status: 429 | 503, ..
        } => FailureKind::ServerBusy,
        // Everything else is retried by the next tick.
        _ => FailureKind::Transient,
    }
}

impl DavOps for Dav {
    async fn propfind(&self, dir: &str) -> Result<Vec<DavEntry>> {
        match self {
            Dav::Http(d) => d.propfind(dir).await,
            #[cfg(test)]
            Dav::Fake(d) => d.propfind(dir).await,
        }
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>> {
        match self {
            Dav::Http(d) => d.get(path).await,
            #[cfg(test)]
            Dav::Fake(d) => d.get(path).await,
        }
    }

    async fn put(&self, path: &str, body: Vec<u8>) -> Result<()> {
        match self {
            Dav::Http(d) => d.put(path, body).await,
            #[cfg(test)]
            Dav::Fake(d) => d.put(path, body).await,
        }
    }

    async fn mv(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Dav::Http(d) => d.mv(from, to).await,
            #[cfg(test)]
            Dav::Fake(d) => d.mv(from, to).await,
        }
    }

    async fn mkcol(&self, dir: &str) -> Result<()> {
        match self {
            Dav::Http(d) => d.mkcol(dir).await,
            #[cfg(test)]
            Dav::Fake(d) => d.mkcol(dir).await,
        }
    }

    async fn delete(&self, path: &str) -> Result<()> {
        match self {
            Dav::Http(d) => d.delete(path).await,
            #[cfg(test)]
            Dav::Fake(d) => d.delete(path).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::sync::cloud::webdav::{Call, FakeDav};

    fn dav(base: &str) -> HttpDav {
        HttpDav::new(base).unwrap()
    }

    /// 根目录 = 用户地址 + `hindsight/`；用户地址没尾斜杠也一样。
    #[test]
    fn root_is_base_plus_hindsight() {
        assert_eq!(
            dav("https://dav.example.com/dav/").root.as_str(),
            "https://dav.example.com/dav/hindsight/"
        );
        assert_eq!(
            dav("https://dav.example.com/dav").root.as_str(),
            "https://dav.example.com/dav/hindsight/"
        );
    }

    /// 明文 HTTP 拒绝（ADR-0007）。
    #[test]
    fn plain_http_is_refused() {
        assert!(HttpDav::new("http://dav.example.com/dav/").is_err());
    }

    /// 相对路径逐段编码，目录 URL 带尾斜杠，空目录就是根。
    #[test]
    fn urls_are_built_under_root() {
        let d = dav("https://dav.example.com/dav/");
        assert_eq!(
            d.file_path_to_url("abc/activities/2026/2026-09-20.ndjson")
                .unwrap()
                .as_str(),
            "https://dav.example.com/dav/hindsight/abc/activities/2026/2026-09-20.ndjson"
        );
        assert_eq!(
            d.file_path_to_url("manifest.a b.json").unwrap().as_str(),
            "https://dav.example.com/dav/hindsight/manifest.a%20b.json"
        );
        assert_eq!(
            d.file_path_to_url("abc/activities/").unwrap().as_str(),
            "https://dav.example.com/dav/hindsight/abc/activities/"
        );
        assert_eq!(
            d.file_path_to_url("").unwrap().as_str(),
            "https://dav.example.com/dav/hindsight/"
        );
    }

    /// 只取最后一段，再解码；解码出来不是 UTF-8 的是 None。
    #[test]
    fn href_to_file_name_takes_the_last_segment() {
        assert_eq!(
            href_to_file_name("/dav/hindsight/manifest.abc.json").as_deref(),
            Some("manifest.abc.json")
        );
        assert_eq!(
            href_to_file_name("https://dav.example.com/dav/hindsight/a%20b.json").as_deref(),
            Some("a b.json")
        );
        assert_eq!(href_to_file_name("/dav/hindsight/%FF.json"), None);
    }

    /// 列根目录只给文件，路径相对根目录；根目录自己、子目录、子目录里的文件都不在里面。
    #[tokio::test]
    async fn list_root_returns_only_the_files_in_the_root() {
        let fake = FakeDav::new();
        let modified = fake.seed_file("manifest.abc.json", b"{}").await;
        fake.seed_file("abc/categories.json", b"[]").await;

        let files = Dav::Fake(Arc::new(fake)).list_root().await.unwrap();

        let listed: Vec<_> = files
            .unwrap()
            .into_iter()
            .map(|f| (f.path, f.modified))
            .collect();
        assert_eq!(listed, [("manifest.abc.json".into(), Some(modified))]);
    }

    /// 服务器在 `href` 前面加什么都不影响结果：用户填的地址里本来就有 `hindsight`、
    /// 主机名就叫 `hindsight`、反向代理去掉了一段路径。
    #[tokio::test]
    async fn list_root_does_not_depend_on_the_server_prefix() {
        for prefix in [
            "/dav/hindsight/",
            "/hindsight/",
            "/dav/hindsight/hindsight/",
            "/hindsight/dav/hindsight/",
            "https://hindsight/dav/hindsight/",
        ] {
            let fake = FakeDav::with_prefix(prefix);
            fake.seed_file("manifest.a b.json", b"{}").await;

            let files = Dav::Fake(Arc::new(fake)).list_root().await.unwrap();

            let paths: Vec<_> = files.unwrap().into_iter().map(|f| f.path).collect();
            assert_eq!(paths, ["manifest.a b.json"], "前缀 {prefix}");
        }
    }

    /// 401 是用户名或密码不对；507 是空间满；403 只有响应体里有 AccountExpired 才是账号
    /// 过期；429、503 是服务器忙。坚果云限流就回 503，响应体是 BlockedTemporarily。
    #[test]
    fn failure_kind_sorts_401_507_403_429_503() {
        let kind = |status, body: &str| {
            failure_kind(&Error::WebDavHttp {
                stage: "put",
                status,
                body: body.to_string(),
            })
        };
        assert_eq!(kind(401, ""), FailureKind::CredentialInvalid);
        assert_eq!(kind(507, ""), FailureKind::OutOfSpace);
        assert_eq!(
            kind(403, "<s:exception>AccountExpired</s:exception>"),
            FailureKind::AccountExpired
        );
        assert_eq!(kind(403, ""), FailureKind::Transient);
        assert_eq!(
            kind(403, "<s:exception>OperationNotAllowed</s:exception>"),
            FailureKind::Transient
        );
        assert_eq!(kind(429, ""), FailureKind::ServerBusy);
        assert_eq!(kind(503, ""), FailureKind::ServerBusy);
        assert_eq!(
            kind(
                503,
                "<s:exception>BlockedTemporarily</s:exception>\
                 <s:message>Too many requests are received recently</s:message>"
            ),
            FailureKind::ServerBusy
        );
    }

    // ─────────────── 真的发一次请求 ───────────────

    /// 本机服务器收到的一个请求。
    struct Request {
        /// 方法和路径，例如 `PUT /dav/hindsight/abc/meta.json`。
        target: String,
        /// 请求头，名字都转成小写。
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    async fn read_request(sock: &mut TcpStream) -> Request {
        let mut raw = Vec::new();
        let head_len = loop {
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            assert_ne!(sock.read_buf(&mut raw).await.unwrap(), 0, "请求头没发完");
        };
        let mut body = raw.split_off(head_len + 4);
        let head = String::from_utf8(raw).unwrap();
        let mut lines = head.trim_end().lines();
        let target = lines.next().unwrap().trim_end_matches(" HTTP/1.1").into();
        let headers: HashMap<String, String> = lines
            .map(|line| line.split_once(':').unwrap())
            .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
            .collect();
        let body_len = headers
            .get("content-length")
            .map_or(0, |n| n.parse().unwrap());
        while body.len() < body_len {
            assert_ne!(sock.read_buf(&mut body).await.unwrap(), 0, "正文没发完");
        }
        Request {
            target,
            headers,
            body,
        }
    }

    /// 在本机开一个服务器，只收一个请求，回 `status` 和 `body`，再把收到的请求交出来。
    /// 它是明文 HTTP，`HttpDav::new` 不收这种地址，所以根目录直接填进去。
    async fn serve_once(status: &str, body: &[u8]) -> (HttpDav, JoinHandle<Request>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut d = dav("https://dav.example.com/dav/");
        d.root = Url::parse(&format!("http://{addr}/dav/hindsight/")).unwrap();
        d.set_credentials("alice".into(), "secret".into());

        let mut reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        reply.extend_from_slice(body);
        let server = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("5 秒内没有收到请求")
                .unwrap();
            let request = read_request(&mut sock).await;
            sock.write_all(&reply).await.unwrap();
            request
        });
        (d, server)
    }

    /// 一轮里的请求共用一条连接：每个文件都重新连接的话，几百个文件会慢很多。服务器只收
    /// 一条连接，第二个请求要是另开一条就没人理，5 秒后超时。
    #[tokio::test]
    async fn requests_of_one_round_share_a_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut d = dav("https://dav.example.com/dav/");
        d.root = Url::parse(&format!("http://{addr}/dav/hindsight/")).unwrap();
        d.renew_client();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            for _ in 0..2 {
                read_request(&mut sock).await;
                let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                sock.write_all(reply).await.unwrap();
            }
            listener
        });

        for path in ["a.json", "b.json"] {
            let got = tokio::time::timeout(Duration::from_secs(5), d.get(path)).await;
            assert_eq!(got.expect("没有沿用上一条连接").unwrap(), b"ok");
        }
        server.await.unwrap();
    }

    /// 列目录只要一层，要的是修改时间、大小、是不是目录；207 的正文解析成条目。
    #[tokio::test]
    async fn propfind_asks_for_one_level_and_reads_the_listing() {
        let listing = r#"<D:multistatus xmlns:D="DAV:"><D:response>
            <D:href>/dav/hindsight/manifest.abc.json</D:href>
            <D:propstat><D:prop><D:getcontentlength>7</D:getcontentlength></D:prop></D:propstat>
            </D:response></D:multistatus>"#;
        let (d, server) = serve_once("207 Multi-Status", listing.as_bytes()).await;

        let entries = d.propfind("").await.unwrap();

        assert_eq!(
            entries,
            vec![DavEntry {
                href: "/dav/hindsight/manifest.abc.json".into(),
                is_dir: false,
                modified: None,
                size: Some(7),
            }]
        );
        let request = server.await.unwrap();
        assert_eq!(request.target, "PROPFIND /dav/hindsight/");
        assert_eq!(request.headers["depth"], "1");
        assert_eq!(
            request.headers["content-type"],
            "application/xml; charset=utf-8"
        );
        let asked = String::from_utf8(request.body).unwrap();
        for prop in ["getlastmodified", "getcontentlength", "resourcetype"] {
            assert!(asked.contains(&format!("<D:{prop}/>")), "没有要 {prop}");
        }
    }

    /// 下载回来的字节原样交出去，不当文字处理。
    #[tokio::test]
    async fn get_returns_the_bytes_untouched() {
        let content = [0u8, 0xff, b'\r', b'\n', 0x80];
        let (d, server) = serve_once("200 OK", &content).await;

        assert_eq!(d.get("abc/meta.json").await.unwrap(), content);

        let request = server.await.unwrap();
        assert_eq!(request.target, "GET /dav/hindsight/abc/meta.json");
    }

    /// 上传带着用户名和密码，字节原样发出去。
    #[tokio::test]
    async fn put_sends_the_bytes_with_the_credentials() {
        let content = vec![0u8, 0xff, b'\r', b'\n', 0x80];
        let (d, server) = serve_once("201 Created", b"").await;

        d.put("abc/meta.json", content.clone()).await.unwrap();

        let request = server.await.unwrap();
        assert_eq!(request.target, "PUT /dav/hindsight/abc/meta.json");
        assert_eq!(request.body, content);
        assert_eq!(request.headers["content-type"], "application/octet-stream");
        // alice:secret 的 base64
        assert_eq!(request.headers["authorization"], "Basic YWxpY2U6c2VjcmV0");
    }

    /// 改名的目标写成完整地址，已有的文件直接盖掉。
    #[tokio::test]
    async fn mv_sends_the_full_target_address_and_overwrites() {
        let (d, server) = serve_once("204 No Content", b"").await;
        let target = d.file_path_to_url("abc/meta.json").unwrap();

        d.mv("abc/.tmp-meta.json", "abc/meta.json").await.unwrap();

        let request = server.await.unwrap();
        assert_eq!(request.target, "MOVE /dav/hindsight/abc/.tmp-meta.json");
        assert_eq!(request.headers["destination"], target.as_str());
        assert_eq!(request.headers["overwrite"], "T");
    }

    /// 建目录的地址以 `/` 结尾，调用方没写也补上。
    #[tokio::test]
    async fn mkcol_address_ends_with_a_slash() {
        let (d, server) = serve_once("201 Created", b"").await;

        d.mkcol("abc/activities").await.unwrap();

        let request = server.await.unwrap();
        assert_eq!(request.target, "MKCOL /dav/hindsight/abc/activities/");
    }

    /// 删目录时结尾的 `/` 要留着：nginx 删不带斜杠的目录回 409。
    #[tokio::test]
    async fn delete_keeps_the_trailing_slash_of_a_directory() {
        let (d, server) = serve_once("204 No Content", b"").await;

        d.delete("abc/").await.unwrap();

        let request = server.await.unwrap();
        assert_eq!(request.target, "DELETE /dav/hindsight/abc/");
    }

    /// 要删的东西本来就没有，算删成功；别的失败照样报错。
    #[tokio::test]
    async fn delete_accepts_only_a_missing_target() {
        let (d, server) = serve_once("404 Not Found", b"").await;
        Dav::Http(d).delete_file("abc/meta.json").await.unwrap();
        server.await.unwrap();

        let (d, server) = serve_once("403 Forbidden", b"").await;
        assert!(matches!(
            Dav::Http(d).delete_file("abc/meta.json").await,
            Err(Error::WebDavHttp { status: 403, .. })
        ));
        server.await.unwrap();
    }

    /// 目录已经有了，算建成功；别的失败照样报错，比如空间满的 507 不能被后面的 409 盖住。
    #[tokio::test]
    async fn create_dir_accepts_only_an_existing_directory() {
        let (d, server) = serve_once("405 Method Not Allowed", b"").await;
        Dav::Http(d).create_dir("abc").await.unwrap();
        server.await.unwrap();

        let (d, server) = serve_once("507 Insufficient Storage", b"").await;
        assert!(matches!(
            Dav::Http(d).create_dir("abc").await,
            Err(Error::WebDavHttp { status: 507, .. })
        ));
        server.await.unwrap();
    }

    /// 新账号还没有同步根目录：连接时就建好。
    #[tokio::test]
    async fn connecting_creates_the_sync_root() {
        let fake = Arc::new(FakeDav::without_root());

        Dav::Fake(fake.clone()).ensure_root().await.unwrap();

        assert_eq!(
            fake.calls().await,
            vec![Call::Propfind("".into()), Call::Mkcol("".into())]
        );
        fake.propfind("").await.unwrap();
    }

    /// 同步根目录已经有了：只列一次，不发 `MKCOL`。
    #[tokio::test]
    async fn connecting_leaves_an_existing_sync_root_alone() {
        let fake = Arc::new(FakeDav::new());

        Dav::Fake(fake.clone()).ensure_root().await.unwrap();

        assert_eq!(fake.calls().await, vec![Call::Propfind("".into())]);
    }

    /// 地址下不许建文件夹：连接失败，不能等到上传时才一直重试。405 是飞牛的地址只填到端口，
    /// 403 是没有写权限，404 和 409 是地址里的文件夹不存在。
    #[tokio::test]
    async fn connecting_fails_when_the_address_refuses_new_folders() {
        for refused in [403, 404, 405, 409] {
            let fake = Arc::new(FakeDav::without_root());
            fake.refuse_root(refused, "refused").await;

            let result = Dav::Fake(fake).ensure_root().await;

            assert!(
                matches!(result, Err(Error::WebDavCannotCreateFolder { status }) if status == refused),
                "{refused}: {result:?}"
            );
        }
    }

    /// 两台设备同时连一个新账号：另一台抢先建好了，这台收到 405，但根目录在，算连接成功。
    #[tokio::test]
    async fn connecting_accepts_a_sync_root_another_device_just_created() {
        let fake = Arc::new(FakeDav::without_root());
        fake.let_another_device_create_root_first().await;

        Dav::Fake(fake).ensure_root().await.unwrap();
    }

    /// 别的失败保留原来的错误，不说成「建不了文件夹」：账号过期、密码不对、限流、空间满。
    #[tokio::test]
    async fn connecting_keeps_other_errors_as_they_are() {
        for (refused, body) in [
            (403, "<s:exception>AccountExpired</s:exception>"),
            (401, ""),
            (503, ""),
            (507, ""),
        ] {
            let fake = Arc::new(FakeDav::without_root());
            fake.refuse_root(refused, body).await;

            let result = Dav::Fake(fake).ensure_root().await;

            assert!(
                matches!(result, Err(Error::WebDavHttp { status, .. }) if status == refused),
                "{refused}: {result:?}"
            );
        }
    }

    /// 服务器拒绝时，错误里带着是哪种请求、状态码和正文：上层靠它们分辨失败的种类。
    #[tokio::test]
    async fn a_refused_request_keeps_the_status_and_the_body() {
        let (d, server) = serve_once("507 Insufficient Storage", b"disk full").await;

        let err = d.put("abc/meta.json", vec![1]).await.unwrap_err();

        server.await.unwrap();
        match err {
            Error::WebDavHttp {
                stage,
                status,
                body,
            } => assert_eq!((stage, status, body.as_str()), ("put", 507, "disk full")),
            other => panic!("不是 WebDavHttp：{other}"),
        }
    }
}
