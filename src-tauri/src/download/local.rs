//! 从用户自己下载好的文件里取数据，代替 [`super::fetch`]。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::Part;
use crate::error::Result;

/// 在 `files` 里找一个文件，它的 `part` 和 `sha256` 对得上，返回这一段。都对不上返回 `None`。
///
/// 只看内容，不看文件名：不同地址的文件会重名，浏览器保存时还会改名。
/// 打不开、读不了的文件当作对不上。
///
/// `sha256` 是小写的十六进制。
pub async fn find_in_files(files: &[PathBuf], part: Part, sha256: &str) -> Result<Option<Vec<u8>>> {
    let files = files.to_vec();
    let sha256 = sha256.to_string();
    // 读几 MB 再算 sha256 要占住 CPU 一阵，放到跑阻塞任务的线程上
    let found = tokio::task::spawn_blocking(move || {
        files.iter().find_map(|file| match read_part(file, part) {
            Ok(bytes) => (format!("{:x}", Sha256::digest(&bytes)) == sha256).then_some(bytes),
            Err(e) => {
                log::warn!("could not read a file picked for import: {e}");
                None
            }
        })
    })
    .await
    .map_err(std::io::Error::other)?;
    Ok(found)
}

/// 读 `file` 的 `part`。文件不够长时，读到结尾为止。
fn read_part(file: &Path, part: Part) -> std::io::Result<Vec<u8>> {
    let Part::Range { offset, len } = part;
    let mut file = File::open(file)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}
