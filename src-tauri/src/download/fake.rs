//! 假的文件服务器，只在测试里用。按路径放文件；请求带 Range 时回那一段，
//! 也可以设成不理会 Range、总是回整个文件。记下收到几个请求、发出多少字节。

#![cfg(test)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// 服务器怎么对待请求里的 Range。
#[derive(Clone, Copy)]
pub(crate) enum RangeSupport {
    /// 回 206 和要的那一段。要的位置在文件末尾之后时回 416。
    Followed,
    /// 不理会 Range，回 200 和整个文件。
    Ignored,
}

pub(crate) struct FakeServer {
    addr: SocketAddr,
    requests: Arc<AtomicUsize>,
    sent: Arc<AtomicUsize>,
}

impl FakeServer {
    pub(crate) async fn start(files: Vec<(&'static str, Vec<u8>)>, range: RangeSupport) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let files: Arc<HashMap<&'static str, Vec<u8>>> = Arc::new(files.into_iter().collect());
        let requests = Arc::new(AtomicUsize::new(0));
        let sent = Arc::new(AtomicUsize::new(0));
        let (requests_log, sent_log) = (requests.clone(), sent.clone());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serve(
                    socket,
                    files.clone(),
                    range,
                    requests_log.clone(),
                    sent_log.clone(),
                ));
            }
        });
        Self {
            addr,
            requests,
            sent,
        }
    }

    /// `path` 的地址。没放这个文件的路径回 404。
    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.addr)
    }

    /// 到目前为止收到的请求数。
    pub(crate) fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// 到目前为止发出的响应体字节数。
    pub(crate) fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }
}

/// 回一个请求：读请求头，按路径找文件，回要的那一段或整个文件。
async fn serve(
    mut socket: TcpStream,
    files: Arc<HashMap<&'static str, Vec<u8>>>,
    range: RangeSupport,
    requests: Arc<AtomicUsize>,
    sent: Arc<AtomicUsize>,
) {
    // GET 没有请求体，读到空行就收全了
    let mut head = Vec::new();
    let mut buffer = [0u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match socket.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buffer[..n]),
        }
    }
    requests.fetch_add(1, Ordering::SeqCst);

    let head = String::from_utf8_lossy(&head).into_owned();
    // 请求行是 `GET /path HTTP/1.1`
    let path = head.split(' ').nth(1).unwrap_or_default();
    let lower = head.to_ascii_lowercase();
    let asked = lower
        .lines()
        .find_map(|line| line.strip_prefix("range: bytes="));
    let (status, body) = match (files.get(path.trim_start_matches('/')), asked, range) {
        (None, _, _) => ("404 Not Found".to_string(), &[][..]),
        (Some(file), Some(asked), RangeSupport::Followed) => {
            let (first, last) = byte_range(asked, file.len());
            if first >= file.len() {
                (
                    format!(
                        "416 Range Not Satisfiable\r\nContent-Range: bytes */{}",
                        file.len()
                    ),
                    &[][..],
                )
            } else {
                (
                    format!(
                        "206 Partial Content\r\nContent-Range: bytes {first}-{last}/{}",
                        file.len()
                    ),
                    &file[first..=last],
                )
            }
        }
        (Some(file), _, _) => ("200 OK".to_string(), &file[..]),
    };

    sent.fetch_add(body.len(), Ordering::SeqCst);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body).await;
    let _ = socket.shutdown().await;
}

/// 把 Range 的值 `A-B` 换成第一个和最后一个字节的位置。`A-` 是到文件末尾。
fn byte_range(value: &str, file_len: usize) -> (usize, usize) {
    let (first, last) = value.trim().split_once('-').unwrap();
    let last = if last.is_empty() {
        file_len - 1
    } else {
        last.parse().unwrap()
    };
    (first.parse().unwrap(), last)
}
