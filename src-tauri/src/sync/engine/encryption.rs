//! Sync encryption inside the sync engine (ADR-0023).
//!
//! Stores this device's encryption state, checks the cloud before each round, carries out a
//! change this device started, and runs the user's actions: turn on, reset, turn off, unlock
//! and recover. Every write and every round start runs while [`SyncEngine`]'s `flush_gate` is
//! held.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::Serialize;

use super::Inner;
use crate::error::{Error, Result};
use crate::repo::outbox::enqueue_every_file;
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};
use crate::sync::cloud::{CloudBackend, DeleteScope};
use crate::sync::encryption::{
    self, decide, EncryptionFile, EncryptionMode, KeyParams, LocalState, Mode, OpenResult, Step,
    StopReason, SyncKey, ENCRYPTION_FILE,
};
use crate::sync::file_name::{FileKind, FileName};
use crate::sync::local_key::{aes_decrypt, aes_encrypt, derive_master_key};
use crate::sync::payload::TombstonePayload;

// ───── Public types, for SyncEngine and the Devices page ─────

/// Whether this round pushes and pulls; [`prepare_round`] gives it to the engine.
pub(super) enum RoundPlan {
    /// Push and pull as usual: `Some` encrypts with this key, `None` sends plain text.
    Proceed(Option<SyncKey>),
    /// Neither push nor pull this round.
    Hold,
}

/// Where the key comes from when encryption is turned on or the passphrase is reset.
pub enum EnableSource {
    /// A new passphrase: turning on for the first time, a passphrase the user chose, or a reset.
    NewPassphrase(String),
    /// The key this device kept, after it stopped. It gets a new `KeyId`.
    ReuseLocalKey,
}

/// The encryption state on the Devices page, in [`super::SyncStatus::encryption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionStatus {
    pub state: EncryptionUiState,
    /// Progress of the full re-upload after turning on, resetting or unlocking; `None` if
    /// nothing is re-uploading.
    pub reupload: Option<ReuploadProgress>,
}

impl Default for EncryptionStatus {
    fn default() -> Self {
        Self {
            state: EncryptionUiState::Off,
            reupload: None,
        }
    }
}

/// The re-upload progress bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReuploadProgress {
    pub done: u64,
    pub total: u64,
}

/// Whether the change this device started turns encryption on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeTarget {
    On,
    Off,
}

/// Which step the change this device started is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeStep {
    /// Deleting the old cloud data files.
    Clearing,
    /// The old files are deleted; writing the final `encryption.json`.
    Writing,
}

/// Why this device stopped, for the Devices page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EncryptionStopReason {
    Missing,
    BadProof,
}

impl From<StopReason> for EncryptionStopReason {
    fn from(r: StopReason) -> Self {
        match r {
            StopReason::Missing => Self::Missing,
            StopReason::BadProof => Self::BadProof,
        }
    }
}

/// The five states of the encryption section on the Devices page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EncryptionUiState {
    Off,
    On,
    Changing {
        target: ChangeTarget,
        step: ChangeStep,
    },
    Waiting {
        #[serde(rename = "keyVerified")]
        key_verified: bool,
        #[serde(rename = "cloudClearing")]
        cloud_clearing: bool,
    },
    Stopped {
        reason: EncryptionStopReason,
    },
}

// ───── Round start and this device's change (the caller holds flush_gate) ─────

/// Runs before each round's push and pull. If this device is turning encryption on or off, or
/// resetting the passphrase, finishes that; otherwise reads the cloud `encryption.json` and
/// updates this device's state as [`decide`] says.
pub(super) async fn prepare_round(inner: &Arc<Inner>, cloud: &CloudBackend) -> Result<RoundPlan> {
    let row = load_row(&inner.pool).await?;
    if matches!(row.state.mode, Mode::Changing { .. }) {
        return advance_change(inner, cloud, row).await;
    }
    let remote = cloud
        .read_root_file(ENCRYPTION_FILE)
        .await?
        .map(|bytes| EncryptionFile::parse(&bytes))
        .transpose()?;
    let decision = decide(&row.state, row.sync_key(), remote.as_ref(), row.new_backend);
    if decision.delete_own && !inner.self_id.is_empty() {
        cloud
            .delete_device_files(DeleteScope::Device(&inner.self_id))
            .await?;
    }
    apply_step(inner, cloud, row, decision.step, remote).await
}

