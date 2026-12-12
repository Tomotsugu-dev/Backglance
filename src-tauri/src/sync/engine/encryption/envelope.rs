//! 同步数据文件的二进制密文信封格式（ADR-0023）：
//!
//! ```text
//! 0x89 'H' 'S' 'E' (4 B) ‖ version (1 B) ‖ key_id (16 B) ‖ nonce (12 B) ‖ ciphertext + tag (16 B)
//! ```
//!
//! 文件头与规范扁平文件名一起作为 AAD 参与认证：改任意字节或调换文件名都会解密失败。
//! 开头 `0x89` 不是合法 UTF-8，既用于一眼区分明文与密文，也避免旧版本误当成 JSON 解析。

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::Nonce;
use rand::rngs::OsRng;
use rand::RngCore;

use super::key::SyncKey;
use crate::error::{Error, Result};

const MAGIC: [u8; 4] = [0x89, b'H', b'S', b'E'];
const FORMAT_VERSION: u8 = 1;
const HEADER_LEN: usize = MAGIC.len() + 1 + 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// 下载文件按当前密钥解封后的结果（纯函数，无副作用）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OpenResult {
    /// 可直接交给 merge 的明文内容（远端明文文件，或本机密钥解密成功的密文）。
    Ready(Vec<u8>),
    /// 远端文件是密文，但本机未开启加密、密钥不匹配、版本不支持，或密文被篡改/调包；
    /// 或者既不是密文也不是文本，比如魔数被改掉的密文。
    Unreadable,
}

/// 按本机是否持有密钥决定是否封装密文；`key` 为 `None` 时原样返回。
pub(crate) fn seal_if_needed(key: Option<&SyncKey>, name: &str, plain: Vec<u8>) -> Result<Vec<u8>> {
    match key {
        Some(k) => seal(k, name, &plain),
        None => Ok(plain),
    }
}

/// 用 `key` 将明文封装成二进制密文信封，`name` 必须传规范扁平文件名（如
/// `device.<id>.activities.2026-09-20.ndjson`），确保 Drive 与 WebDAV 互通。
pub(crate) fn seal(key: &SyncKey, name: &str, plain: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(HEADER_LEN + NONCE_LEN + plain.len() + TAG_LEN);
    out.extend_from_slice(&MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(key.id.as_bytes());
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let aad = [&out[..], name.as_bytes()].concat();
    let payload = Payload {
        msg: plain,
        aad: &aad,
    };
    let ct = key
        .cipher()
        .encrypt(Nonce::from_slice(&nonce), payload)
        .map_err(|_| Error::Crypto("seal"))?;
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// 解封下载到的文件内容：
/// - 不是密文魔数开头 → 视为未加密明文，直接返回 [`OpenResult::Ready`]（已加密设备也兼容未加密设备）；
///   但不是合法 UTF-8 的返回 [`OpenResult::Unreadable`]：同步文件都是 JSON 文本；
/// - 是密文 → 仅当持有匹配密钥且认证通过时返回 [`OpenResult::Ready`]，否则返回 [`OpenResult::Unreadable`]。
pub(crate) fn open_file(key: Option<&SyncKey>, name: &str, body: Vec<u8>) -> OpenResult {
    if !body.starts_with(&MAGIC) {
        // 交给合并只会解析失败，游标停在这里，之后每轮重下
        if std::str::from_utf8(&body).is_err() {
            return OpenResult::Unreadable;
        }
        return OpenResult::Ready(body);
    }
    let Some(key) = key else {
        return OpenResult::Unreadable;
    };
    if body.len() < HEADER_LEN + NONCE_LEN + TAG_LEN {
        return OpenResult::Unreadable;
    }
    let (header, rest) = body.split_at(HEADER_LEN);
    if header[MAGIC.len()] != FORMAT_VERSION || header[MAGIC.len() + 1..] != *key.id.as_bytes() {
        return OpenResult::Unreadable;
    }
    let (nonce, ct) = rest.split_at(NONCE_LEN);
    let aad = [header, name.as_bytes()].concat();
    let payload = Payload { msg: ct, aad: &aad };
    match key.cipher().decrypt(Nonce::from_slice(nonce), payload) {
        Ok(plain) => OpenResult::Ready(plain),
        Err(_) => OpenResult::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::super::key::test_key;
    use super::*;

    const NAME: &str = "device.me.activities.2026-09-20.ndjson";
    const BODY: &[u8] = br#"{"id":1}"#;

    #[test]
    fn sealed_file_opens_with_same_key() {
        let key = test_key(7);
        let sealed = seal_if_needed(Some(&key), NAME, BODY.to_vec()).unwrap();
        assert_eq!(
            open_file(Some(&key), NAME, sealed),
            OpenResult::Ready(BODY.to_vec())
        );
    }

    #[test]
    fn plaintext_is_accepted_whether_local_is_encrypted_or_not() {
        let key = test_key(7);
        assert_eq!(
            open_file(Some(&key), NAME, BODY.to_vec()),
            OpenResult::Ready(BODY.to_vec())
        );
        assert_eq!(
            open_file(None, NAME, BODY.to_vec()),
            OpenResult::Ready(BODY.to_vec())
        );
        assert_eq!(
            seal_if_needed(None, NAME, BODY.to_vec()).unwrap(),
            BODY.to_vec()
        );
    }

    #[test]
    fn ciphertext_is_unreadable_without_key_or_with_wrong_key() {
        let key = test_key(7);
        let sealed = seal(&key, NAME, BODY).unwrap();
        assert_eq!(
            open_file(None, NAME, sealed.clone()),
            OpenResult::Unreadable
        );
        assert_eq!(
            open_file(Some(&test_key(8)), NAME, sealed),
            OpenResult::Unreadable
        );
    }

    #[test]
    fn any_changed_byte_or_rename_is_unreadable() {
        let key = test_key(7);
        let sealed = seal(&key, NAME, BODY).unwrap();
        // 从第 0 个字节改起：魔数被改掉的密文也不能被当成明文交给合并
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert_eq!(
                open_file(Some(&key), NAME, bad.clone()),
                OpenResult::Unreadable,
                "byte {i}"
            );
            assert_eq!(
                open_file(None, NAME, bad),
                OpenResult::Unreadable,
                "byte {i}, no key"
            );
        }
        let other = "device.me.activities.2026-09-21.ndjson";
        assert_eq!(open_file(Some(&key), other, sealed), OpenResult::Unreadable);
    }

    #[test]
    fn short_or_unknown_version_is_unreadable() {
        let key = test_key(7);
        assert_eq!(
            open_file(Some(&key), NAME, MAGIC.to_vec()),
            OpenResult::Unreadable
        );
        let mut sealed = seal(&key, NAME, BODY).unwrap();
        sealed[MAGIC.len()] = 2;
        assert_eq!(open_file(Some(&key), NAME, sealed), OpenResult::Unreadable);
    }

    #[test]
    fn sealed_file_is_neither_utf8_nor_json() {
        let sealed = seal(&test_key(7), NAME, BODY).unwrap();
        assert!(std::str::from_utf8(&sealed).is_err());
        assert!(serde_json::from_slice::<serde_json::Value>(&sealed).is_err());
    }
}
