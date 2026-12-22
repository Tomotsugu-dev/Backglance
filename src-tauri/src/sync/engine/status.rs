//! The sync status the Devices page shows, and the prefixes of its error text.

use serde::Serialize;

use super::encryption::EncryptionStatus;
use super::Inner;
use crate::error::Error;
use crate::repo::sync::sync_versions::UpdateRequired;
use crate::sync::cloud::FailureKind;

/// What the Devices page shows about sync. Returned by `sync_status`.
#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    /// Whether the background sync loop is running.
    pub running: bool,
    /// Whether the user paused background sync on this device.
    pub paused: bool,
    /// Whether a sync round is running right now. The Devices page restores its
    /// "Syncing…" button state from this after a page switch, since component
    /// state is lost on unmount.
    pub sync_in_flight: bool,
    /// When a push last uploaded something, RFC3339 UTC.
    pub last_pushed_at: Option<String>,
    /// The latest failure, prefixed as `ERR_PREFIX_CRED_EXPIRED` and
    /// `ERR_PREFIX_TRANSIENT` describe. Cleared once a push uploads again.
    pub last_error: Option<String>,
    /// Outbox rows waiting to be pushed. Rows counted in `dead_letter` are not
    /// included.
    pub pending: u64,
    /// Outbox rows that have failed `FAILED_AFTER_ATTEMPTS` times or more. Push
    /// keeps retrying them; the Devices page counts them as failed.
    pub dead_letter: u64,
    /// This device's end-to-end encryption state, and the progress of the full
    /// re-upload (ADR-0023).
    pub encryption: EncryptionStatus,
    /// The version to update this device to, when another device has a newer sync
    /// version. Until then this device neither uploads nor merges (ADR-0024).
    pub update_required: Option<UpdateRequired>,
}

/// Prefix of `last_error` when the user has to sign in again. The Devices page
/// matches these prefixes as written.
const ERR_PREFIX_CRED_EXPIRED: &str = "[CRED_EXPIRED] ";
/// Prefix of `last_error` when the cloud is out of space.
const ERR_PREFIX_OUT_OF_SPACE: &str = "[OUT_OF_SPACE] ";
/// Prefix of `last_error` when the cloud account has expired.
const ERR_PREFIX_ACCOUNT_EXPIRED: &str = "[ACCOUNT_EXPIRED] ";
/// Prefix of `last_error` when the cloud is rate-limiting or briefly
/// unavailable. Nutstore answers 503 when it rate-limits.
const ERR_PREFIX_SERVER_BUSY: &str = "[SERVER_BUSY] ";
/// Prefix of `last_error` when the next round will retry on its own.
const ERR_PREFIX_TRANSIENT: &str = "[TRANSIENT] ";

/// Records a failed push or pull round for the Devices page. The log gets the
/// error's class at warn and its text only at debug: only info and above is
/// printed by default, and the text can carry a Google response. Start with
/// RUST_LOG=hindsight=debug to see it.
pub(super) async fn record_round_failure(inner: &Inner, round: &str, e: &Error) {
    let kind = inner.cloud().failure_kind(e);
    log::warn!(
        "sync {round} failed {}(see status)",
        sync_error_prefix(kind)
    );
    log::debug!("sync {round}: {e}");
    inner.status.write().await.last_error = Some(format_sync_error(kind, e));
}

/// The prefix followed by the full error text, for `status.last_error`. The
/// frontend reads the prefix to decide whether to offer signing in again.
fn format_sync_error(kind: FailureKind, e: &Error) -> String {
    format!("{}{e}", sync_error_prefix(kind))
}

/// The prefix the Devices page matches for each kind of failure. The backend
/// decides the kind; see [`CloudBackend::failure_kind`](crate::sync::cloud::CloudBackend::failure_kind).
fn sync_error_prefix(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::CredentialInvalid => ERR_PREFIX_CRED_EXPIRED,
        FailureKind::OutOfSpace => ERR_PREFIX_OUT_OF_SPACE,
        FailureKind::AccountExpired => ERR_PREFIX_ACCOUNT_EXPIRED,
        FailureKind::ServerBusy => ERR_PREFIX_SERVER_BUSY,
        FailureKind::Transient => ERR_PREFIX_TRANSIENT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「云同步」页按前缀选提示：限流要有自己的前缀，不能和「下一轮自动重试」混在一起。
    #[test]
    fn server_busy_has_its_own_prefix() {
        let e = Error::WebDavHttp {
            stage: "propfind",
            status: 503,
            body: "BlockedTemporarily".to_string(),
        };
        assert!(format_sync_error(FailureKind::ServerBusy, &e).starts_with("[SERVER_BUSY] "));
        assert!(format_sync_error(FailureKind::Transient, &e).starts_with("[TRANSIENT] "));
    }
}