/// Updates this device's state as [`decide`] says, and records the cloud file read this round.
async fn apply_step(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    row: LoadedRow,
    step: Step,
    remote: Option<EncryptionFile>,
) -> Result<RoundPlan> {
    let reupload = matches!(step, Step::TurnOn { .. } | Step::TurnOff);
    let mut state = LocalState {
        seen: remote,
        ..row.state.clone()
    };
    let (key, plan) = match step {
        Step::Sync => (KeyUpdate::Keep, RoundPlan::Proceed(row.active_key())),
        Step::Wait => {
            state.mode = Mode::Waiting;
            (KeyUpdate::Keep, RoundPlan::Hold)
        }
        Step::Stop(reason) => {
            state.mode = Mode::Stopped { reason };
            (KeyUpdate::Keep, RoundPlan::Hold)
        }
        Step::TurnOn { key, params } => {
            state.mode = Mode::On;
            let plan = RoundPlan::Proceed(Some(key.clone()));
            (KeyUpdate::Set(key, params), plan)
        }
        Step::TurnOff => {
            state.mode = Mode::Off;
            (KeyUpdate::Clear, RoundPlan::Proceed(None))
        }
        Step::Republish => return republish(inner, cloud, row).await,
    };
    if state != row.state || row.new_backend {
        save_row(&inner.pool, &inner.self_id, state, key, reupload).await?;
    }
    Ok(plan)
}

/// Turns encryption on in the new backend with this device's key and key id, within this round.
async fn republish(inner: &Arc<Inner>, cloud: &CloudBackend, row: LoadedRow) -> Result<RoundPlan> {
    let Some((_, params)) = &row.key else {
        return Err(Error::Other("no local key to republish".into()));
    };
    let target = EncryptionFile::on(params.clone(), true);
    let state = start_change(inner, row.state.clone(), target, KeyUpdate::Keep).await?;
    advance_change(inner, cloud, LoadedRow { state, ..row }).await
}

/// Carries on with the change this device started. If it fails halfway, the next round goes on
/// from the step it recorded.
async fn advance_change(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    row: LoadedRow,
) -> Result<RoundPlan> {
    let Mode::Changing { target, cleared } = row.state.mode.clone() else {
        return Err(Error::Other("no encryption change to advance".into()));
    };
    let key = row.sync_key().cloned();
    // Turning on without a key would upload plain text as if it were encrypted
    if matches!(target.mode, EncryptionMode::On(_)) && key.is_none() {
        return Err(Error::Other("no local key to turn encryption on".into()));
    }
    if !cleared {
        clear_cloud(inner, cloud, &target, key.as_ref()).await?;
        let mode = Mode::Changing {
            target: target.clone(),
            cleared: true,
        };
        let state = LocalState {
            mode,
            ..row.state.clone()
        };
        save_row(&inner.pool, &inner.self_id, state, KeyUpdate::Keep, false).await?;
    }
    finish_change(inner, cloud, row.state, target, key).await
}

/// Clears the cloud: writes `clearing = true` so other devices stop, deletes every device's
/// data files, then writes the tombstones back in the new format.
async fn clear_cloud(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    target: &EncryptionFile,
    key: Option<&SyncKey>,
) -> Result<()> {
    cloud
        .write_root_file(ENCRYPTION_FILE, &target.to_bytes()?)
        .await?;
    let tombstones = collect_tombstones(&inner.pool, cloud, key).await?;
    cloud
        .delete_device_files(DeleteScope::AllDeviceFiles)
        .await?;
    for (device_id, cleared_at) in &tombstones {
        let name = FileName {
            device_id: device_id.clone(),
            kind: FileKind::Tombstone,
        }
        .to_file_name();
        let plain = serde_json::to_vec(&TombstonePayload {
            cleared_at: cleared_at.clone(),
        })?;
        let body = encryption::seal_if_needed(key, &name, plain)?;
        cloud.upsert_by_name(&name, &body).await?;
    }
    Ok(())
}

/// Writes the final `encryption.json`, switches this device on or off, and uploads everything
/// again.
async fn finish_change(
    inner: &Arc<Inner>,
    cloud: &CloudBackend,
    state: LocalState,
    target: EncryptionFile,
    key: Option<SyncKey>,
) -> Result<RoundPlan> {
    let done = target.finish_clearing();
    cloud
        .write_root_file(ENCRYPTION_FILE, &done.to_bytes()?)
        .await?;
    let on = matches!(done.mode, EncryptionMode::On(_));
    let state = LocalState {
        mode: if on { Mode::On } else { Mode::Off },
        seen: Some(done),
        ..state
    };
    save_row(&inner.pool, &inner.self_id, state, KeyUpdate::Keep, true).await?;
    Ok(RoundPlan::Proceed(if on { key } else { None }))
}

