# Cloud (`cloud`)

> **Status**: Approved.
>
> **Scope**: The cloud-layer interface, how pull progress is tracked, and how Google Drive and WebDAV are each implemented. For WebDAV directory layout and manifest format see ADR-0007 and ADR-0009. Google sign-in flow is not covered here.
>
> **Related**: [Overview](0-sync-architecture.md) · [Engine](1-engine.md) · [Pull](2-pull.md) · [Push](2-push.md) · ADR-0007 · ADR-0008 · ADR-0009 · ADR-0010 · ADR-0011 · ADR-0012 · ADR-0018 · ADR-0023 · ADR-0026 · ADR-0027

## 0. Overview

Upper layers see only a single cloud folder and read or write files through `CloudBackend`, without knowing whether they live on Google Drive or a WebDAV server.

```mermaid
flowchart TB
  U["Push, pull,<br/>and cloud cleanup commands"]
  CB["CloudBackend"]
  D["DriveClient"]
  W["WebDavClient"]
  GD["Google Drive<br/>appDataFolder"]
  WS["WebDAV server"]
  U -->|"upload, list,<br/>download, delete"| CB
  CB -->|"Drive"| D
  CB -->|"WebDAV"| W
  D -->|"REST API"| GD
  W -->|"PROPFIND, GET, PUT,<br/>MOVE, DELETE, MKCOL"| WS
```

The biggest difference between the two backends is how new files are discovered. Drive can query directly by modification time. WebDAV cannot, so each device stores a manifest in the cloud listing its own files for peers to read (ADR-0008, ADR-0009).

Each backend also manages its own pull progress and credentials.

## 1. `CloudBackend` interface

Internally `CloudBackend` is an enum whose methods dispatch to the active backend with `match` (ADR-0018):

| Area | Method | What it does |
|---|---|---|
| Pull | `list(datasets)` | Returns unhandled files for `datasets` (oldest modification time first) along with this round's `RoundProgress` (see Section 2) |
| | `mark_handled(progress, file)` | Records `file` as finished — either merged or permanently skipped |
| | `download(id)` | Downloads the whole file; returns `None` if the file is no longer in the cloud |
| Push | `upsert_by_name(name, content)` | Replaces an existing file with the same name or creates a new one, moving its modification time to now |
| | `end_push_round` | Called at the end of every push round, whether it succeeded or failed |
| Cleanup | `list_all` | Lists all files in the cloud for cleaning up legacy files from older versions; WebDAV always returns an empty list |
| | `delete(id)` | Permanently deletes a file; deleting an already-missing file counts as success |
| | `delete_device_files(device_id)` | Deletes that device's data files while keeping its tombstone and manifest |
| | `remove_device(device_id, …)` | Uploads the tombstone first, then deletes the device's other files |
| Credentials | `ensure_credential` | Prepares credentials for the round; returns `Ok(false)` when signed out so the round skips without error |
| Errors | `failure_kind(e)` | Classifies an error into one of five `FailureKind` variants; contains no error text and is safe to log |
| Intervals | `push_interval` / `pull_interval` | How often background push runs, and the minimum gap between background pulls |
| Naming | `push_fingerprint_name`, `version_fingerprint_name` | Row names in `sync_cursor` for push fingerprints; each backend uses its own names so backends never read each other's progress (ADR-0011) |

`cloud/mod.rs` also provides two shared helpers:

- `clear_all_push_fingerprints`: deletes push fingerprints across all backends when all files must be re-uploaded.
- `http_client`: builds an HTTP client with connect and read timeouts.

## 2. Pull progress

Upper layers only call `list` and `mark_handled`; each backend decides how to store progress:

| | Google Drive | WebDAV |
|---|---|---|
| What is stored | One timestamp (cursor) per dataset | One bookmark per peer device and dataset, tracking progress down to individual files |
| What counts as unhandled | Files modified strictly after the cursor | Files whose push count exceeds what the bookmark records |
| When it is written | Advances only once all earlier files are handled | Written after each file is handled |
| After one file fails | Next round re-lists starting from that file, including later files that already merged | Next round retries only that file |

### `RoundProgress`: Drive only

