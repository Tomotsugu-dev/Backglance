//! What a command can do while sync is paused: get the backend, replace it, and
//! remove a device from the cloud.

use std::sync::Arc;

use super::encryption::{self, seal_if_needed};
use super::Inner;
use crate::error::Result;
use crate::sync::cloud::CloudBackend;
use crate::sync::file_name::{FileKind, FileName};
use crate::sync::payload::TombstonePayload;

/// A pause in sync, which ends when this is dropped. Only this hands out and
/// replaces the backend, so a command that holds it uses the backend sync uses,
/// and the backend does not change halfway through.
///
/// Push, pull and `Paused` take turns holding the same lock:
///
/// ```text
/// push    hold → upload → release
/// Paused                          hold → replace backend → release
/// ```
///
/// While holding it, do not sync or pause again: the lock is not reentrant, so
/// it would wait forever.
pub struct Paused<'a> {
    inner: &'a Inner,
    /// The backend when sync was paused. It is kept here so that
    /// [`Self::cloud`] can lend a reference, which cannot be used after `Paused`
    /// is dropped.
    cloud: Arc<CloudBackend>,
    _gate: tokio::sync::MutexGuard<'a, ()>,
}

impl<'a> Paused<'a> {
    /// Waits for the running push or pull to finish, then pauses sync.
    pub(super) async fn begin(inner: &'a Inner) -> Self {
        let gate = inner.flush_gate.lock().await;
        Self {
            inner,
            cloud: inner.cloud(),
            _gate: gate,
        }
    }

    /// Returns the backend sync uses.
    pub fn cloud(&self) -> &CloudBackend {
        &self.cloud
    }

    /// Replaces the backend sync uses. Call it after the backend switch commits.
    pub fn replace_cloud(&mut self, cloud: CloudBackend) {
        let cloud = Arc::new(cloud);
        *self.inner.cloud.lock().unwrap() = Arc::clone(&cloud);
        self.cloud = cloud;
    }

    /// Uploads a tombstone for `device_id`, sealed when encryption is on, then
    /// deletes the other files of that device from the cloud.
    pub async fn remove_device(&self, device_id: &str, cleared_at: &str) -> Result<u64> {
        let key = encryption::active_key(&self.inner.pool).await?;
        let tombstone_name = FileName {
            device_id: device_id.to_string(),
            kind: FileKind::Tombstone,
        }
        .to_file_name();
        let plain = serde_json::to_vec(&TombstonePayload {
            cleared_at: cleared_at.to_string(),
        })?;
        let body = seal_if_needed(key.as_ref(), &tombstone_name, plain)?;
        self.cloud
            .remove_device(device_id, &tombstone_name, &body)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::DbPool;
    use crate::sync::engine::SyncEngine;
    use crate::sync::file_name::Dataset;

    /// 暂停期间换了后端，再从同一个 `Paused` 取，拿到的是新后端。
    #[tokio::test]
    async fn paused_cloud_is_the_replaced_backend() {
        use crate::sync::cloud::drive::{DriveClient, InMemoryDriveStore};
        use crate::sync::cloud::webdav::{FakeDav, WebDavClient};
        let pool = DbPool::open_in_memory().await.unwrap();
        let drive = DriveClient::with_fake_drive(Arc::new(InMemoryDriveStore::new()), pool.clone());
        let engine = SyncEngine::with_backend(
            pool.clone(),
            crate::memory::MemoryHandle::default(),
            CloudBackend::from(drive),
            "device-a".into(),
        );
        let webdav = || {
            let dav = Arc::new(FakeDav::new());
            CloudBackend::from(WebDavClient::with_fake_server(
                dav,
                pool.clone(),
                "device-a".into(),
            ))
        };
        let webdav_cursor = webdav().pull_cursor_name(Dataset::Core);

        let mut paused = engine.pause_flushes().await;
        assert_ne!(
            paused.cloud().pull_cursor_name(Dataset::Core),
            webdav_cursor
        );
        paused.replace_cloud(webdav());
        assert_eq!(
            paused.cloud().pull_cursor_name(Dataset::Core),
            webdav_cursor
        );
    }
}