/// Collects the removed devices this device knows and the tombstones it can read in the cloud,
/// keeping the latest `cleared_at` for each `device_id`.
///
/// `devices.deleted_at` is read too: if the app quits after the clearing but before it records
/// `cleared = true`, the next run still writes every tombstone back.
async fn collect_tombstones(
    pool: &DbPool,
    cloud: &CloudBackend,
    candidate_key: Option<&SyncKey>,
) -> Result<BTreeMap<String, String>> {
    let mut map: BTreeMap<String, String> = pool
        .0
        .call(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT device_id, deleted_at FROM devices
                      WHERE deleted_at IS NOT NULL AND deleted_at != ''",
                )
                .db()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(rows.into_iter().collect())
        })
        .await?;

    for f in cloud.list_tombstones().await? {
        let Some(FileName {
            device_id,
            kind: FileKind::Tombstone,
        }) = FileName::parse(&f.name)
        else {
            continue;
        };
        let raw = match cloud.download(&f.id).await {
            Ok(b) => b,
            Err(e) if cloud.is_not_found(&e) => continue,
            Err(e) => return Err(e),
        };
        let plain = match encryption::open_file(None, &f.name, raw.clone()) {
            OpenResult::Ready(p) => Some(p),
            _ => match candidate_key {
                Some(k) => match encryption::open_file(Some(k), &f.name, raw) {
                    OpenResult::Ready(p) => Some(p),
                    _ => None,
                },
                None => None,
            },
        };
        let Some(plain) = plain else {
            continue;
        };
        if let Ok(payload) = serde_json::from_slice::<TombstonePayload>(&plain) {
            if !payload.cleared_at.is_empty() {
                map.entry(device_id)
                    .and_modify(|cur| {
                        if payload.cleared_at > *cur {
                            *cur = payload.cleared_at.clone();
                        }
                    })
                    .or_insert(payload.cleared_at);
            }
        }
    }

    Ok(map)
}

// ───── The user's four actions: write locally and wake the loop, no network ─────

/// Turns encryption on, resets the passphrase, or turns it on again with the old passphrase
/// after this device stopped.
///
/// A new passphrase is derived with Argon2id in `spawn_blocking`, without holding `flush_gate`.
pub(super) async fn enable(inner: &Arc<Inner>, source: EnableSource) -> Result<()> {
    let derived = match source {
        EnableSource::NewPassphrase(passphrase) => Some(derive_new_key(passphrase).await?),
        EnableSource::ReuseLocalKey => None,
    };
    {
        let _gate = inner.flush_gate.lock().await;
        let row = load_row(&inner.pool).await?;
        ensure_idle(&row)?;
        let (key, params) = match derived {
            Some(pair) => pair,
            None => reuse_local_key(&row)?,
        };
        let target = EncryptionFile::on(params.clone(), true);
        start_change(inner, row.state, target, KeyUpdate::Set(key, params)).await?;
    }
    inner.wake.notify_one();
    Ok(())
}

/// Turns encryption off: makes the off proof with the current key now; the loop clears the
/// cloud and then syncs plain text.
pub(super) async fn disable(inner: &Arc<Inner>) -> Result<()> {
    {
        let _gate = inner.flush_gate.lock().await;
        let row = load_row(&inner.pool).await?;
        ensure_idle(&row)?;
        let key = match (&row.state.mode, row.sync_key()) {
            (Mode::Off, _) => return Ok(()),
            (Mode::On, Some(key)) => key,
            _ => return Err(Error::InvalidInput("请先完成解锁或恢复后再关闭加密")),
        };
        let target = EncryptionFile::off(encryption::create_off_proof(key)?, true);
        start_change(inner, row.state.clone(), target, KeyUpdate::Clear).await?;
    }
    inner.wake.notify_one();
    Ok(())
}