A Drive cursor is a single timestamp. Advancing past an unfinished file would hide it permanently. Drive therefore uses `RoundProgress` to track which files in the current round are handled. It is created by `list`, updated by `mark_handled`, kept only in memory, and discarded when the round ends. WebDAV tracks progress per file and returns an empty `RoundProgress`.

The cursor stops before the first unfinished file and must stay **strictly earlier** than its modification time. For example:

| Listing order | Modified time | Result |
|---|---|---|
| f1 | 10:00 | Handled |
| f2 | 10:01 | Handled |
| f3 | 10:02 | Failed |
| f4 | 10:02 | Handled |
| f5 | 10:03 | Handled |

The cursor stops at 10:01. Moving it to 10:02 would cause the next round to list only files after 10:02, permanently losing f3. The next round re-lists f3, f4, and f5; re-merging f4 and f5 is idempotent.

## 3. Google Drive (`drive/`)

`DriveClient` reads and writes tokens in `auth_state` and cursors in `sync_cursor` via the main database pool, and sends requests through `Server`. Tests swap `Server` for an in-memory fake Drive.

### Implementation notes

| Topic | Details |
|---|---|
| Storage location | `appDataFolder`: hidden from the user and shared across devices signed into the same account |
| Tokens | Reads the stored token before each request and refreshes it if expired; on HTTP 401, forces a refresh and retries once |
| Listing files | Finds the earliest cursor across enabled datasets, queries Drive once from that time, then drops per-dataset files modified at or before that dataset's own cursor |
| Advancing cursors | Datasets with no new files advance right after listing. Others check whether they can advance after each handled file (per the rules in Section 2). Cursors never move backward |
| Names in `sync_cursor` | Cursors are `pull.<dataset>`, except `core` keeps its legacy name `drive_files`; push fingerprints are `push.<dataset>` and `push.version` |
| Sync intervals | 5 minutes for both push and pull (ADR-0010) |
| `end_push_round` | No-op |
| `remove_device` | Returns an error without touching cloud files if tombstone upload fails; individual failures while deleting remaining files are only logged |
| Error classification | Classified as `CredentialInvalid` in three cases: refresh token rejected (400/401), local key cannot decrypt the token, or missing `drive.appdata` scope. Everything else is `Transient` |

### File layout

| File | Contents |
|---|---|
| `drive/mod.rs` | First half: `DriveClient`; second half: `Server` and Drive REST API calls |
| `drive/auth.rs` | Google sign-in and token refresh |
| `drive/auth_callback.rs` | OAuth sign-in callback handling |
| `drive/fake.rs` | Fake Drive for tests |

## 4. WebDAV (`webdav/`)

All `WebDavClient` rows in `sync_cursor` start with `webdav.<host>.`, so switching to another server keeps a separate set of progress rows.

```text
WebDavClient
├─ connect / ensure_credential  mod.rs     Connects to the server and reads credentials from auth_state
├─ list / mark_handled          list.rs    Reads peer manifests against bookmarks to find unhandled files; updates bookmarks as files finish
├─ download                     mod.rs     Downloads file contents
├─ upsert_by_name / delete      upload.rs  Uploads or deletes this device's cloud files and records pending manifest changes
├─ end_push_round               upload.rs  Merges pending changes into this device's manifest and uploads it
└─ delete_device_files          upload.rs  Deletes a device's directory while preserving its manifest
```

### Push count

Each device numbers its own pushes, incrementing by 1 every time it writes its manifest. The manifest stores the push count at which each file was last uploaded. When a file is uploaded again, its push count increases so peers know it changed.

### Listing unhandled files (`list.rs`)

```text
list(datasets)
├─ peer_manifests              Lists the sync root once to get peer manifests and their modification times
├─ For each peer: list_peer
│  ├─ datasets_behind          Finds datasets whose bookmark has not recorded this manifest version yet
│  │                           If none: return early without downloading the manifest
│  ├─ download_manifest        Downloads and parses the manifest
│  └─ For each lagging dataset
│     ├─ Unhandled files exist Returns files whose push count is higher than recorded in the bookmark
│     └─ All files handled     Records this manifest's modification time in the bookmark so future rounds skip downloading it
└─ Sorts by modification time ascending
```

The manifest's modification time is used only to detect whether the manifest changed. Whether an individual file has been handled is decided solely by push count (ADR-0026).

Each bookmark has three fields:

| Field | Meaning |
|---|---|
| `processed` | Every file up to and including this push count is finished |
| `handled` | Files finished after `processed`, mapped to their push counts. Once all files at a given push count and earlier are finished, `processed` advances and those entries are removed |
| `manifest_time` | Server modification time of the manifest version in which every file was finished; while unchanged, the manifest is not downloaded |

If a bookmark's push count is higher than the maximum push count in the manifest, the peer has restarted counting from 1 (as older versions do when their manifest is deleted). In that case the bookmark is reset and the peer's files are pulled again.

Errors affecting only one peer skip that peer and retry next round; errors that affect every peer fail the whole listing:

| Situation | Behavior |
|---|---|
| Sync root missing (404) | New account; return empty list |
| Other error listing sync root | Fail the listing |
| Invalid credentials or rate limit while downloading a manifest | Fail the listing |
| Other error downloading a manifest, including 404 | Skip that peer |
| Manifest has no modification time or fails to parse | Skip that peer |
| Unrecognized file path inside a manifest | Skip that file |

### Writing the manifest (`upload.rs`)

Right after uploading or deleting a file, the change is recorded in the `pending` row of `sync_cursor`. At the end of the push round, `end_push_round` writes those changes into the manifest:

```text
end_push_round
├─ No pending changes: return without sending requests
├─ Read this device's manifest from the cloud
│  └─ Missing, yet a local push count exists  Manifest was deleted by the user: re-queue all files
├─ Round push count = max(cloud count, local count) + 1
├─ Merge pending changes into the manifest
├─ Persist round push count locally (push_count)
├─ Upload manifest
└─ Clear pending changes
```

- The manifest is read fresh from the cloud every time; no local copy is cached, avoiding divergence (ADR-0009).
- The push count is persisted before uploading so that if the upload succeeds but the response is lost, the local count is never lower than the cloud's.
- When the manifest is missing, all files are re-queued before uploading the new manifest; in the reverse order, exiting right after writing the new manifest would hide that it had been deleted (ADR-0027).
- Consecutive manifest uploads wait at least 1 second apart. Server modification times have second precision, so peers could not distinguish two versions written in the same second.

### Implementation notes

| Topic | Details |
|---|---|
| Sync intervals | 5 minutes for both push and pull because Nutstore limits request rates |
| Upload method | Nutstore uses direct `PUT`. Other servers `PUT` to a `.tmp-` temporary name then `MOVE` into place so peers never read half-written files (ADR-0009) |
| Creating directories | If an upload returns 403, 404, or 409, a parent directory may be missing; directories are created level by level and the upload is retried once |
| Names in `sync_cursor` | `peer.<device_id>` (bookmarks), `pending` (pending changes), `push_count` (push count), and `push.<dataset>` / `push.version` (push fingerprints), all prefixed with `webdav.<host>.` |
| `remove_device` | Not implemented yet; returns an error (see ADR-0012 for the planned approach) |

Error classification:

| Condition | `FailureKind` |
|---|---|
| 401, or local key cannot decrypt password | `CredentialInvalid` |
| 507 | `OutOfSpace` |
| 403 with `AccountExpired` in response body | `AccountExpired` |
| 429 or 503 | `ServerBusy` |
| Everything else | `Transient` |

### File layout

| File | Contents |
|---|---|
| `webdav/mod.rs` | `WebDavClient` definition, server connection, credentials, and file downloads |
| `webdav/list.rs` | `list`, `mark_handled`, and reading/writing bookmarks (`Bookmark`) |
| `webdav/upload.rs` | Uploads, deletes, manifest writes, and reading/writing `PendingChanges` and `push_count` |
| `webdav/dav.rs` | Two layers: `DavOps` sends requests and returns raw status codes; `Dav` turns status codes into caller semantics (e.g., 404 as missing file) |
| `webdav/propfind.rs` | Parses `PROPFIND` XML responses |
| `webdav/manifest.rs` | Manifest format, parsing, and file naming |
| `webdav/layout.rs` | Converts between flat sync file names and server paths |
| `webdav/account_hash.rs` | Derives the account identifier and `webdav.<host>.` cursor prefix from server URL and username (ADR-0011) |
| `webdav/fake.rs` | Fake WebDAV server for tests |
