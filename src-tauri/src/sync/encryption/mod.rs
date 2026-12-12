//! End-to-end encryption of sync files (ADR-0023).
//!
//! Nothing here reads or writes the database or talks to the cloud:
//! - `key`: random passphrases, Argon2id key derivation, verifiers and off proofs;
//! - `envelope`: sealing and opening one data file;
//! - `file`: the format of the cloud `encryption.json`;
//! - `state`: the encryption state that this device keeps;
//! - `decide`: what each sync round does.

pub(crate) mod decide;
pub(crate) mod envelope;
pub(crate) mod file;
pub(crate) mod key;
pub(crate) mod state;

pub(crate) use decide::{decide, Step};
pub(crate) use envelope::{open_file, seal_if_needed, OpenResult};
pub(crate) use file::{EncryptionFile, EncryptionMode, KeyId, KeyParams, ENCRYPTION_FILE};
pub(crate) use key::{
    create_key, create_off_proof, generate_passphrase, rotate_key_id, unlock, SyncKey,
};
pub(crate) use state::{LocalState, Mode, StopReason};