/// Takes the passphrase while waiting for it. Derives and checks the key outside the lock, then
/// takes the lock and stores the key. If the cloud is still being cleared, keeps waiting;
/// otherwise turns encryption on and uploads everything again.
pub(super) async fn unlock(inner: &Arc<Inner>, passphrase: String) -> Result<()> {
    let params = waiting_params(&load_row(&inner.pool).await?)?;
    let expected = params.key_id;
    let key = tokio::task::spawn_blocking(move || encryption::unlock(&passphrase, &params))
        .await
        .map_err(|e| Error::Other(format!("join kdf task: {e}")))??;
    {
        let _gate = inner.flush_gate.lock().await;
        let row = load_row(&inner.pool).await?;
        let params = waiting_params(&row)?;
        if params.key_id != expected {
            return Err(Error::WrongPassphrase);
        }
        let clearing = row.state.seen.as_ref().is_some_and(|f| f.clearing);
        let state = LocalState {
            mode: if clearing { Mode::Waiting } else { Mode::On },
            ..row.state
        };
        let key = KeyUpdate::Set(key, params);
        save_row(&inner.pool, &inner.self_id, state, key, !clearing).await?;
    }
    inner.wake.notify_one();
    Ok(())
}

/// After this device stopped, the user chose plain text on this device only: leaves the cloud
/// alone, deletes the local key, and uploads everything again.
pub(super) async fn disable_locally(inner: &Arc<Inner>) -> Result<()> {
    {
        let _gate = inner.flush_gate.lock().await;
        let row = load_row(&inner.pool).await?;
        ensure_idle(&row)?;
        match row.state.mode {
            Mode::Off => return Ok(()),
            Mode::Stopped { .. } => {}
            _ => return Err(Error::InvalidInput("仅在加密异常停止时支持本机关闭")),
        }
        let state = LocalState {
            mode: Mode::Off,
            ..row.state
        };
        save_row(&inner.pool, &inner.self_id, state, KeyUpdate::Clear, true).await?;
    }
    inner.wake.notify_one();
    Ok(())
}

/// Derives a new key on a blocking thread, since Argon2id takes hundreds of milliseconds. A
/// passphrase that is too short fails before any derivation.
async fn derive_new_key(passphrase: String) -> Result<(SyncKey, KeyParams)> {
    tokio::task::spawn_blocking(move || encryption::create_key(&passphrase))
        .await
        .map_err(|e| Error::Other(format!("join kdf task: {e}")))?
}

/// Keeps the old passphrase: the same key with a new key id. Only while on or stopped.
fn reuse_local_key(row: &LoadedRow) -> Result<(SyncKey, KeyParams)> {
    match (&row.state.mode, &row.key) {
        (Mode::On | Mode::Stopped { .. }, Some((key, params))) => {
            encryption::rotate_key_id(key, params)
        }
        _ => Err(Error::InvalidInput("本机密钥不可用，请设置新口令")),
    }
}

/// Returns the cloud's key parameters while waiting for the passphrase; an error otherwise.
fn waiting_params(row: &LoadedRow) -> Result<KeyParams> {
    ensure_idle(row)?;
    match (&row.state.mode, row.state.seen.as_ref().map(|f| &f.mode)) {
        (Mode::Waiting, Some(EncryptionMode::On(params))) => Ok(params.clone()),
        _ => Err(Error::InvalidInput("当前无需输入同步口令")),
    }
}

/// Refuses any other action while this device is turning encryption on or off, or resetting the
/// passphrase.
fn ensure_idle(row: &LoadedRow) -> Result<()> {
    match row.state.mode {
        Mode::Changing { .. } => Err(Error::EncryptionBusy),
        _ => Ok(()),
    }
}

/// Records the change this device starts, and returns the recorded state.
async fn start_change(
    inner: &Arc<Inner>,
    state: LocalState,
    target: EncryptionFile,
    key: KeyUpdate,
) -> Result<LocalState> {
    let state = LocalState {
        mode: Mode::Changing {
            target,
            cleared: false,
        },
        ..state
    };
    save_row(&inner.pool, &inner.self_id, state.clone(), key, false).await?;
    Ok(state)
}

// ───── Engine helpers: status, busy check, tombstone key, plain-text devices ─────

/// The encryption state for the Devices page. If it cannot be read, shows encryption as off.
pub(super) async fn status(pool: &DbPool, unsent: u64) -> EncryptionStatus {
    let Ok(row) = load_row(pool).await else {
        return EncryptionStatus::default();
    };
    let state = match &row.state.mode {
        Mode::Off => EncryptionUiState::Off,
        Mode::On => EncryptionUiState::On,
        Mode::Changing { target, cleared } => EncryptionUiState::Changing {
            target: match target.mode {
                EncryptionMode::On(_) => ChangeTarget::On,
                EncryptionMode::Off(_) => ChangeTarget::Off,
            },
            step: if *cleared {
                ChangeStep::Writing
            } else {
                ChangeStep::Clearing
            },
        },
        Mode::Waiting => waiting_status(&row),
        Mode::Stopped { reason } => EncryptionUiState::Stopped {
            reason: (*reason).into(),
        },
    };
    // Re-upload progress shows only while encryption is on
    let reupload = (row.state.mode == Mode::On && unsent > 0)
        .then_some(row.state.reupload_total)
        .flatten()
        .map(|total| ReuploadProgress {
            done: total.saturating_sub(unsent),
            total,
        });
    EncryptionStatus { state, reupload }
}

