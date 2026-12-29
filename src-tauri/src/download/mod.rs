//! Downloads files over HTTP.
//!
//! This module handles only the HTTP side: which part of a file to ask for, whether the server
//! sent that part, the sha256 of the bytes, and progress. What the file is and where it goes are
//! up to the caller.

pub(crate) mod fake;
mod local;

pub use local::find_in_files;

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::RANGE;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Minimum interval between progress callbacks during streaming.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(120);

/// Which part of a file to download.
#[derive(Debug, Clone, Copy)]
pub enum Part {
    /// `len` bytes from byte `offset`, counting from 0. The server must answer
    /// `206 Partial Content`.
    Range { offset: u64, len: u64 },
}

/// Downloads `part` of `url`, checks the sha256 of the bytes, and returns them.
///
/// All bytes are kept in memory. `client` sets the timeouts, proxies and redirects.
/// `sha256` is hex, in upper or lower case.
/// `on_progress` gets the number of bytes received so far. It is called at most once every
/// 120 ms, and once more with the total at the end.
///
/// # Errors
///
/// - [`Error::InvalidInput`]: `len` is 0, or the last byte is past `u64::MAX`. No request is sent.
/// - [`Error::Http`]: the server answered with 4xx or 5xx.
/// - [`Error::RangeUnsupported`]: the server did not answer `206 Partial Content`.
/// - [`Error::ChecksumMismatch`]: the received bytes do not have this `sha256`.
pub async fn fetch(
    client: &reqwest::Client,
    url: &str,
    part: Part,
    sha256: &str,
    mut on_progress: impl FnMut(u64),
) -> Result<Vec<u8>> {
    // Keep both matches exhaustive (no `_`) so adding a `Part` variant forces updating both places.
    let request = match part {
        Part::Range { offset, len } => {
            let Some(last) = len.checked_sub(1).and_then(|n| offset.checked_add(n)) else {
                return Err(Error::InvalidInput("range is empty or past u64"));
            };
            client
                .get(url)
                .header(RANGE, format!("bytes={offset}-{last}"))
        }
    };
    let response = request.send().await?.error_for_status()?;
    let got_part = match part {
        Part::Range { .. } => response.status() == StatusCode::PARTIAL_CONTENT,
    };
    if !got_part {
        // Return without reading the body: the connection closes and the file is not downloaded.
        return Err(Error::RangeUnsupported(url.into()));
    }

    let mut body = Vec::new();
    let mut reported_at = Instant::now();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        if reported_at.elapsed() >= PROGRESS_INTERVAL {
            on_progress(body.len() as u64);
            reported_at = Instant::now();
        }
    }
    on_progress(body.len() as u64);

    let received_sha256 = format!("{:x}", Sha256::digest(&body));
    if !received_sha256.eq_ignore_ascii_case(sha256) {
        return Err(Error::ChecksumMismatch {
            url: url.into(),
            expected: sha256.into(),
            received: received_sha256,
        });
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::fake::{FakeServer, RangeSupport};
    use super::*;
    use crate::error::Error;

    const PACKAGE: &str = "package.nupkg";
    const OFFSET: usize = 300_000;
    const LEN: usize = 200_000;

    /// 文件中间的一段。
    fn part() -> Part {
        Part::Range {
            offset: OFFSET as u64,
            len: LEN as u64,
        }
    }

    /// 放着一个 1 MB 文件的假服务器，和文件里 `part()` 那一段。
    async fn server(range: RangeSupport) -> (FakeServer, Vec<u8>) {
        use rand::{RngCore, SeedableRng};
        // 随机字节：截错了位置，内容就对不上
        let mut file = vec![0; 1_000_000];
        rand::rngs::StdRng::seed_from_u64(1).fill_bytes(&mut file);
        let wanted = file[OFFSET..OFFSET + LEN].to_vec();
        let server = FakeServer::start(vec![(PACKAGE, file)], range).await;
        (server, wanted)
    }

    fn sha256_of(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// 下载 `path` 的 `part()`，不看进度。
    async fn fetch_part(server: &FakeServer, path: &str, sha256: &str) -> Result<Vec<u8>> {
        fetch(
            &reqwest::Client::new(),
            &server.url(path),
            part(),
            sha256,
            |_| {},
        )
        .await
    }

    // 验收 1：只下载要的那一段，不下载整个文件。
    #[tokio::test]
    async fn fetches_only_the_range() {
        let (server, wanted) = server(RangeSupport::Followed).await;

        let got = fetch_part(&server, PACKAGE, &sha256_of(&wanted))
            .await
            .unwrap();

        assert_eq!(got, wanted);
        assert_eq!(server.sent(), LEN);
    }

    // 验收 4：服务器不理会 Range 就报错，只问一次，报错带界面认得的代号。
    #[tokio::test]
    async fn refuses_a_server_that_ignores_range() {
        let (server, wanted) = server(RangeSupport::Ignored).await;

        let err = fetch_part(&server, PACKAGE, &sha256_of(&wanted))
            .await
            .unwrap_err();

        assert!(err.to_string().starts_with("[RANGE_UNSUPPORTED]"), "{err}");
        assert_eq!(server.requests(), 1);
    }

    // 验收 5：收到的字节和 sha256 对不上就报错。
    #[tokio::test]
    async fn refuses_bytes_that_do_not_match_the_sha256() {
        let (server, _) = server(RangeSupport::Followed).await;

        let err = fetch_part(&server, PACKAGE, &sha256_of(b"something else"))
            .await
            .unwrap_err();

        assert!(err.to_string().starts_with("[CHECKSUM_MISMATCH]"), "{err}");
    }

    // 0 个字节、越过 u64 的一段：返回错误，不 panic，也不发请求。
    #[tokio::test]
    async fn a_range_that_cannot_be_written_is_an_error() {
        let (server, _) = server(RangeSupport::Followed).await;

        for part in [
            Part::Range { offset: 0, len: 0 },
            Part::Range {
                offset: u64::MAX,
                len: 2,
            },
        ] {
            let err = fetch(
                &reqwest::Client::new(),
                &server.url(PACKAGE),
                part,
                "",
                |_| {},
            )
            .await
            .unwrap_err();
            assert!(matches!(err, Error::InvalidInput(_)), "{part:?}: {err}");
        }
        assert_eq!(server.requests(), 0);
    }

    // 地址不对（404）报 HTTP 错误，不当成服务器不支持 Range。
    #[tokio::test]
    async fn a_missing_file_is_an_http_error() {
        let (server, wanted) = server(RangeSupport::Followed).await;

        let err = fetch_part(&server, "missing.nupkg", &sha256_of(&wanted))
            .await
            .unwrap_err();

        assert!(matches!(err, Error::Http(_)), "{err}");
    }

    // 验收 8：进度只增不减，最后一次正好是这一段的长度。
    #[tokio::test]
    async fn reports_progress_up_to_the_length() {
        let (server, wanted) = server(RangeSupport::Followed).await;
        let mut seen = Vec::new();

        fetch(
            &reqwest::Client::new(),
            &server.url(PACKAGE),
            part(),
            &sha256_of(&wanted),
            |received| seen.push(received),
        )
        .await
        .unwrap();

        assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]), "{seen:?}");
        assert_eq!(seen.last(), Some(&(LEN as u64)));
    }
}
