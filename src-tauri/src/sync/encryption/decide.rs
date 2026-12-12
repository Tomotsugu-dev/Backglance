//! Before each sync round, decides what the round does from this device's state and the
//! cloud `encryption.json` (ADR-0023).
//!
//! It looks at the cloud file first, then at this device. While this device is turning
//! encryption on or off, or resetting the passphrase ([`Mode::Changing`]), the caller does not
//! come here.

use super::file::{EncryptionFile, EncryptionMode, KeyParams, OffProof};
use super::key::{verify_key, verify_off_proof, SyncKey};
use super::state::{LocalState, Mode, StopReason};

/// What this round does.
#[derive(Debug)]
pub(crate) enum Step {
    /// Pushes and pulls as usual.
    Sync,
    /// Neither pushes nor pulls: waits for the passphrase or for the clearing to end.
    Wait,
    /// Neither pushes nor pulls: waits for the user to decide.
    Stop(StopReason),
    /// Syncs encrypted with this key from now on, and uploads everything again. `params` are the
    /// cloud's parameters, and the key has the same key id.
    TurnOn { key: SyncKey, params: KeyParams },
    /// Syncs plain text from now on, forgets the key, and uploads everything again.
    TurnOff,
    /// This device just moved to a backend without encryption: turns it on there with this
    /// device's key.
    Republish,
}

/// The result of [`decide`].
#[derive(Debug)]
pub(crate) struct Decision {
    /// Delete this device's cloud files first. A new `encryption.json` in the cloud means a
    /// device has cleared the cloud, and the files this device uploaded after that are in the old
    /// format.
    pub delete_own: bool,
    pub step: Step,
}

/// Decides what this round does.
///
/// `key` is the key this device keeps; it may be there while waiting or stopped too. `cloud` is
/// the cloud `encryption.json`, or `None` if the cloud has none. `new_backend` means this device
/// just changed backends and has not decided on the new one yet.
pub(crate) fn decide(
    local: &LocalState,
    key: Option<&SyncKey>,
    cloud: Option<&EncryptionFile>,
    new_backend: bool,
) -> Decision {
    if new_backend && key.is_some() && cloud.is_none_or(is_off) {
        return Decision {
            delete_own: false,
            step: Step::Republish,
        };
    }
    let Some(cloud) = cloud else {
        return Decision {
            delete_own: false,
            step: when_missing(&local.mode),
        };
    };
    let changed = local
        .seen
        .as_ref()
        .is_none_or(|seen| !same_setting(seen, cloud));
    let step = match &cloud.mode {
        _ if cloud.clearing => Step::Wait,
        EncryptionMode::On(params) => when_on(&local.mode, key, params, changed),
        EncryptionMode::Off(proof) => when_off(&local.mode, key, proof, changed),
    };
    Decision {
        delete_own: changed && !matches!(step, Step::Stop(_)),
        step,
    }
}

/// The cloud has no `encryption.json`.
fn when_missing(mode: &Mode) -> Step {
    match mode {
        Mode::Off => Step::Sync,
        Mode::Stopped { reason } => Step::Stop(*reason),
        // Do not switch to plain text on its own: someone may have deleted the cloud file
        _ => Step::Stop(StopReason::Missing),
    }
}

/// Encryption is on in the cloud, and the cloud is not being cleared.
fn when_on(mode: &Mode, key: Option<&SyncKey>, params: &KeyParams, changed: bool) -> Step {
    // This device's key opens the cloud verifier: the passphrase is the same, the key id may
    // have changed
    match key.filter(|k| verify_key(k, params)) {
        Some(_) if *mode == Mode::On && !changed => Step::Sync,
        Some(k) => Step::TurnOn {
            key: k.adopt_id(params.key_id),
            params: params.clone(),
        },
        None => Step::Wait,
    }
}

/// Encryption is off in the cloud, and the cloud is not being cleared.
fn when_off(mode: &Mode, key: Option<&SyncKey>, proof: &OffProof, changed: bool) -> Step {
    match (mode, key) {
        (Mode::Off, _) if !changed => Step::Sync,
        // This device already sends plain text, or never had a key: going back to plain text
        // is not a downgrade
        (Mode::Off, _) | (_, None) => Step::TurnOff,
        (_, Some(k)) if verify_off_proof(k, proof) => Step::TurnOff,
        _ => Step::Stop(StopReason::BadProof),
    }
}

/// Whether two `encryption.json` files come from the same turn-on or turn-off: both on or both
/// off, with the same key id. `clearing` is not compared. The off proof keeps the key id from
/// when encryption was on, so the key id alone cannot tell "turned on, then off".
fn same_setting(a: &EncryptionFile, b: &EncryptionFile) -> bool {
    is_off(a) == is_off(b) && a.key_id() == b.key_id()
}

fn is_off(file: &EncryptionFile) -> bool {
    matches!(file.mode, EncryptionMode::Off(_))
}

#[cfg(test)]
mod tests {
    use super::super::file::KdfParams;
    use super::super::key::{create_off_proof, rotate_key_id, test_key};
    use super::*;

    // 一把密钥和它的开启参数，不跑 Argon2。`bytes` 相同的两把密钥打得开彼此的校验值
    fn key_pair(bytes: u8) -> (SyncKey, KeyParams) {
        let seed = test_key(0, bytes);
        let base = KeyParams {
            key_id: seed.id,
            salt: String::new(),
            kdf: KdfParams {
                memory_kib: 64,
                iterations: 1,
                parallelism: 1,
            },
            verifier: String::new(),
        };
        rotate_key_id(&seed, &base).unwrap()
    }

