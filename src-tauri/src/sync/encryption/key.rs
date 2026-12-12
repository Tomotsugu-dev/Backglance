//! Sync passphrases and key derivation: random passphrase generation, Argon2id derivation,
//! key verification, and disable proofs.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;

use super::file::{KdfParams, KeyId, KeyParams, OffProof};
use crate::error::{Error, Result};

/// Minimum length for user-chosen passphrases, counted in Unicode scalar values.
pub(crate) const MIN_PASSPHRASE_CHARS: usize = 12;

// Default Argon2id parameters for new encryption settings (per OWASP baseline).
// Saved alongside `encryption.json`.
const DEFAULT_KDF: KdfParams = KdfParams {
    memory_kib: 64 * 1024,
    iterations: 3,
    parallelism: 1,
};

// Upper bounds on cloud-supplied KDF parameters to prevent OOM or CPU DoS from a tampered
// `encryption.json`.
const MAX_KDF_MEMORY_KIB: u32 = 1024 * 1024;
const MAX_KDF_ITERATIONS: u32 = 64;
const MAX_KDF_PARALLELISM: u32 = 16;

// Crockford Base32 alphabet (omits visually ambiguous I, L, O, U; 32 symbols = 5 bits/char).
const PASSPHRASE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
// 7 groups × 4 characters = 140 bits of entropy.
const PASSPHRASE_GROUPS: usize = 7;
const PASSPHRASE_GROUP_LEN: usize = 4;

// Distinct constants for key verification vs. disable proofs (domain separation so a verifier
// cannot be replayed as a disable proof).
const VERIFIER_PLAINTEXT: &[u8] = b"hindsight-sync-key-check";
const OFF_PROOF_PLAINTEXT: &[u8] = b"hindsight-sync-encryption-off";

const NONCE_LEN: usize = 12;

/// Symmetric sync key derived from a passphrase, paired with its [`KeyId`].
#[derive(Clone)]
pub(crate) struct SyncKey {
    pub id: KeyId,
    bytes: [u8; 32],
}

/// Omits raw key bytes so they cannot leak into logs.
impl std::fmt::Debug for SyncKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl SyncKey {
    /// Rebuilds a sync key from the raw bytes stored on this device.
    pub(crate) fn from_bytes(id: KeyId, bytes: [u8; 32]) -> Self {
        Self { id, bytes }
    }

    /// Returns the 32 raw key bytes, only to store them encrypted with this device's key. Never
    /// log them.
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Returns the same key bytes with the cloud's new [`KeyId`]: the passphrase is the same and
    /// only the key id changed.
    pub(crate) fn adopt_id(&self, id: KeyId) -> Self {
        Self {
            id,
            bytes: self.bytes,
        }
    }

    pub(super) fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&self.bytes))
    }
}

