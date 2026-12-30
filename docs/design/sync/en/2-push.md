# Push (`push`)

> **Status**: Approved.
>
> **Scope**: The order of steps in a push round, how outbox push and fingerprint push work, how upload failures are handled, and how file contents are built by file kind. Per-file serialization details and cloud upload mechanics are covered elsewhere.
>
> **Related**: [Overview](0-sync-architecture.md) · [Pull](2-pull.md) · [Cloud](4-cloud.md) · ADR-0003 · ADR-0004 · ADR-0006 · ADR-0007 · ADR-0008 · ADR-0009 · ADR-0013 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0027

## 0. Overview

A push round finds local data that changed, rewrites each affected file in full, and uploads it to the cloud.

```mermaid
flowchart TB
  V["Upload version file"]
  G{"This device behind?"}
  F["Push fingerprint datasets"]
  O["Push outbox datasets"]
  E["End round"]
  V -->|"ok"| G
  V -->|"failed, abort round"| E
  G -->|"no"| F
  G -->|"yes, skip remaining uploads"| E
  F -->|"regardless of outcome"| O
  O -->|"return dequeued count<br/>or last error"| E
```

- On the first round after startup, legacy files left in the cloud by older versions of this device are deleted first (ADR-0003, ADR-0004). A delete failure is logged and retried on the next round.
- Before any other file, the version file is uploaded (skipped if unchanged). It is still uploaded when this device is behind so peer devices can see this device's version. If uploading the version file fails, the round returns an error and stops.
- If any peer has a higher sync version than this device, nothing else is uploaded. Outbox rows stay queued until the app is updated (ADR-0024).
- Fingerprint datasets are pushed independently. A failure in one is only logged and does not block other datasets or the outbox push that follows.
- Regardless of success or failure, `CloudBackend::end_push_round` is always called before returning. WebDAV writes this round's changes into its manifest here (ADR-0008, ADR-0009). If it detects that the cloud manifest was deleted by the user, it re-queues every outbox file and clears all push fingerprints so subsequent pushes re-upload everything (ADR-0027).
- If both push and `end_push_round` fail, the push error is returned.
- The return value is the number of rows removed from the outbox, including both uploaded rows and dropped rows. "Sync now" keeps pushing until it returns `0`.

## 1. `PushRound`

`PushRound` holds the context shared between fingerprint push and outbox push, defined in `push/mod.rs`.

`run` cleans up legacy files, uploads the version file, and verifies this device is not behind before reading settings, acquiring the memory database handle, and constructing `PushRound`. That way, the version file is still published even if reading settings fails.

### Fields

| Field | Description |
|---|---|
| `inner` | Engine state: main database pool, this device's ID, and Devices page status |
| `cloud` | The `CloudBackend` used for this round |
| `key` | Sync encryption key for this round; `None` when encryption is off |
| `mem` | Handle to the memory database (holding chat history and screen memory), or `None` if unavailable. Captured once per round so a mid-round close cannot cause inconsistency |
| `settings` | Settings read for this round (optional-dataset switches); read failure aborts the round with an error |

### Steps

`run` is the sole entry point and executes these steps in order:

```text
run                                 Full single-round push flow
├─ delete_legacy_cloud_files_once   ① Delete obsolete cloud files left by older versions (first round after startup)
├─ publish_version                  ② Upload version file
├─ update_required                  ③ Check whether this device is behind; if so, jump to ⑥
├─ push_optional                    ④ Push enabled optional datasets whose fingerprint changed
├─ push_outbox                      ⑤ Push one batch of due outbox rows, returning the dequeued count
│  └─ dirty_files                      Pure function: determines which files to rewrite and flags invalid rows
└─ cloud.end_push_round             ⑥ Finalize the round regardless of outcome
```

- ①, ②, and ④ live in `push/mod.rs`; ③ is in `repo/sync/sync_versions.rs`; ⑤ and `dirty_files` live in `push/outbox.rs`.
- ①, ②, and ③ run before `PushRound` is constructed, so they are free functions; ④ and ⑤ are methods on `PushRound`.
- `dirty_files` does not touch the cloud and can be unit-tested on its own.

### Single encryption choke point

All payloads uploaded by `push_optional` and `push_outbox` are produced by `build_content` in `push/mod.rs`: `Builder` builds the plaintext, then it is encrypted if encryption is enabled.

- `build_content` only builds the payload and does not upload it. Outbox push handles build failures and upload failures differently (see Section 3), so the two steps stay separate.
- The version file bypasses `build_content` and is always uploaded in plaintext so devices without a passphrase can read it.
- Tombstone files written by "Remove device from cloud" run outside sync rounds and also bypass `build_content` (see [Overview](0-sync-architecture.md) §0).

## 2. Outbox push (`push_outbox`)

Core, website rules, and super-categories go through the outbox. Deleting a screen memory session also inserts an outbox row (see Section 4).

The outbox has one row for each file. When the same file changes again, `enqueue` replaces the old row with a new one. The new row keeps the failure count and the re-upload mark, and it is due immediately. It also has a new `id`. Push deletes rows by `id` after an upload, so a change made during the upload is not deleted with them. The next round uploads it.

`push_outbox` processes one batch at a time:

1. **Read due rows**: reads newly inserted rows and rows whose retry time has passed, ordered by ascending `id`, up to 200 rows. Returns `0` if none are due. When screen memory sync is enabled but the memory database is temporarily unavailable, memory rows are excluded from the query so they do not consume batch capacity they cannot use.
2. **Compute files to rewrite (`dirty_files`)**: collapses multiple rows targeting the same file into a single rewrite. Activity and screen memory rows map to a day file via `localDate`. Two kinds of rows are invalid: unrecognized entity types, and activity or screen memory rows missing a usable `localDate`.
3. **Delete unneeded rows**: invalid rows and rows belonging to disabled datasets are deleted immediately from the outbox. Leaving them would cause every round to re-read them, wasting batch slots and keeping the Devices page "pending" count above zero.
4. **Build and upload**: builds, encrypts, and uploads each file in a fixed order — activity day files first from oldest to newest, then all other files. As soon as a file succeeds, its outbox rows are deleted immediately so a mid-round exit does not re-upload it. Failure handling is described in Section 3.
5. **Update Devices page status**: if at least one file uploaded successfully, updates the last push timestamp and clears the last error.

If this device's ID is empty (not initialized yet), steps 4 and 5 are skipped and the number of rows deleted in step 3 is returned.

## 3. Outbox failure handling

Whether a round continues after a file fails depends on the cause:

| Failure cause | What the round does |
|---|---|
| Content build or encryption failed | Continues to the next file |
| Upload failed with `Transient` | Continues to the next file. Stops after 3 files in a row fail this way, and leaves remaining files in the outbox |
| Upload failed with `ServerBusy`, `OutOfSpace`, `AccountExpired`, or `CredentialInvalid` | Stops and leaves remaining files in the outbox |

### Retry policy

After the batch finishes, the last error (including build or encryption errors) determines how all failed rows in the batch are updated:

- **`Transient`**: increments `attempts` by 1 and delays the next retry — 10 seconds on the first failure, doubling each attempt up to 1 hour, plus random jitter under 30 seconds.
- **All other kinds**: leaves the rows unchanged so they upload on the next round once the issue is resolved.

Whenever any file fails, `push_outbox` returns the last error, failing the push round. Rows with 8 or more failures are shown as "failed" on the Devices page, though background sync keeps retrying them. Clicking "Retry" on the Devices page resets their attempt count to zero and retries immediately.

## 4. Fingerprint push (`push_optional`)

The three optional datasets — AI summaries, chat history, and screen memory — use fingerprints to decide whether to upload. Each has its own method (`push_ai_summaries`, `push_chat`, `push_memory`) following the same steps:

1. Compute the current fingerprint and compare it with the last successful fingerprint stored in `sync_cursor`; skip if unchanged.
2. Otherwise rebuild and upload the file(s), then write back the new fingerprint once all uploads succeed.
3. On failure, log the error and leave the fingerprint unchanged so the next round retries.

| Dataset | Fingerprint input | What is uploaded |
|---|---|---|
| AI summaries | Latest `generated_at` and total row count | The whole file |
| Chat history | Latest timestamp and row count of both the conversations table and the messages table | The whole file |
| Screen memory | Latest `ended_ts` among this device's own sessions | One file per day that has a local session ending after the previous fingerprint; skipped if there are no local sessions |

- Deleting a screen memory session may leave the latest `ended_ts` unchanged, so the fingerprint does not change. Deletion therefore inserts an outbox row so Section 2's outbox flow re-uploads that day's file.
- The version file also uses a fingerprint — its own serialized content — to avoid redundant uploads.
- Toggling encryption or having this device's WebDAV manifest deleted clears all push fingerprints so the next round re-uploads the optional datasets and version file.

## 5. Content building (`Builder`)

`Builder` is defined in `push/kinds/mod.rs` and provides three methods:

| Method | What it does |
|---|---|
| `build(kind)` | Dispatches by `FileKind` to the matching module under `push/kinds/` to produce the full plaintext payload |
| `fingerprint(dataset)` | Computes the current fingerprint of an optional dataset |
| `changed_memory_days(since)` | Lists dates with local screen memory sessions ending after `since` |

```mermaid
flowchart LR
  O["push_outbox"]
  F["push_optional"]
  C["build_content"]
  B["Builder::build"]
  K1["activities.rs"]
  K2["categories.rs"]
  K3["…"]
  O -->|"files flagged in outbox"| C
  F -->|"optional-dataset files"| C
  C --> B
  B -->|"activity file"| K1
  B -->|"categories file"| K2
  B -->|"other kinds"| K3
```

- The dispatch `match` has no `_` arm, so adding a new `FileKind` without implementing its builder fails to compile.
- Version files and tombstones are not built from local tables, so `build` returns an error for them. Version files are created by `publish_version` from the compile-time sync version and app version; tombstone payloads come from the arguments to "Remove device from cloud".
- Chat history and screen memory require the memory database. When it is unavailable, those datasets are filtered out before pushing, so `build` can assume the memory database is present.
- `push/kinds/snapshot.rs` reads an entire table, maps each row to its payload fields, and serializes a JSON array. Shared datasets such as categories, app icons, and app groups use it.
