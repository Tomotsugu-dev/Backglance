//! Binary ciphertext envelope format for synced data files:
//!
//! ```text
//! 0x89 'H' 'S' 'E' (4 B) ‖ version (1 B) ‖ key_id (16 B) ‖ nonce (12 B) ‖ ciphertext + tag (16 B)
//! ```
//!
//! The header and canonical filename are authenticated as AAD, so modifying any byte or renaming a
//! file causes decryption to fail. The leading `0x89` is invalid UTF-8, ensuring older clients
//! fail loudly instead of misreading ciphertext as malformed JSON.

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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// Input does not start with the envelope magic bytes.
    Plain,
    Decrypted(Vec<u8>),
    /// Starts with the magic bytes but cannot be opened (mismatched key ID or filename, tampered
    /// bytes, truncated input, or unsupported format version).
    Unreadable,
}

/// Seals `plain` with `key` into a binary ciphertext envelope.
///
/// `name` is authenticated alongside the header as AAD and must match verbatim when calling
/// [`open`]. Callers must pass the sync engine's canonical flat filename (e.g.
/// `device.<id>.activities.2026-09-20.ndjson`), never a backend-specific directory path, so files
/// remain interoperable across Google Drive and WebDAV.
///
/// # Errors
///
/// Returns [`Error::Crypto`] if AES-256-GCM encryption fails.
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

/// Verifies and opens a synced file payload.
///
/// - Returns [`Opened::Plain`] if `body` does not start with the envelope magic bytes.
/// - Returns [`Opened::Unreadable`] if the format version or key ID mismatches, the payload is
///   tampered or truncated, or `name` differs from the one passed to [`seal`].
/// - Returns [`Opened::Decrypted`] on success.
pub(crate) fn open(key: &SyncKey, name: &str, body: &[u8]) -> Opened {
    if !body.starts_with(&MAGIC) {
        return Opened::Plain;
    }
    if body.len() < HEADER_LEN + NONCE_LEN + TAG_LEN {
        return Opened::Unreadable;
    }
    let (header, rest) = body.split_at(HEADER_LEN);
    if header[MAGIC.len()] != FORMAT_VERSION || header[MAGIC.len() + 1..] != *key.id.as_bytes() {
        return Opened::Unreadable;
    }
    let (nonce, ct) = rest.split_at(NONCE_LEN);
    let aad = [header, name.as_bytes()].concat();
    let payload = Payload { msg: ct, aad: &aad };
    match key.cipher().decrypt(Nonce::from_slice(nonce), payload) {
        Ok(plain) => Opened::Decrypted(plain),
        Err(_) => Opened::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::super::key::test_key;
    use super::*;

    const NAME: &str = "device.me.activities.2026-09-20.ndjson";
    const BODY: &[u8] = br#"{"id":1}"#;

    #[test]
    fn sealed_file_opens() {
        let key = test_key(1, 7);
        let sealed = seal(&key, NAME, BODY).unwrap();
        assert_eq!(open(&key, NAME, &sealed), Opened::Decrypted(BODY.to_vec()));
    }

    #[test]
    fn any_changed_byte_is_unreadable() {
        let key = test_key(1, 7);
        let sealed = seal(&key, NAME, BODY).unwrap();
        for i in MAGIC.len()..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert_eq!(open(&key, NAME, &bad), Opened::Unreadable, "byte {i}");
        }
    }

    #[test]
    fn renamed_file_is_unreadable() {
        let key = test_key(1, 7);
        let sealed = seal(&key, NAME, BODY).unwrap();
        let other = "device.me.activities.2026-09-21.ndjson";
        assert_eq!(open(&key, other, &sealed), Opened::Unreadable);
    }

    #[test]
    fn file_of_another_setting_is_unreadable() {
        let sealed = seal(&test_key(1, 7), NAME, BODY).unwrap();
        assert_eq!(open(&test_key(2, 7), NAME, &sealed), Opened::Unreadable);
    }

    #[test]
    fn json_and_empty_files_are_plain() {
        let key = test_key(1, 7);
        assert_eq!(open(&key, NAME, BODY), Opened::Plain);
        assert_eq!(open(&key, NAME, b""), Opened::Plain);
    }

    #[test]
    fn short_or_unknown_version_is_unreadable() {
        let key = test_key(1, 7);
        assert_eq!(open(&key, NAME, &MAGIC), Opened::Unreadable);
        let mut sealed = seal(&key, NAME, BODY).unwrap();
        sealed[MAGIC.len()] = 2;
        assert_eq!(open(&key, NAME, &sealed), Opened::Unreadable);
    }

    #[test]
    fn sealed_file_is_neither_utf8_nor_json() {
        let sealed = seal(&test_key(1, 7), NAME, BODY).unwrap();
        assert!(std::str::from_utf8(&sealed).is_err());
        assert!(serde_json::from_slice::<serde_json::Value>(&sealed).is_err());
    }
}
