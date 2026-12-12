# ADR-0023 · End-to-end encryption of sync files, decided by each device

- **Date**: 2026-12-13
- **Status**: Proposed
- **Related**: ADR-0002 · ADR-0005 · ADR-0009 · ADR-0011 · ADR-0012 · ADR-0022

Sync files are stored in the cloud as plain text. Nutstore and Google Drive can read them, and they hold window titles, visited domains, screen text and AI chats. We let **each device decide by itself** whether to encrypt its files and which passphrase to use. There is no control file in the cloud, and no state that devices share.

## Design

```mermaid
flowchart LR
    A["Device A<br/>encryption on"] -->|"uploads ciphertext<br/>clears only A's old files"| C[("Cloud")]
    B["Device B<br/>encryption off"] -->|"uploads plain text"| C
    C -->|"A reads plain text<br/>and decrypts ciphertext<br/>with the same key"| A
    C -->|"B skips<br/>A's ciphertext"| B
```

### 1. Rules

- **A device has two states, off and on.** Only the user of this device turns encryption on or off and holds the key. Nothing in the cloud can tell a device to turn encryption off.
- **The key comes from the passphrase alone:**
  - By default the app makes a random passphrase of 7 groups of 4 Crockford Base32 characters (140 bits). The user can also type their own, of at least 12 characters.
  - Argon2id (64 MiB, 3 passes, 1 thread) with a fixed salt (`hindsight-sync-encryption-v1`) turns the passphrase into a 256-bit `SyncKey`.
  - `KeyId` (16 bytes) comes from the key: `SHA-256("hindsight-sync-key-id-v1" ‖ key)[..16]`.
  - The same passphrase gives the same `SyncKey` and `KeyId` on every device and every backend, so no salt or parameter file is synced.
- **Push**: with encryption on, every `device.<self_id>.*` file and the tombstone of a removed device are encrypted before upload. With encryption off, they are uploaded as plain text.
- **Pull**: the first bytes of a file tell plain text from ciphertext.
  - **Plain text** is merged whether encryption is on or not. A device with encryption on still reads the devices that have it off.
  - **Ciphertext** is decrypted and merged when this device has the same key and the check passes. In every other case the file is skipped and the cursor moves past it: no key, another key, an unknown version, a changed byte or a swapped file. The status then sets `hasUnreadableCiphertext`, and the devices page shows a hint.
- **Turning on, changing the passphrase, turning off**:
  - Each one writes to the local database in one transaction and wakes the sync loop. Argon2id runs in `spawn_blocking`, outside the lock.
  - `pending_clear_own = 1` makes the next round first delete **this device's** old files in the cloud. Drive deletes the files named `device.<self_id>.*`. WebDAV sends one `DELETE <self_id>/` and keeps the manifest. Files of other devices are not touched. If the network drops halfway, the next round goes on.
  - Turning on and changing the passphrase also clear this device's `sync_cursor`, so the next round pulls and decrypts the peer files it skipped before. Turning off only clears the push fingerprints of the optional datasets.
- **Switching backends (ADR-0011)** needs nothing extra. `switch_backend` queues every file, and the next round uploads them to the new backend, encrypted or not as this device is set.

### 2. Ciphertext format

```text
0x89 'H' 'S' 'E' (4 B) ‖ version (1 B) ‖ key_id (16 B) ‖ nonce (12 B) ‖ AES-256-GCM ciphertext and tag (16 B)
```

- **AAD = header ‖ flat file name**, such as `device.<id>.activities.2026-09-20.ndjson`. A changed byte or a swapped file name fails to decrypt. Drive and WebDAV use the same flat name, so a file opens on either backend.
- The first magic byte `0x89` is not valid UTF-8, so plain text and ciphertext are easy to tell apart. A file without the magic that is not valid UTF-8 is skipped as broken.

### 3. Local storage (migration v51)

The main database gets a one-row table `sync_encryption(id = 1, key_enc BLOB, pending_clear_own INTEGER, reupload_total INTEGER)`:

- `key_enc` is encrypted again with this device's master key (ADR-0002). `NULL` means encryption is off.
- The table is not synced and does not raise the layout version (ADR-0022), so older versions still open the main database.

## Effects, compatibility and security

- **Versions before 0.14.0 get stuck.** They do not know ciphertext and fail to parse it as JSON. Their pull cursor stops before the first ciphertext file, and every round downloads that file and every later file again. So the dialog for turning encryption on asks the user to update every device to the latest version first. A device with encryption on still reads the plain text that older versions upload.
- **Network cost**: there is no extra control file in the cloud. An idle WebDAV round still sends one `PROPFIND` and nothing more.
- **Reinstalled system or moved user folder**: when the device's master key changes and `key_enc` cannot be decrypted, the status sets `keyUnreadable = true` and the round stops before any upload. It never falls back to plain text. The user types the passphrase once to go on.
- **Shared tables sync one way for a while**: activities and screen memory are kept per device. Categories, app groups and website rules are shared tables. While one device has encryption on and another has it off, changes on the plain device reach the encrypted one. Changes the other way wait until the plain device enters the same passphrase.
- **Turning encryption off uploads other devices' shared rows as plain text.** Chat history, AI summaries, categories and the app and website groups are uploaded as whole tables, and these tables also hold rows synced from devices with encryption on. After turning off, those rows go to the cloud as plain text. The dialog says this before the user confirms, and then the reupload goes on as normal.
- **Known limit: "Clear data" followed by a change to encryption loses old history in the cloud.** Turning on, changing the passphrase and turning off all delete this device's files in the cloud first, and then upload everything again from the local database. After "Clear data", the cloud files for those days are deleted and cannot be uploaded again, so devices that join later cannot get that history. Turning on and changing the passphrase also clear the pull cursor, so peer history that "Clear data" left in the cloud is pulled back to this device. We leave it for now: it needs a manual "Clear data" first, and the automatic cleanup deletes only screenshots, not activity records. A real fix would download the cloud files, decrypt them and encrypt them again with the new key, which is a large change.
- **Security boundary**:
  - **Protected**: the content of an encrypted device's files; changed ciphertext or tombstones, and swapped files; any attempt by the cloud to make a device fall back to plain text.
  - **Not protected**: file names, sizes, modified times and the WebDAV manifests are visible. The provider can delete files or roll back to older ciphertext. Because plain text is accepted, the provider can also forge a device without encryption and upload plain files for it. The forged device cannot read encrypted files, but it can change the shared categories and the app and website groups. If it puts an app or a website in the private category, every device deletes the records of that app or website. We leave this for now.
  - **Fixed salt**: the salt is in the code and the same for every user. The provider can run a common passphrase through Argon2id once and compare the result with the `KeyId` in the header of every user's files. So a common passphrase that a user typed may be guessed. The random passphrase that the app makes is not at risk.
  - Logs never print the passphrase or the key bytes.
