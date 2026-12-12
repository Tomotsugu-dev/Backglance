//! Schema and serialization for the cloud `encryption.json` control file.

use std::fmt;
use std::str::FromStr;

use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Error, Result};

/// Current format version of `encryption.json`.
pub(crate) const FORMAT_VERSION: u32 = 1;

/// The lowest Backglance version that can read the [`FORMAT_VERSION`] format. When
/// [`FORMAT_VERSION`] goes up by 1, change this to the version of that release.
const MIN_APP_VERSION: &str = "0.14.0";

/// The name of the encryption file, in the root of the sync folder.
pub(crate) const ENCRYPTION_FILE: &str = "encryption.json";

/// Structured representation of cloud `encryption.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EncryptionFile {
    version: u32,
    /// The lowest version that can read this file. An older version that does not know
    /// `version` uses it to tell the user which version to update to.
    #[serde(default)]
    min_app_version: String,
    /// Whether the initiating device is still deleting old cloud data files.
    /// While `true`, other up-to-date devices pause pushing and pulling.
    pub clearing: bool,
    /// Target encryption mode once clearing finishes; published during clearing so waiting
    /// devices can enter the passphrase early.
    #[serde(flatten)]
    pub mode: EncryptionMode,
}

/// Target encryption state: enabled (key derivation and verification params) or disabled
/// (proof sealed with the previous key to prevent cloud-forged downgrades).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub(crate) enum EncryptionMode {
    On(KeyParams),
    Off(OffProof),
}

/// Public parameters required to derive and verify a sync key from a passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyParams {
    /// Regenerated on every setting change, even when the passphrase stays the same.
    pub key_id: KeyId,
    /// Base64-encoded Argon2id salt.
    pub salt: String,
    pub kdf: KdfParams,
    /// Base64-encoded ciphertext of a fixed constant sealed with the sync key.
    pub verifier: String,
}

/// Argon2id key derivation parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

/// Proof of authorized disabling, sealed with the key in use before disabling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OffProof {
    pub key_id: KeyId,
    /// Base64-encoded proof ciphertext.
    pub proof: String,
}

/// 16-byte random key identifier, encoded as 32 lowercase hex digits in text and JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct KeyId([u8; 16]);

impl KeyId {
    pub(crate) fn random() -> Self {
        let mut bytes = [0u8; 16];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for KeyId {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        const ERR: &str = "keyId must be 32 hex digits";
        if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ERR);
        }
        let mut bytes = [0u8; 16];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| ERR)?;
        }
        Ok(Self(bytes))
    }
}

impl Serialize for KeyId {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for KeyId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let hex = String::deserialize(d)?;
        hex.parse().map_err(serde::de::Error::custom)
    }
}

impl EncryptionFile {
    /// Creates an enabled configuration stamped with [`FORMAT_VERSION`].
    pub(crate) fn on(params: KeyParams, clearing: bool) -> Self {
        Self::new(clearing, EncryptionMode::On(params))
    }

    /// Creates a disabled configuration stamped with [`FORMAT_VERSION`].
    pub(crate) fn off(proof: OffProof, clearing: bool) -> Self {
        Self::new(clearing, EncryptionMode::Off(proof))
    }

    fn new(clearing: bool, mode: EncryptionMode) -> Self {
        Self {
            version: FORMAT_VERSION,
            min_app_version: MIN_APP_VERSION.to_string(),
            clearing,
            mode,
        }
    }

    /// Returns a copy with `clearing` set to `false`.
    pub(crate) fn finish_clearing(&self) -> Self {
        let mut next = self.clone();
        next.clearing = false;
        next
    }

    /// Returns the key identifier associated with this configuration regardless of mode.
    pub(crate) fn key_id(&self) -> KeyId {
        match &self.mode {
            EncryptionMode::On(params) => params.key_id,
            EncryptionMode::Off(proof) => proof.key_id,
        }
    }

