# Sync module architecture

> **Status**: Approved.
>
> **Scope**: How multi-device sync is layered and what each layer does. Internal details of push, pull, and sign-in are covered elsewhere. For file fields see `payload.rs`; for local table schemas see [database.md](../../database.md).
>
> **Related**: ADR-0006 · ADR-0008 · ADR-0009 · ADR-0011 · ADR-0013 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0026 · ADR-0027

## 0. Core rule: each device writes only its own files

All devices share the same cloud folder. Every file name includes a device ID; each device writes only files carrying its own ID and treats other devices' files as read-only.

```mermaid
flowchart LR
  A["Device A"]
  F["Cloud folder<br/>device.A.…<br/>device.B.…"]
  B["Device B"]
  A -->|"write device.A.…"| F
  F -->|"read device.B.…"| A
  B -->|"write device.B.…"| F
  F -->|"read device.A.…"| B
```

Under this rule:

- Two devices never write the same file, so there are no write conflicts to resolve.
- Every update rewrites the entire file.
- For shared data such as categories, app groups, and website rules, each device uploads its own full snapshot. Other devices merge them on pull by modification time, newer winning over older (LWW).
- Each device tracks its own pull progress locally.

The only exception is "Remove device from cloud": this device writes a tombstone file on behalf of the removed device and deletes that device's data files in the cloud.

## 1. Glossary

| Term | Meaning |
|---|---|
| File kind (`FileKind`) | What kind of data a cloud file holds — for example, one day's activities, categories, app icons, or one day's screen memory (13 kinds in total) |
| Dataset (`Dataset`) | A group of file kinds that share one pull progress. Activities, categories, icons, and similar data belong to the `core` dataset. AI summaries, chat history, and screen memory can each be toggled in Settings and are separate datasets |
| Outbox | The local upload queue (`sync_outbox`). Whenever core data changes, a row is inserted marking only which file needs to be re-uploaded, without storing its contents. Push builds the full file from local tables when uploading |
| Fingerprint | AI summaries, chat history, and screen memory do not use the outbox; they use fingerprints to decide whether to re-upload. Each round computes a value from local tables (such as latest timestamp plus row count) and uploads only if it differs from the last upload |
| Cursor | Google Drive's pull progress: one timestamp per dataset. Every file modified at or before it is finished; the next round lists only files modified later |
| Bookmark | WebDAV's pull progress: one record per peer device and per dataset, tracking which peer push count each file in the dataset has been handled up to (ADR-0026) |
| Tombstone | A marker file written when a device is removed from the cloud. When other devices pull it, they delete that device's activities recorded before removal and mark its device card as deleted |
| Version file | One file per device containing its sync version number. When another device has a higher sync version than this device, this device stops merging and stops uploading other files — uploading only its own version file — until the app is updated (ADR-0024) |
| Manifest | A WebDAV-only index file, one per device. It lists all files belonging to that device and the push count of each file's last upload. Other devices read it to find added or updated files (ADR-0008, ADR-0009) |

## 2. Four layers

```mermaid
flowchart TB
  CMD["Command entry points<br/>Devices page, Settings"]
  subgraph E["① engine"]
    SE["SyncEngine"]
    R["round"]
  end
  subgraph PP["② push / pull"]
    PU["push"]
    PL["pull"]
  end
  subgraph K["③ kinds"]
    B["push/kinds/"]
    M["pull/kinds/"]
  end
  subgraph C["④ cloud"]
    CB["CloudBackend"]
    D["drive/"]
    W["webdav/"]
  end
  CMD -->|"start, sync now,<br/>query status"| SE
  SE -->|"run a round"| R
  R -->|"verify credentials"| CB
  R -->|"1. push"| PU
  R -->|"2. pull"| PL
  PU -->|"build files"| B
  PL -->|"merge files"| M
  PU -->|"upload by file name"| CB
  PL -->|"list new files, download"| CB
  CB -->|"Google Drive"| D
  CB -->|"WebDAV"| W
```

- **① engine**: decides when to push and when to pull, runs push before pull within a round, ensures only one round runs at a time, and aggregates the status shown on the Devices page.
- **② push / pull**: `push` finds local files that changed and uploads them; `pull` downloads new files from other devices and merges them. How file contents are built and merged is delegated to the layer below.
- **③ kinds**: one module per file kind. `push/kinds/` builds files from local tables; `pull/kinds/` merges files into local tables. This layer only reads and writes tables; it never touches the cloud or tracks sync progress.
- **④ cloud**: uploads, downloads, and deletes files by name, lists unhandled files, and persists pull progress. All differences between Drive and WebDAV stay inside this layer and are hidden from the three layers above.