/// The two hints on the Devices page while waiting: whether this device's key matches the cloud,
/// and whether the cloud is being cleared.
fn waiting_status(row: &LoadedRow) -> EncryptionUiState {
    let seen = row.state.seen.as_ref();
    let key_verified = match seen.map(|f| &f.mode) {
        Some(EncryptionMode::On(params)) => row.sync_key().is_some_and(|k| k.id == params.key_id),
        // Waiting for encryption to turn off: there is no passphrase to enter
        _ => true,
    };
    EncryptionUiState::Waiting {
        key_verified,
        cloud_clearing: seen.is_some_and(|f| f.clearing),
    }
}

/// Removes the re-upload progress once nothing is waiting or failed.
pub(super) async fn clear_reupload_if_done(pool: &DbPool) -> Result<()> {
    let row = load_row(pool).await?;
    if row.state.reupload_total.is_none() {
        return Ok(());
    }
    let state = LocalState {
        reupload_total: None,
        ..row.state
    };
    save_row(pool, "", state, KeyUpdate::Keep, false).await
}

/// Checks before changing backends: refuses while this device is turning encryption on or off,
/// or resetting the passphrase.
pub(super) async fn assert_not_changing(pool: &DbPool) -> Result<()> {
    ensure_idle(&load_row(pool).await?)
}

/// The key for the tombstone when removing a device: `None` while syncing plain text. Any state
/// other than off or on is refused.
pub(super) async fn active_key_for_tombstone(pool: &DbPool) -> Result<Option<SyncKey>> {
    let row = load_row(pool).await?;
    match row.state.mode {
        Mode::Off => Ok(None),
        Mode::On if row.key.is_some() => Ok(row.active_key()),
        _ => Err(Error::EncryptionBusy),
    }
}

/// Reads the ids of devices that still upload plain text and need an update. Pull reads it once
/// per round.
pub(super) async fn plaintext_peer_ids(pool: &DbPool) -> Result<HashSet<String>> {
    pool.0
        .call(|conn| {
            let mut stmt = conn
                .prepare("SELECT device_id FROM sync_plaintext_peers")
                .db()?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .db()?
                .collect::<rusqlite::Result<HashSet<_>>>()
                .db()?;
            Ok(rows)
        })
        .await
        .map_err(Into::into)
}

/// Records that another device uploaded plain text while encryption is on, so the Devices page
/// shows it needs an update.
pub(super) async fn mark_plaintext_peer(
    pool: &DbPool,
    device_id: &str,
    cache: &mut HashSet<String>,
) -> Result<()> {
    let id = device_id.to_string();
    let now = utc_now_rfc3339();
    pool.0
        .call(move |conn| {
            conn.execute(
                "INSERT INTO sync_plaintext_peers(device_id, last_seen_at) VALUES(?1, ?2)
                 ON CONFLICT(device_id) DO UPDATE SET last_seen_at = excluded.last_seen_at",
                rusqlite::params![id, now],
            )
            .db()?;
            Ok(())
        })
        .await?;
    cache.insert(device_id.to_string());
    Ok(())
}

/// Once a device's valid ciphertext arrives, removes it from the plain-text list if it is there.
pub(super) async fn clear_plaintext_peer_if_listed(
    pool: &DbPool,
    device_id: &str,
    cache: &mut HashSet<String>,
) -> Result<()> {
    if !cache.contains(device_id) {
        return Ok(());
    }
    let id = device_id.to_string();
    pool.0
        .call(move |conn| {
            conn.execute(
                "DELETE FROM sync_plaintext_peers WHERE device_id = ?1",
                [id],
            )
            .db()?;
            Ok(())
        })
        .await?;
    cache.remove(device_id);
    Ok(())
}

// ───── Reading and writing the row, and encrypting the stored key ─────

/// The one row of `sync_encryption`.
struct LoadedRow {
    state: LocalState,
    /// This device's key and its public parameters. Also `None` if the key cannot be decrypted,
    /// for example after reinstalling the system.
    key: Option<(SyncKey, KeyParams)>,
    /// This device just changed backends and has not decided on the new one yet.
    new_backend: bool,
}

