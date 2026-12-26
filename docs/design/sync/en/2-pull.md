# Pull (`pull`)

> **Status**: Approved.
>
> **Scope**: Which files a pull round processes, in what order, how failures are handled, and how merging is dispatched by file kind. Per-file table merge details are not covered here. For how the cloud layer lists files and tracks pull progress, see [Cloud](4-cloud.md).
>
> **Related**: [Overview](0-sync-architecture.md) · [Cloud](4-cloud.md) · ADR-0008 · ADR-0013 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0026

## 0. Overview

A pull round merges files newly uploaded by other devices into the local database.

```mermaid
flowchart TB
  C["Read settings,<br/>pick enabled datasets"]
  L["Ask cloud to list<br/>unhandled files"]
  S["Pull datasets in order<br/>(version dataset first)"]
  P["Purge private data"]
  C --> L
  L -->|"shared file list"| S
  S -->|"merged app groups,<br/>members, or site rules"| P
```

- The cloud is listed once per round; every dataset picks its own files from that shared list.
- The cloud layer tracks which files have been handled. Pull simply notifies the cloud layer whenever a file no longer needs processing (leaving failed files unmarked so the next round lists them again), without knowing where or how progress is stored.
- The version dataset is pulled first so subsequent datasets know whether this device's version is behind (see Section 4).
- Merging app groups, app group members, or website rules may assign apps or websites to the Private category. After pulling finishes, `purge_private` deletes their local data.

## 1. `PullRound`

`PullRound` holds the context shared across all steps of a pull round and is defined in `pull/mod.rs`.

### Fields

| Field | Description |
|---|---|
| `inner` | Engine state: main database pool, this device's ID, and Devices page status |
| `cloud` | The `CloudBackend` used for this round |
| `key` | Sync encryption key for this round; `None` when encryption is off |
| `mem` | Handle to the memory database (holding chat history and screen memory), or `None` if unavailable. Captured once per round so a mid-round close cannot cause inconsistency |
| `settings` | Settings read for this round (optional-dataset switches and ignore rules). On read failure, defaults are used with all optional datasets off |

### Methods

`run` is the sole entry point; all other methods are its steps:

```text
run                        Full single-round pull flow
├─ cloud.list              ① List unhandled files once per round; return early if empty
├─ pull_dataset            ② Called once per enabled dataset, version dataset first; returns merged file kinds
│  ├─ merge_order             Pure function: sets processing order
│  ├─ name_in_dataset         Pure function: parses file name and filters to this dataset
│  ├─ pull_file               Called per file to merge: downloads, decrypts, and merges; returns Outcome
│  └─ cloud.mark_handled      Marks files that need no further processing as handled
└─ purge_private           ③ If app groups, group members, or website rules were merged, deletes local data now in the Private category
```

- `run` and `purge_private` live in `pull/mod.rs`; `pull_dataset`, `pull_file`, and the two pure functions live in `pull/dataset.rs`; `cloud.…` are methods on `CloudBackend`.
- The two pure functions do not touch the cloud and can be unit-tested on their own.

## 2. Pulling a dataset

`pull_dataset` orders the files first (step 1), then runs steps 2 through 5 for each file:

1. **Order files (`merge_order`)**: moves app group files to the front while preserving the relative order of everything else. App group members have a foreign key pointing to app groups; merging members before their group would fail the foreign-key check.
2. **Filter to this dataset (`name_in_dataset`)**: skips files belonging to other datasets and unrecognized file names (typically file kinds introduced by newer versions).
3. **Skip this device's own files**: marks them handled without merging because local rows are the originals. In particular, this device's own tombstone must never be merged, or it would delete local data.
4. **Check version gate**: before processing the first data file (any file other than a version file), checks `VersionGate` (see Section 4). If closed, stops immediately and leaves this and all remaining files unhandled.
5. **Download and merge (`pull_file`)**: returns an `Outcome` for each file, determining whether to mark it handled and whether to continue (see Section 3).

## 3. Outcomes

| `Outcome` | When it happens | Mark handled | Next |
|---|---|---|---|
| `Merged` | Merged successfully | Yes (with an exception for app group members; see below) | Continue |
| `Skipped` | Retrying would not help: ciphertext cannot be decrypted locally (the Devices page prompts to enable encryption or check the passphrase), or a download returned 404 while encryption is on | Yes | Continue |
| `Failed` | Download failed (including 404 when encryption is off), or merge failed | No — retry next round | Continue |
| `Throttled` | Server rate-limited or busy | No — retry next round | Stop processing the rest of this dataset |

- If any app group file failed in the same round, app group member files are not marked handled even when they succeed. A member's group may still be missing locally, causing the foreign key to reject it; marking it handled would lose it permanently.
- When stopping early, remaining files are left unmarked for the next round.
- Merging must be idempotent because a file may be merged more than once. On Google Drive, for instance, if one file fails, files after it that already merged will still be listed again on the next round (see [Cloud](4-cloud.md) §2).

## 4. Version gate (`VersionGate`)

When another device runs a newer sync version than this device, its files may contain formats this device does not understand, so this device holds off merging (ADR-0024). `run` creates one `VersionGate` per round shared across all datasets:

- The version dataset is pulled first. Any version file download or merge failure calls `version_file_failed` to close the gate. A 404 download does not close the gate: a deleted version file keeps returning 404, and closing the gate on it would stall sync forever.
- Before any other dataset handles its first data file, it calls `is_closed`. If the gate was closed this round, or if a known peer already has a higher sync version than this device, the gate is closed and the dataset stops. Unprocessed files remain unmarked and will be merged once the version file is readable or the app is updated.

## 5. Merge dispatch (`Merger`)

`Merger` is defined in `pull/kinds/mod.rs` and exposes a single method, `merge(name, body)`. `name` is the parsed file name containing file kind, device ID, and date. `merge` dispatches by file kind to the matching module under `pull/kinds/`.

```mermaid
flowchart LR
  PF["pull_file"]
  MG["Merger::merge"]
  K1["activities.rs"]
  K2["categories.rs"]
  K3["…"]
  PF -->|"file name, body"| MG
  MG -->|"activity file"| K1
  MG -->|"categories file"| K2
  MG -->|"other kinds"| K3
```

- The dispatch `match` has no `_` arm, so adding a new `FileKind` without implementing its merger fails to compile.
- Chat history and screen memory require the memory database. When it is unavailable, those datasets are excluded before listing files, so `merge` can assume the memory database is present.
- `pull/kinds/lww.rs` contains shared LWW merge helpers: each row in the file is parsed, its modification time is compared with the local row, and the remote row overwrites only when newer. Each row runs in its own transaction so a mid-file failure never leaves half-written rows.