    /// Parses raw `encryption.json` bytes.
    ///
    /// Checks `version` before deserializing the full payload so unknown future schemas report
    /// [`Error::EncryptionFileVersion`] rather than a generic JSON parse error.
    ///
    /// # Errors
    ///
    /// - Unknown format version: [`Error::EncryptionFileVersion`]
    /// - Malformed JSON or missing fields: [`Error::SyncParse`]
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct VersionOnly {
            version: u32,
            #[serde(default)]
            min_app_version: Option<String>,
        }
        let parse_error = |source| Error::SyncParse {
            kind: "encryption",
            source,
        };
        let v: VersionOnly = serde_json::from_slice(bytes).map_err(parse_error)?;
        if v.version != FORMAT_VERSION {
            return Err(Error::EncryptionFileVersion {
                version: v.version,
                min_app_version: v.min_app_version,
            });
        }
        serde_json::from_slice(bytes).map_err(parse_error)
    }

    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_params() -> KeyParams {
        KeyParams {
            key_id: KeyId::from_bytes([0xab; 16]),
            salt: "c2FsdA==".into(),
            kdf: KdfParams {
                memory_kib: 65536,
                iterations: 3,
                parallelism: 1,
            },
            verifier: "Y2hlY2s=".into(),
        }
    }

    // Locks the wire JSON field names and shape for cross-device compatibility.
    #[test]
    fn on_file_has_the_agreed_shape() {
        let file = EncryptionFile::on(sample_params(), true);
        assert_eq!(
            String::from_utf8(file.to_bytes().unwrap()).unwrap(),
            r#"{"version":1,"minAppVersion":"0.14.0","clearing":true,"state":"on","keyId":"abababababababababababababababab","salt":"c2FsdA==","kdf":{"memoryKib":65536,"iterations":3,"parallelism":1},"verifier":"Y2hlY2s="}"#
        );
    }

    #[test]
    fn off_file_has_the_agreed_shape() {
        let file = EncryptionFile::off(
            OffProof {
                key_id: KeyId::from_bytes([0xab; 16]),
                proof: "cHJvb2Y=".into(),
            },
            false,
        );
        assert_eq!(
            String::from_utf8(file.to_bytes().unwrap()).unwrap(),
            r#"{"version":1,"minAppVersion":"0.14.0","clearing":false,"state":"off","keyId":"abababababababababababababababab","proof":"cHJvb2Y="}"#
        );
    }

    #[test]
    fn finish_clearing_clears_flag_and_keeps_key_id() {
        let clearing = EncryptionFile::on(sample_params(), true);
        let ready = clearing.finish_clearing();
        assert!(!ready.clearing);
        assert_eq!(ready.mode, clearing.mode);
        assert_eq!(ready.key_id(), KeyId::from_bytes([0xab; 16]));
    }

    #[test]
    fn files_roundtrip() {
        let on = EncryptionFile::on(sample_params(), false);
        let off = EncryptionFile::off(
            OffProof {
                key_id: KeyId::from_bytes([1; 16]),
                proof: "cHJvb2Y=".into(),
            },
            false,
        );
        assert_eq!(off.key_id(), KeyId::from_bytes([1; 16]));
        for file in [on, off] {
            assert_eq!(
                EncryptionFile::parse(&file.to_bytes().unwrap()).unwrap(),
                file
            );
        }
    }

    // 读不懂的版本带上能读懂它的最低版本，报错以方括号里的码开头，前端靠这两样提示升级
    #[test]
    fn unknown_version_and_garbage_are_errors() {
        let err =
            EncryptionFile::parse(br#"{"version":2,"minAppVersion":"9.9.9","something":"new"}"#)
                .unwrap_err();
        assert!(matches!(
            &err,
            Error::EncryptionFileVersion { version: 2, min_app_version: Some(v) } if v == "9.9.9"
        ));
        assert!(err
            .to_string()
            .starts_with("[SYNC_ENCRYPTION_NEWER] needs Backglance 9.9.9 or later:"));
        assert!(matches!(
            EncryptionFile::parse(b"<html>"),
            Err(Error::SyncParse {
                kind: "encryption",
                ..
            })
        ));
    }

    #[test]
    fn key_id_display_parse_and_validation() {
        let id = KeyId::from_bytes([0x0a; 16]);
        let hex = id.to_string();
        assert_eq!(hex, "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a");
        assert_eq!(hex.parse::<KeyId>().unwrap(), id);
        assert_eq!(id.as_bytes(), &[0x0a; 16]);

        // Reject 32-char strings with '+' signs that `u8::from_str_radix` would otherwise accept.
        for bad in [
            r#""ab""#,
            r#""zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz""#,
            r#""+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1""#,
            "12",
        ] {
            assert!(serde_json::from_str::<KeyId>(bad).is_err(), "{bad}");
        }
        assert_ne!(KeyId::random(), KeyId::random());
    }
}
