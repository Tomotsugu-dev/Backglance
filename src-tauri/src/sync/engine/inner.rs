//! The data the engine shares: the background loop and `SyncEngine` use the same
//! copy.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;

use super::SyncStatus;
use crate::storage::DbPool;
use crate::sync::cloud::CloudBackend;

/// The sync engine's state: the two databases, the cloud backend, this device's
/// `device_id`, the background loop's task, the status the Devices page reads,
/// and the lock and flag that keep two sync rounds from overlapping.
///
/// The background loop runs in its own `tokio::spawn`ed task and keeps its own
/// handle to this state; commands reach the same state through `SyncEngine`.
/// Hence the `Arc`.
pub(super) struct Inner {
    /// The main database: push reads the outbox and the tables it builds files
    /// from; pull merges downloaded rows back into it.
    pub(super) pool: DbPool,
    /// The memory database, which holds the two optional datasets: chat history
    /// and screen text. When it gives `None`, those two datasets do not sync,
    /// whatever the settings say.
    pub(super) mem: crate::memory::MemoryHandle,
    /// The cloud backend sync uses: Google Drive or WebDAV. Only
    /// [`Paused::replace_cloud`](super::Paused::replace_cloud) replaces it, and a
    /// push or pull round holds `flush_gate` from start to end, so a round uses
    /// one backend throughout.
    pub(super) cloud: std::sync::Mutex<Arc<CloudBackend>>,
    /// This device's `device_id`, a UUID. Every file this device uploads is named
    /// `device.<self_id>.…`, which is how pull tells other devices' files apart.
    pub(super) self_id: String,
    /// The background sync loop while it runs; `None` when it is stopped.
    pub(super) handle: Mutex<Option<JoinHandle<()>>>,
    /// What the Devices page shows: last push and pull times, the latest error,
    /// rows waiting to be pushed, and dead letters.
    pub(super) status: RwLock<SyncStatus>,
    /// Lets only one push or pull pass, or one cloud cleanup (which takes it through
    /// [`SyncEngine::pause_flushes`](super::SyncEngine::pause_flushes)), run at a
    /// time. Running them together loses data: of two concurrent pushes, the slower
    /// overwrites the cloud with older content after the faster has deleted the
    /// outbox rows for the newer changes, so those changes are never uploaded; a
    /// cleanup landing between a push's outbox read and its table read makes the
    /// push upload empty content.
    pub(super) flush_gate: Mutex<()>,
    /// Whether a sync round (push and pull) is running right now. The Devices page
    /// shows "Syncing…" from it, and "Sync now" refuses to start while it is set.
    /// It is only a flag; `flush_gate` does the mutual exclusion.
    pub(super) sync_in_flight: std::sync::atomic::AtomicBool,
    /// Wakes the background loop while it waits for the next round, so that
    /// resuming sync starts a round at once.
    pub(super) wake: tokio::sync::Notify,
    /// Set once this run has deleted, or found absent, this device's cloud copies
    /// of the files it no longer publishes. Push checks it once per launch.
    /// TODO(ADR-0003, ADR-0004): remove together with the cleanup in push.
    pub(super) legacy_cloud_files_checked: AtomicBool,
    /// Whether a recent pull met an encrypted file this device cannot decrypt. The
    /// Devices page then asks the user to turn on encryption or check the
    /// passphrase.
    pub(super) unreadable_ciphertext: AtomicBool,
}

impl Inner {
    pub(super) fn cloud(&self) -> Arc<CloudBackend> {
        Arc::clone(&self.cloud.lock().unwrap())
    }
}
