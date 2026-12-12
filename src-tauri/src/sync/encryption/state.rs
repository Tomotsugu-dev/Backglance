//! The sync encryption state that this device keeps (ADR-0023). The key and its public
//! parameters are stored apart, not here.

use serde::{Deserialize, Serialize};

use super::file::EncryptionFile;

/// This device's encryption state, stored whole in `sync_encryption.state_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LocalState {
    pub mode: Mode,
    /// The cloud `encryption.json` that this device last acted on; `None` if the cloud had none.
    pub seen: Option<EncryptionFile>,
    /// How many rows were waiting to upload when the full re-upload began; `None` if no
    /// re-upload is running.
    pub reupload_total: Option<u64>,
}

/// How this device syncs now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Mode {
    /// Syncs plain text.
    #[default]
    Off,
    /// Syncs encrypted files.
    On,
    /// Neither pushes nor pulls: waits for the passphrase, or for another device to clear the
    /// cloud.
    Waiting,
    /// Neither pushes nor pulls: the cloud file seems to ask this device to send plain text, so
    /// the user decides.
    Stopped { reason: StopReason },
    /// This device is turning encryption on or off, or resetting the passphrase. `target` is the
    /// file to write to the cloud at the end; `cleared` means the old cloud files are all deleted.
    Changing {
        target: EncryptionFile,
        cleared: bool,
    },
}

/// Why this device stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StopReason {
    /// `encryption.json` is gone from the cloud.
    Missing,
    /// The cloud says encryption is off, but this device cannot verify the proof that comes with
    /// it.
    BadProof,
}
