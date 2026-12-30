# Sync engine (`engine`)

> **Status**: Approved.
>
> **Scope**: What the sync engine exposes, how a sync round runs, how the background loop and "Sync now" differ, how mutual exclusion ensures only one round runs at a time, and where Devices page status comes from. Internal push and pull flows are in their own documents; encryption keys and envelope formats are in ADR-0023.
>
> **Related**: [Overview](0-sync-architecture.md) · [Pull](2-pull.md) · [Push](2-push.md) · [Cloud](4-cloud.md) · ADR-0007 · ADR-0010 · ADR-0011 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0027

## 0. Overview

The sync engine decides when to run a sync round, ensures only one round runs at a time, and aggregates the status shown on the Devices page.

```mermaid
flowchart TB
  T["Background loop<br/>each push interval or wakeup"]
  N["Sync now"]
  C["Commands such as clear data,<br/>switch backend"]
  R["Round"]
  P["Paused"]
  G["flush_gate"]
  T -->|"begin"| R
  N -->|"begin"| R
  R -->|"held while alive"| G
  C -->|"pause_flushes"| P
  P -->|"held while alive"| G
```

- Both the background loop and "Sync now" use `Round` to execute a round. `Round` has only three steps: begin, push, and pull. How many batches to push, when to pull, and whether to continue after an error are decided by each caller (see Section 2).
- `Round` holds the `flush_gate` lock for its entire lifetime. Commands that cannot run concurrently with sync — such as clearing local data or switching backends — acquire the same lock through `Paused` (see Section 3).
- When sync fails, the engine prepends a prefix derived from `FailureKind` to the error so the frontend knows what message to show (see Section 4).

## 1. Public interface (`SyncEngine`)

The command layer controls sync solely through `SyncEngine`, with one instance per process.

| Method | What it does |
|---|---|
| `start` / `stop` / `is_running` | Starts or stops the background loop, or queries whether it has been started. The loop keeps running while signed out and simply skips each round |
| `sync_now` | Runs a round immediately, even while sync is paused. Rejects immediately without queuing if a round is already in flight |
| `retry_failed` | Resets the failure count of failed outbox rows, makes them due immediately without waiting for their next retry time, and runs `sync_now` |
| `set_sync_paused` | Pauses or resumes background sync, persisted across restarts. Pausing clears the last error; resuming wakes the background loop immediately |
| `status` | Returns the sync status displayed on the Devices page (see Section 4) |
| `clear_last_error` | Clears the last recorded error. Must be called after signing in again, or the Devices page keeps prompting the user to sign in |
| `enable_encryption` / `disable_encryption` | Enables or disables end-to-end encryption on this device (ADR-0023) |
| `pause_flushes` | Waits for any running round to finish, blocks new rounds, and returns `Paused` (see Section 3). Scoped to a single command and unrelated to the user's "Pause sync" toggle |
| `self_id` | This device's ID |

## 2. Single sync round (`Round`)

`Round` represents an active sync round and is defined in `engine/round.rs`. Once obtained, the lock is held, sign-in has been verified, and the encryption key is ready, so push and pull can run directly.

### Fields

| Field | Description |
|---|---|
| `inner` | Engine state: main database pool, this device's ID, and Devices page status |
| `cloud` | The `CloudBackend` used for this round, cloned once at start and kept unchanged throughout |
| `key` | Sync encryption key for this round; `None` when encryption is off |
| `flush_gate` guard | Released on drop (see Section 3) |
| `sync_in_flight` flag | Cleared on drop (see Section 3) |

### Methods

```text
Round::begin                     Starts a round; returns None when signed out
├─ cloud.ensure_credential          Checks sign-in credentials
└─ encryption::prepare_round        Deletes this device's old cloud files after toggling encryption or changing passphrase; returns the round key
Round::push                      Pushes one batch and returns the number of rows removed from the outbox
└─ PushRound::run
Round::pull                      Runs one pull
└─ PullRound::run
```

If any of the three methods fails, it first records the error for the Devices page (see Section 4) and then returns the error to the caller. The caller decides whether to continue.

### The two callers

"Sync now" is `SyncEngine::sync_now`; the background loop is `run_loop` in `engine/round.rs`.

| Step | Sync now | Background loop |
|---|---|---|
| Before starting | Rejects if a round is already in flight; clears the last error | Skips the round if the user paused sync |
| `begin` returns `None` | Finishes normally | Waits for the next round |
| `begin` errors | Returns the error | Waits for the next round |
| `push` | Loops until `push` returns `0` | Calls once |
| `push` errors | Returns the error without pulling | Continues to pull as usual |
| `pull` | Always runs | Runs if the loop has not pulled yet since startup, or if a full pull interval has elapsed since the last pull |
| `pull` errors | Returns the error | Waits for the next round |
| After finishing | Returns the result to the UI | Sleeps for one push interval (can be woken early) |

Each time the background loop calls `pull`, it updates the "last pull time", even when `pull` fails. If `begin` returns `None` (signed out) or errors, the round never reaches `pull` and the timestamp is not updated, so the first round after signing in pulls immediately. Pulls from "Sync now" do not affect this timestamp.

### Enabled datasets

Both push and pull use `enabled_datasets` (also in `engine/round.rs`) to decide which datasets run in a round:

- Version, core, website rules, and super-categories: always enabled, with version first.
- AI summaries: controlled by its switch in Settings.
- Chat history and screen memory: require both their respective switches and an available memory database.

## 3. Mutual exclusion (`flush_gate` and `Paused`)

`flush_gate` is an async lock held by at most one owner at a time:

- **`Round`**: acquires the lock before checking sign-in and releases it on drop. Without this lock, two concurrent pushes could lose data: a faster round uploads newer content and deletes the outbox row, then a slower round overwrites it with older content. Because the outbox row is already gone, the newer content would never be uploaded again.
- **`Paused`**: returned by `pause_flushes` and releases the lock on drop. Switching backends, clearing local data, removing a device from the cloud, forgetting another device, and private-data cleanup hold it from start to finish. Otherwise, push could read the outbox just before local data is cleared and upload empty files.

`Paused` exposes three methods:

| Method | What it does |
|---|---|
| `cloud` | Returns the active backend |
| `replace_cloud` | Replaces the active backend; called after the backend-switch transaction commits. This is the only way to swap backends |
| `remove_device` | Uploads a tombstone for the target device (encrypted if encryption is on), then deletes its other cloud files (the exception in [Overview](0-sync-architecture.md) §0) |

`flush_gate` is not re-entrant: while holding `Round` or `Paused`, calling `Round::begin` or `pause_flushes` again deadlocks forever.

A separate flag, `sync_in_flight`, is not used for locking and serves only two purposes: displaying "Syncing" in the UI, and rejecting "Sync now" while a round is already running. `Round::begin` sets it before awaiting the lock and `Round` clears it on drop; if `begin` does not produce a `Round`, it clears the flag before returning. The background loop must drop `Round` before sleeping, or the Devices page would stay stuck on "Syncing" and "Sync now" would always be rejected.

## 4. Devices page status (`SyncStatus`)

`SyncStatus` is defined in `engine/status.rs` and assembled by `SyncEngine::status`:

| Field | Source |
|---|---|
| `running` | Whether the background loop is running |
| `paused` | The pause toggle in Settings |
| `sync_in_flight` | Whether a round is in flight (the flag from Section 3) |
| `last_pushed_at` | Timestamp of the last successful outbox upload; fingerprint pushes do not update it |
| `last_error` | Most recent failure, with its error prefix |
| `pending` | Number of outbox rows with fewer than 8 failures. Each file has one row, so this is also the number of files waiting to be uploaded |
| `dead_letter` | Number of outbox rows with 8 or more failures, which is the number of failed files; these rows continue to be retried |
| `encryption` | This device's encryption state and full re-upload progress, tracked by remaining re-upload rows in the outbox (ADR-0023) |
| `update_required` | When another device has a higher sync version than this device, the version this device needs to update to (ADR-0024) |

### Error prefixes

`last_error` combines a prefix with the full error message; the frontend inspects the prefix to choose what to display:

| `FailureKind` | Prefix |
|---|---|
| `CredentialInvalid` | `[CRED_EXPIRED] ` |
| `OutOfSpace` | `[OUT_OF_SPACE] ` |
| `AccountExpired` | `[ACCOUNT_EXPIRED] ` |
| `ServerBusy` | `[SERVER_BUSY] ` |
| `Transient` | `[TRANSIENT] ` |

- Error text may contain responses returned by the cloud server, so only `debug` logs include the message body; `warn` logs record only the failure kind.
- `last_error` is cleared when an outbox push uploads at least one file, when "Sync now" starts, when sync is paused, or when `clear_last_error` is called after re-authentication. A successful pull alone, or a push with nothing to upload, does not clear it.

## 5. File layout

| File | Contents |
|---|---|
| `engine/mod.rs` | `SyncEngine` |
| `engine/paused.rs` | `Paused` |
| `engine/inner.rs` | `Inner`: state shared across `SyncEngine`, the background loop, and each round |
| `engine/round.rs` | `Round`, background loop `run_loop`, `enabled_datasets` |
| `engine/status.rs` | `SyncStatus`, error prefixes, recording failures |
| `engine/encryption/` | End-to-end encryption (ADR-0023) |

### Where local progress is stored

Files queued for upload and sync progress live in two separate tables accessed via `repo/sync/`:

| File | Table | Contents |
|---|---|---|
| `repo/sync/outbox.rs` | `sync_outbox` | Which files need to be uploaded |
| `repo/sync/sync_cursor.rs` | `sync_cursor` | Push fingerprints, Drive pull cursors, and WebDAV bookmarks, pending changes, and push counts |

See [database.md](../../database.md) for the name and meaning of each row in `sync_cursor`. Each backend reads and writes its own pull progress (see [Cloud](4-cloud.md) §2). The engine touches pull progress only to clear it when enabling encryption or changing the passphrase.

### When all files are re-uploaded

There are three cases. Each runs inside a single transaction and uses `enqueue_every_file` to queue all outbox files:

| Trigger | Where the transaction lives | What else happens in the transaction |
|---|---|---|
| Switching backends (ADR-0011) | `backend_switch.rs` | Saves the new backend's credentials |
| Enabling/disabling encryption or changing passphrase (ADR-0023) | `engine/encryption/` | Clears push fingerprints; when enabling or changing passphrase, also clears pull progress |
| Own manifest deleted on WebDAV (ADR-0027) | `cloud/webdav/upload.rs` | Clears the outbox first, then clears push fingerprints |