Code shared across layers:

- `file_name.rs`: maps file names to their file kind and dataset.
- `payload.rs`: field definitions for each file kind and the sync version number.
- `engine/encryption/`: end-to-end encryption.
- `repo/sync/`: reads and writes the four sync tables — devices, outbox, sync cursors, and peer sync versions.

## 3. Single sync round

```mermaid
sequenceDiagram
  participant R as round
  participant C as cloud
  participant E as encryption
  participant P as push
  participant L as pull
  R->>C: Verify credentials
  R->>E: Prepare encryption state for round
  E-->>R: Return key or plaintext mode
  R->>P: Push local changes
  R->>L: Pull new files from peers
```

Background sync runs on a schedule whose intervals are set by each backend. The pull interval can be longer than the push interval, so not every round pulls. Clicking "Sync now" pushes repeatedly until the outbox is empty, then pulls once.

## 4. Directory layout

```text
sync/
├─ mod.rs
├─ file_name.rs           Mapping between file names, file kinds, and datasets
├─ payload.rs             Field definitions for each file kind and sync version
├─ local_key.rs           Local master key for encrypting stored credentials
├─ backend_switch.rs      Switching cloud backends and accounts
├─ engine/
│  ├─ mod.rs              Public entry point (SyncEngine)
│  ├─ inner.rs            Shared internal engine state (Inner)
│  ├─ paused.rs           Operations while sync flushes are paused (Paused)
│  ├─ round.rs            Single sync round (Round) and background loop
│  ├─ status.rs           Devices page status and error prefixes
│  ├─ encryption/
│  │  ├─ key.rs           Key derivation from passphrase
│  │  ├─ envelope.rs      Per-file ciphertext envelope sealing and opening
│  │  └─ coordinator.rs   Encryption toggle, per-round setup, and encryption state
│  ├─ pull/
│  │  ├─ mod.rs           Single-round pull flow
│  │  ├─ dataset.rs       Single-dataset pull flow
│  │  └─ kinds/
│  │     ├─ mod.rs        Dispatch by file kind
│  │     ├─ lww.rs        Shared LWW merge helpers
│  │     └─ <kind>.rs     Merges one file kind into local tables
│  ├─ push/
│  │  ├─ mod.rs           Single-round push flow and fingerprint push
│  │  ├─ outbox.rs        Outbox push
│  │  └─ kinds/
│  │     ├─ mod.rs        Dispatch by file kind
│  │     ├─ snapshot.rs   Serializes an entire table as a JSON array
│  │     └─ <kind>.rs     Builds one file kind from local tables
│  └─ e2e_tests/          End-to-end tests: multiple devices sharing a fake cloud
│     ├─ fixtures.rs      Shared test helpers
│     ├─ <scenario>.rs    One file per scenario
│     └─ proptest/        Randomized tests: three devices running random steps, checking no data loss or duplicate downloads
└─ cloud/
   ├─ mod.rs              CloudBackend interface
   ├─ drive/
   │  ├─ mod.rs           Google Drive backend and REST API calls
   │  ├─ auth.rs          Google sign-in and token refresh
   │  ├─ auth_callback.rs OAuth sign-in callback handling
   │  └─ fake.rs          Fake Drive for tests
   └─ webdav/
      ├─ mod.rs           WebDAV backend, connection, and credentials
      ├─ dav.rs           WebDAV HTTP requests and status-code semantics
      ├─ propfind.rs      Directory listing (PROPFIND) parser
      ├─ list.rs          Listing unhandled files and bookmarks
      ├─ upload.rs        Uploads, deletes, and manifest writes
      ├─ manifest.rs      Manifest format and parsing
      ├─ layout.rs        Conversion between flat file names and server paths
      ├─ account_hash.rs  Computes the WebDAV account identifier
      └─ fake.rs          Fake WebDAV server for tests
repo/sync/
├─ devices.rs             Reads and writes the devices table
├─ outbox.rs              Reads and writes the sync_outbox table
├─ sync_cursor.rs         Reads and writes the sync_cursor table
└─ sync_versions.rs       Reads and writes the sync_versions table
```