/// Generates a random 7-group × 4-character passphrase (140 bits of entropy).
pub(crate) fn generate_passphrase() -> String {
    let mut raw = [0u8; PASSPHRASE_GROUPS * PASSPHRASE_GROUP_LEN];
    OsRng.fill_bytes(&mut raw);
    raw.chunks(PASSPHRASE_GROUP_LEN)
        .map(|group| {
            group
                .iter()
                .map(|b| PASSPHRASE_ALPHABET[usize::from(b & 31)] as char)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Derives a new [`SyncKey`] with a fresh random salt and [`KeyId`], returning the public
/// [`KeyParams`].
///
/// # Errors
///
/// Returns [`Error::PassphraseTooShort`] if `passphrase` has fewer than [`MIN_PASSPHRASE_CHARS`]
/// characters.
pub(crate) fn create_key(passphrase: &str) -> Result<(SyncKey, KeyParams)> {
    create_key_with(passphrase, DEFAULT_KDF)
}

fn create_key_with(passphrase: &str, kdf: KdfParams) -> Result<(SyncKey, KeyParams)> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(Error::PassphraseTooShort);
    }
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let key = SyncKey {
        id: KeyId::random(),
        bytes: derive(passphrase, &salt, kdf)?,
    };
    let params = KeyParams {
        key_id: key.id,
        salt: STANDARD.encode(salt),
        kdf,
        verifier: seal_constant(&key, VERIFIER_PLAINTEXT)?,
    };
    Ok((key, params))
}

/// Derives a [`SyncKey`] from `passphrase` using cloud [`KeyParams`] and verifies it against
/// `params.verifier`.
///
/// # Errors
///
/// - Derived key fails to open the verifier: [`Error::WrongPassphrase`]
/// - Invalid base64 salt or out-of-range KDF parameters: [`Error::Crypto`]
pub(crate) fn unlock(passphrase: &str, params: &KeyParams) -> Result<SyncKey> {
    let salt = STANDARD
        .decode(&params.salt)
        .map_err(|_| Error::Crypto("salt is not base64"))?;
    let key = SyncKey {
        id: params.key_id,
        bytes: derive(passphrase, &salt, params.kdf)?,
    };
    if verify_key(&key, params) {
        Ok(key)
    } else {
        Err(Error::WrongPassphrase)
    }
}

/// Assigns a fresh [`KeyId`] and recomputes the verifier while keeping the same key bytes and
/// salt (used when switching backends or re-enabling with the same passphrase).
pub(crate) fn rotate_key_id(key: &SyncKey, params: &KeyParams) -> Result<(SyncKey, KeyParams)> {
    let key = SyncKey {
        id: KeyId::random(),
        bytes: key.bytes,
    };
    let params = KeyParams {
        key_id: key.id,
        verifier: seal_constant(&key, VERIFIER_PLAINTEXT)?,
        ..params.clone()
    };
    Ok((key, params))
}

/// Checks whether `key`'s raw bytes open `params.verifier`.
///
/// Ignores `key.id` so an existing key still verifies after a [`KeyId`] rotation without a
/// passphrase change.
pub(crate) fn verify_key(key: &SyncKey, params: &KeyParams) -> bool {
    open_constant(key, params.key_id, &params.verifier).as_deref() == Some(VERIFIER_PLAINTEXT)
}

/// Seals an [`OffProof`] proving authorization to turn off encryption.
pub(crate) fn create_off_proof(key: &SyncKey) -> Result<OffProof> {
    Ok(OffProof {
        key_id: key.id,
        proof: seal_constant(key, OFF_PROOF_PLAINTEXT)?,
    })
}

/// Verifies an [`OffProof`] against `key`'s raw bytes (ignoring `key.id`, matching
/// [`verify_key`]).
pub(crate) fn verify_off_proof(key: &SyncKey, off: &OffProof) -> bool {
    open_constant(key, off.key_id, &off.proof).as_deref() == Some(OFF_PROOF_PLAINTEXT)
}

fn derive(passphrase: &str, salt: &[u8], kdf: KdfParams) -> Result<[u8; 32]> {
    if kdf.memory_kib > MAX_KDF_MEMORY_KIB
        || kdf.iterations > MAX_KDF_ITERATIONS
        || kdf.parallelism > MAX_KDF_PARALLELISM
    {
        return Err(Error::Crypto("argon2 params out of range"));
    }
    let params = Params::new(kdf.memory_kib, kdf.iterations, kdf.parallelism, Some(32))
        .map_err(|_| Error::Crypto("argon2 params"))?;
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut out)
        .map_err(|_| Error::Crypto("argon2"))?;
    Ok(out)
}

/// Returns `base64(nonce ‖ ciphertext_and_tag)` with `key.id` bound as AAD.
fn seal_constant(key: &SyncKey, plaintext: &[u8]) -> Result<String> {
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let payload = Payload {
        msg: plaintext,
        aad: key.id.as_bytes(),
    };
    let ct = key
        .cipher()
        .encrypt(Nonce::from_slice(&nonce), payload)
        .map_err(|_| Error::Crypto("seal constant"))?;
    Ok(STANDARD.encode([&nonce[..], &ct].concat()))
}

