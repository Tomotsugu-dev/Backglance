//! 各云端后端的测试共用：假代理，和把测试放到单独子进程里跑的函数。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 在单独的子进程里跑一个 `#[ignore]` 的测试，`test` 是它的完整路径。代理用环境变量换，
/// 整个进程都会受影响，所以不能和别的测试一起跑。
pub(crate) fn run_in_own_process(test: &str) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "--ignored", test]);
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

/// 本机的假代理，对每个连接回 502，所以请求到不了真的服务器。
pub(crate) struct FakeProxy {
    pub(crate) url: String,
    hits: Arc<AtomicUsize>,
}

impl FakeProxy {
    /// `host` 是要数的目标服务器，如 `www.googleapis.com`；连别处的不数。
    pub(crate) async fn start(host: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let connect = format!("CONNECT {host}:443");
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let len = stream.read(&mut request).await.unwrap();
                if request[..len].starts_with(connect.as_bytes()) {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let reply = b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n";
                stream.write_all(reply).await.unwrap();
            }
        });
        Self { url, hits }
    }

    /// 到现在收到几个要连 `host` 的连接。
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}