impl LoadedRow {
    fn sync_key(&self) -> Option<&SyncKey> {
        self.key.as_ref().map(|(key, _)| key)
    }

    /// The key for a normal push and pull; there is one only while encryption is on.
    fn active_key(&self) -> Option<SyncKey> {
        self.sync_key()
            .filter(|_| self.state.mode == Mode::On)
            .cloned()
    }
}

/// How to change the stored key.
enum KeyUpdate {
    Keep,
    /// Store this key and its public parameters instead.
    Set(SyncKey, KeyParams),
    Clear,
}

async fn load_row(pool: &DbPool) -> Result<LoadedRow> {
    let (state_json, key_enc, key_params, new_backend) = pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT state_json, key_enc, key_params, backend_switched
                   FROM sync_encryption WHERE id = 1",
                [],
                |r| {
                    let row: (String, Option<Vec<u8>>, Option<String>, bool) =
                        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                    Ok(row)
                },
            )
            .db()
        })
        .await?;
    let key = match (key_enc, key_params) {
        (Some(blob), Some(params)) => read_key(&blob, &params)?,
        _ => None,
    };
    Ok(LoadedRow {
        state: serde_json::from_str(&state_json)?,
        key,
        new_backend,
    })
}

/// Decrypts the stored key. If this device's master key changed (a reinstalled system, a new
/// user folder), it cannot, and there is no key.
fn read_key(blob: &[u8], params: &str) -> Result<Option<(SyncKey, KeyParams)>> {
    let params: KeyParams = serde_json::from_str(params)?;
    match decrypt_sync_key(params.key_id, blob) {
        Ok(key) => Ok(Some((key, params))),
        Err(e) => {
            log::debug!("sync encryption: the stored sync key cannot be decrypted ({e})");
            Ok(None)
        }
    }
}

/// Writes this device's state and key. With `reupload`, queues every local file for upload in
/// the same transaction. Any write counts as having decided on the new backend.
async fn save_row(
    pool: &DbPool,
    self_id: &str,
    mut state: LocalState,
    key: KeyUpdate,
    reupload: bool,
) -> Result<()> {
    let key: Option<(Option<Vec<u8>>, Option<String>)> = match key {
        KeyUpdate::Keep => None,
        KeyUpdate::Clear => Some((None, None)),
        KeyUpdate::Set(key, params) => Some((
            Some(encrypt_sync_key(&key)?),
            Some(serde_json::to_string(&params)?),
        )),
    };
    let self_id = self_id.to_string();
    pool.0
        .call(move |conn| {
            let tx = conn.transaction().db()?;
            if reupload {
                state.reupload_total = requeue_everything(&tx, &self_id).db()?;
            }
            let json = serde_json::to_string(&state)
                .map_err(|e| crate::storage::DbError::Other(Box::new(e)))?;
            tx.execute(
                "UPDATE sync_encryption SET state_json = ?1, backend_switched = 0 WHERE id = 1",
                [json],
            )
            .db()?;
            if let Some((blob, params)) = key {
                tx.execute(
                    "UPDATE sync_encryption SET key_enc = ?1, key_params = ?2 WHERE id = 1",
                    rusqlite::params![blob, params],
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Queues every local file for upload and returns how many rows wait. Also deletes the push
/// fingerprints of the optional datasets, so they upload again too, and empties the plain-text
/// device list.
fn requeue_everything(tx: &rusqlite::Transaction, self_id: &str) -> rusqlite::Result<Option<u64>> {
    tx.execute("DELETE FROM sync_plaintext_peers", [])?;
    if self_id.is_empty() {
        return Ok(None);
    }
    tx.execute(
        "DELETE FROM sync_cursor WHERE entity LIKE 'push.%' OR entity LIKE 'webdav.%.push.%'",
        [],
    )?;
    enqueue_every_file(tx, self_id)?;
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))?;
    Ok(u64::try_from(total).ok().filter(|&n| n > 0))
}

fn encrypt_sync_key(key: &SyncKey) -> Result<Vec<u8>> {
    aes_encrypt(&derive_master_key()?, key.as_bytes())
}

fn decrypt_sync_key(id: encryption::KeyId, blob: &[u8]) -> Result<SyncKey> {
    let raw = aes_decrypt(&derive_master_key()?, blob)?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| Error::Crypto("stored sync key length"))?;
    Ok(SyncKey::from_bytes(id, bytes))
}