fn open_constant(key: &SyncKey, id: KeyId, sealed: &str) -> Option<Vec<u8>> {
    let raw = STANDARD.decode(sealed).ok()?;
    if raw.len() < NONCE_LEN {
        return None;
    }
    let (nonce, ct) = raw.split_at(NONCE_LEN);
    let payload = Payload {
        msg: ct,
        aad: id.as_bytes(),
    };
    key.cipher().decrypt(Nonce::from_slice(nonce), payload).ok()
}

#[cfg(test)]
pub(super) fn test_key(id: u8, bytes: u8) -> SyncKey {
    SyncKey {
        id: KeyId::from_bytes([id; 16]),
        bytes: [bytes; 32],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal KDF parameters so unit tests do not allocate 64 MiB each.
    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };
    const PASS: &str = "correct horse battery";

    #[test]
    fn generated_passphrase_has_seven_groups_of_four() {
        let p = generate_passphrase();
        let groups: Vec<&str> = p.split('-').collect();
        assert_eq!(groups.len(), 7, "{p}");
        for g in groups {
            assert_eq!(g.len(), 4, "{p}");
            assert!(g.bytes().all(|b| PASSPHRASE_ALPHABET.contains(&b)), "{p}");
        }
        assert_ne!(generate_passphrase(), generate_passphrase());
    }

    // 11 CJK characters rejected; 12 accepted.
    #[test]
    fn short_passphrase_is_rejected_by_characters() {
        assert!(matches!(
            create_key_with("一二三四五六七八九十甲", FAST),
            Err(Error::PassphraseTooShort)
        ));
        assert!(create_key_with("一二三四五六七八九十甲乙", FAST).is_ok());
    }

    #[test]
    fn same_passphrase_unlocks_the_same_key() {
        let (key, params) = create_key(PASS).unwrap();
        assert_eq!(params.kdf, DEFAULT_KDF);
        let again = unlock(PASS, &params).unwrap();
        assert_eq!((again.id, again.bytes), (key.id, key.bytes));
    }

    #[test]
    fn wrong_passphrase_is_reported_as_such() {
        let (_, params) = create_key_with(PASS, FAST).unwrap();
        assert!(matches!(
            unlock("correct horse battery!", &params),
            Err(Error::WrongPassphrase)
        ));
    }

    #[test]
    fn huge_kdf_params_are_refused() {
        let (_, mut params) = create_key_with(PASS, FAST).unwrap();
        params.kdf.memory_kib = u32::MAX;
        assert!(matches!(unlock(PASS, &params), Err(Error::Crypto(_))));
    }

    #[test]
    fn rotated_key_id_still_verifies_with_old_key() {
        let (key, params) = create_key_with(PASS, FAST).unwrap();
        let (rotated, rotated_params) = rotate_key_id(&key, &params).unwrap();
        assert_ne!(rotated_params.key_id, params.key_id);
        assert_eq!(rotated.id, rotated_params.key_id);
        assert_eq!(rotated_params.salt, params.salt);
        assert!(verify_key(&key, &rotated_params));
        assert!(!verify_key(&test_key(0, 9), &rotated_params));
    }

    #[test]
    fn off_proof_needs_the_same_key_and_rejects_verifier() {
        let (key, params) = create_key_with(PASS, FAST).unwrap();
        let off = create_off_proof(&key).unwrap();
        assert!(verify_off_proof(&key, &off));
        assert!(!verify_off_proof(&test_key(0, 9), &off));
        let fake = OffProof {
            key_id: params.key_id,
            proof: params.verifier,
        };
        assert!(!verify_off_proof(&key, &fake));
    }

    #[test]
    fn debug_hides_the_key_bytes() {
        let text = format!("{:?}", test_key(1, 0xee));
        assert!(!text.contains("238"), "{text}");
        assert!(text.contains("id"), "{text}");
    }
}
