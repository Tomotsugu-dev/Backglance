//! Sync engine: once signed in, runs push and pull in the background on a
//! timer. The backend sets the intervals.
//!
//! When the user pauses sync, the background loop neither pushes nor pulls.
//! "Sync now" still works.
//!
//! - push: rewrites the files this device changed in the cloud, each one whole.
//! - pull: merges the files other devices wrote to the cloud into the local
//!   database.
//!
//! Push and pull both ask [`enabled_datasets`] which datasets sync this round.

mod encryption;
mod inner;
mod io;
mod paused;
mod pull;
mod push;
mod round;
mod status;

#[cfg(test)]
mod e2e_tests;

pub use encryption::generate_passphrase;
pub use paused::Paused;
pub use status::SyncStatus;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock};

use crate::error::{Error, Result};
use crate::repo::{outbox, sync_versions};
use crate::storage::DbPool;
use crate::sync::cloud::CloudBackend;
use inner::Inner;
use round::{enabled_datasets, run_loop, Round};

/// The sync engine's public handle. One instance per process, registered with
/// `app.manage(Arc::new(SyncEngine::new))`.
pub struct SyncEngine {
    inner: Arc<Inner>,
}

impl SyncEngine {
    /// Used at app startup: the backend is built from `auth_state`.
    pub async fn new(pool: DbPool, mem: crate::memory::MemoryHandle) -> Self {
        let self_id = crate::device::self_id().unwrap_or("").to_string();
        let cloud = CloudBackend::from_auth_state(pool.clone(), self_id.clone()).await;
        Self::with_backend(pool, mem, cloud, self_id)
    }

    /// Test entry: takes the backend and the device id, so one process can run
    /// several independent devices against the in-memory cloud.
    pub fn with_backend(
        pool: DbPool,
        mem: crate::memory::MemoryHandle,
        cloud: CloudBackend,
        self_id: String,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                mem,
                cloud: std::sync::Mutex::new(Arc::new(cloud)),
                self_id,
                handle: Mutex::new(None),
                status: RwLock::new(SyncStatus::default()),
                sync_in_flight: std::sync::atomic::AtomicBool::new(false),
                wake: tokio::sync::Notify::new(),
                flush_gate: Mutex::new(()),
                legacy_cloud_files_checked: AtomicBool::new(false),
                unreadable_ciphertext: AtomicBool::new(false),
            }),
        }
    }

    /// Pauses sync: waits for the running push or pull to finish, and holds back
    /// new ones until the returned guard is dropped. A command that changes the
    /// tables or replaces the backend holds it from start to end; see
    /// `Inner::flush_gate` for why.
    pub async fn pause_flushes(&self) -> Paused<'_> {
        Paused::begin(&self.inner).await
    }

    /// For tests: returns the backend without pausing sync, for example to read
    /// a cursor name.
    #[cfg(test)]
    pub(crate) fn cloud(&self) -> Arc<CloudBackend> {
        self.inner.cloud()
    }

    /// Returns this device's `device_id`.
    pub fn self_id(&self) -> &str {
        &self.inner.self_id
    }

    /// Starts the background push/pull loop.
    pub async fn start(&self) {
        let mut h = self.inner.handle.lock().await;
        if h.is_some() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        *h = Some(tokio::spawn(async move {
            run_loop(inner).await;
        }));
        log::info!("sync engine 已启动");
    }

    /// Stops the background push/pull loop.
    #[allow(dead_code)]
    pub async fn stop(&self) {
        let mut h = self.inner.handle.lock().await;
        if let Some(handle) = h.take() {
            handle.abort();
            log::info!("sync engine 已停止");
        }
    }

    /// Returns whether the background loop has started. Without a sign-in it
    /// has started too: the loop keeps running and skips every round.
    pub async fn is_running(&self) -> bool {
        self.inner.handle.lock().await.is_some()
    }

    /// Clears the last error the Devices page shows. Call it after a new sign-in:
    /// otherwise it stays until a push uploads something, and all that time the
    /// Devices page asks to sign in again.
    pub async fn clear_last_error(&self) {
        self.inner.status.write().await.last_error = None;
    }

    /// Returns the sync status the Devices page shows.
    pub async fn status(&self) -> SyncStatus {
        let mut s = self.inner.status.read().await.clone();
        s.running = self.is_running().await;
        s.paused = crate::repo::settings::load(&self.inner.pool)
            .await
            .is_ok_and(|c| c.sync_paused);
        s.sync_in_flight = self
            .inner
            .sync_in_flight
            .load(std::sync::atomic::Ordering::SeqCst);
        s.pending = outbox::count_pending(&self.inner.pool).await.unwrap_or(0);
        s.dead_letter = outbox::count_dead_letter(&self.inner.pool)
            .await
            .unwrap_or(0);
        s.encryption = encryption::status(
            &self.inner.pool,
            s.pending + s.dead_letter,
            self.inner.unreadable_ciphertext.load(Ordering::Relaxed),
        )
        .await;
        s.update_required = sync_versions::update_required(&self.inner.pool)
            .await
            .unwrap_or(None);
        s
    }

    /// 开启本机端到端加密或更换同步口令（纯本地落盘并叫醒后台循环）。
    pub async fn enable_encryption(&self, passphrase: String) -> Result<()> {
        encryption::enable(&self.inner, passphrase).await
    }

    /// 关闭本机端到端加密（清空本机云端旧密文并重传明文，不影响其他设备）。
    pub async fn disable_encryption(&self) -> Result<()> {
        encryption::disable(&self.inner).await
    }

    /// Syncs now, without waiting for the background loop.
    ///
    /// Pushes until no outbox row is left to upload, then pulls once. It works
    /// while sync is paused too.
    ///
    /// # Errors
    ///
    /// A round is already running: [`Error::InvalidInput`]
    pub async fn sync_now(&self) -> Result<()> {
        // A round is already running: refuse, do not queue. That round is already
        // syncing, so another one right after it is no use. The Devices page
        // disables the button during a sync; this only stops two starts at the
        // same moment.
        if self
            .inner
            .sync_in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::InvalidInput("同步已在进行中"));
        }
        // Clear the previous error, or the UI keeps showing it after a success.
        self.clear_last_error().await;

        let Some(round) = Round::begin(&self.inner).await? else {
            return Ok(());
        };
        while round.push().await? > 0 {}
        round.pull().await
    }

    /// Resets every row that has failed and makes it due now, then runs a round
    /// of sync.
    ///
    /// # Errors
    ///
    /// A round is already running:
    /// [`Error::InvalidInput`](crate::error::Error::InvalidInput). The rows are
    /// reset all the same, and the round after that one uploads them.
    pub async fn retry_failed(&self) -> Result<()> {
        outbox::retry_now(&self.inner.pool).await?;
        self.sync_now().await
    }

    /// Pauses or resumes background sync on this device, also across restarts.
    ///
    /// Pausing clears the last error. Resuming starts a round at once, without
    /// waiting for the next one.
    pub async fn set_sync_paused(&self, paused: bool) -> Result<()> {
        let mut cfg = crate::repo::settings::load(&self.inner.pool).await?;
        cfg.sync_paused = paused;
        crate::repo::settings::save(&self.inner.pool, &cfg).await?;
        if paused {
            self.clear_last_error().await;
        } else {
            self.inner.wake.notify_one();
        }
        Ok(())
    }
}