    fn on_file(params: &KeyParams) -> EncryptionFile {
        EncryptionFile::on(params.clone(), false)
    }

    // 关闭证明的编号就是 `key` 的编号
    fn off_file(key: &SyncKey) -> EncryptionFile {
        EncryptionFile::off(create_off_proof(key).unwrap(), false)
    }

    fn local(mode: Mode, seen: Option<&EncryptionFile>) -> LocalState {
        LocalState {
            mode,
            seen: seen.cloned(),
            reupload_total: None,
        }
    }

    #[test]
    fn plain_device_syncs_while_cloud_has_no_file() {
        let d = decide(&local(Mode::Off, None), None, None, false);
        assert!(!d.delete_own);
        assert!(matches!(d.step, Step::Sync));
    }

    // 不论本机有没有密钥，被要求加密以后云上的文件没了，都停下，不自动传明文
    #[test]
    fn missing_file_stops_a_device_that_was_told_to_encrypt() {
        let (key, params) = key_pair(1);
        let on = on_file(&params);
        for (mode, key) in [(Mode::On, Some(&key)), (Mode::Waiting, None)] {
            let d = decide(&local(mode, Some(&on)), key, None, false);
            assert!(!d.delete_own);
            assert!(matches!(d.step, Step::Stop(StopReason::Missing)));
        }
    }

    #[test]
    fn new_backend_without_encryption_republishes_the_local_key() {
        let (key, params) = key_pair(1);
        let here = local(Mode::On, Some(&on_file(&params)));
        let off = off_file(&test_key(9, 9));
        for cloud in [None, Some(&off)] {
            let d = decide(&here, Some(&key), cloud, true);
            assert!(!d.delete_own);
            assert!(matches!(d.step, Step::Republish));
        }
    }

    // 云上换了文件就删一次自己的文件；同一份文件再读到，不再删
    #[test]
    fn clearing_waits_and_deletes_own_files_once() {
        let (_, params) = key_pair(1);
        let clearing = EncryptionFile::on(params, true);
        let d = decide(&local(Mode::Off, None), None, Some(&clearing), false);
        assert!(d.delete_own);
        assert!(matches!(d.step, Step::Wait));

        let waiting = local(Mode::Waiting, Some(&clearing));
        let d = decide(&waiting, None, Some(&clearing), false);
        assert!(!d.delete_own);
        assert!(matches!(d.step, Step::Wait));
    }

    #[test]
    fn encrypted_device_syncs_while_cloud_is_unchanged() {
        let (key, params) = key_pair(1);
        let on = on_file(&params);
        let d = decide(&local(Mode::On, Some(&on)), Some(&key), Some(&on), false);
        assert!(!d.delete_own);
        assert!(matches!(d.step, Step::Sync));
    }

    // 沿用原口令重新开启只换了编号：本机的密钥照样打得开，换上新编号自动跟上，停下的也一样
    #[test]
    fn same_passphrase_with_a_new_key_id_turns_on_again() {
        let (key, params) = key_pair(1);
        let (_, rotated) = rotate_key_id(&key, &params).unwrap();
        let before = on_file(&params);
        let after = on_file(&rotated);
        let stopped = Mode::Stopped {
            reason: StopReason::Missing,
        };
        for mode in [Mode::On, stopped] {
            let d = decide(&local(mode, Some(&before)), Some(&key), Some(&after), false);
            assert!(d.delete_own);
            assert!(matches!(d.step, Step::TurnOn { ref key, .. } if key.id == rotated.key_id));
        }
    }

    #[test]
    fn new_passphrase_waits_for_unlock() {
        let (key, params) = key_pair(1);
        let (_, other) = key_pair(2);
        let here = local(Mode::On, Some(&on_file(&params)));
        let d = decide(&here, Some(&key), Some(&on_file(&other)), false);
        assert!(d.delete_own);
        assert!(matches!(d.step, Step::Wait));
    }

    // 开和关用的是同一个编号，也要认出云上换了文件
    #[test]
    fn valid_off_proof_turns_off_and_deletes_own_files() {
        let (key, params) = key_pair(1);
        let here = local(Mode::On, Some(&on_file(&params)));
        let d = decide(&here, Some(&key), Some(&off_file(&key)), false);
        assert!(d.delete_own);
        assert!(matches!(d.step, Step::TurnOff));
    }

    #[test]
    fn forged_off_proof_stops_without_deleting() {
        let (key, params) = key_pair(1);
        let here = local(Mode::On, Some(&on_file(&params)));
        let forged = off_file(&test_key(9, 9));
        let d = decide(&here, Some(&key), Some(&forged), false);
        assert!(!d.delete_own);
        assert!(matches!(d.step, Step::Stop(StopReason::BadProof)));
    }

    // 从没拿到过密钥的设备没有级可降：跟着改回明文；已经是明文的照常同步
    #[test]
    fn device_without_a_key_follows_an_off_file() {
        let (key, params) = key_pair(1);
        let off = off_file(&key);
        let waiting = local(Mode::Waiting, Some(&on_file(&params)));
        let d = decide(&waiting, None, Some(&off), false);
        assert!(d.delete_own);
        assert!(matches!(d.step, Step::TurnOff));

        let d = decide(&local(Mode::Off, Some(&off)), None, Some(&off), false);
        assert!(!d.delete_own);
        assert!(matches!(d.step, Step::Sync));
    }
}
