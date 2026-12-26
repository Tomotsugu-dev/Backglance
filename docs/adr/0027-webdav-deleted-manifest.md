# ADR-0027 · When its manifest on WebDAV is gone, a device uploads everything again

- **Date**: 2026-12-26
- **Status**: **Accepted**
- **Related**: Solves "Still unsolved" of ADR-0009 · ADR-0011 · ADR-0012 · ADR-0026

## Problem

The user deletes the `hindsight` folder on the cloud drive or NAS. The manifest of A is gone too. A counts its pushes from 1 again, but B still has the old count. B thinks it has already pulled the new data.

```mermaid
sequenceDiagram
    autonumber
    participant A as Device A
    participant S as Server
    participant B as Device B

    A->>S: 3 pushes
    S->>B: Download
    Note over B: A's bookmark: push 3
    Note over S: The user deletes<br/>the folder<br/>A's manifest is gone
    A->>S: 3 more pushes<br/>counted from 1 to 3
    S->>B: A's manifest: push 3
    Note over B: Not higher than<br/>the bookmark<br/>B skips it<br/>Data is lost
```

The data from before the delete is not uploaded again either. A device that joins later does not get it.

## Decision

**While a device is connected to a cloud, the cloud should have all data of this device. When its own manifest is gone, the device acts as if it has just switched to an empty cloud: it uploads everything again. It continues from the last push count it recorded, not from 1.**

```mermaid
sequenceDiagram
    autonumber
    participant A as Device A
    participant S as Server
    participant B as Device B

    Note over B: A's bookmark: push 3
    Note over S: The user deletes<br/>the folder<br/>A's manifest is gone
    A->>S: End of a push:<br/>read own manifest
    S-->>A: Not found
    Note over A: The last count is 3<br/>so it was deleted<br/>Queue all files again
    A->>S: New manifest: push 4
    A->>S: Upload the other files<br/>push 5, push 6, ...
    S->>B: A's manifest
    Note over B: All higher than<br/>the bookmark<br/>Download all
```

| Case | Now | After |
|---|---|---|
| The whole folder is deleted, or only the manifest of A | B can miss new data of A | A uploads everything again, and B downloads everything |
| A new device joins after the delete | It gets only the data from after the delete | It gets all data |
| A uploads for the first time | It counts from 1 | No change. Only when the first manifest could not be written, the files are uploaded twice |
| The manifest cannot be read, because the network is down or the server limits requests | An error, and the next round tries again | No change. This does not count as deleted |

- The push count is the higher one of two counts, plus 1: the count in the manifest, and the count recorded on this device. If this device has recorded a count, this is not its first upload.
- The device records the count first, and writes the manifest after that. Even when the reply of the server is lost, the recorded count is not lower than the one in the cloud.
- The device queues all files first, and writes the new manifest after that. If the app quits in between, the next round continues, and nothing is missed.
- A device finds out that its manifest is gone only when it has new data to upload.
- When the whole folder is deleted, each device finds this out by itself, and uploads its own files again.

## Costs and compatibility

- After a delete, each device uploads everything once more, and the other devices download everything once more. No data is duplicated. Nutstore may limit the requests, so this can take several rounds.
- The device that uploads must be updated. The device that downloads can be an older version.
- Without a recorded count, a device still counts from 1, and data can be missed as before. This happens when it has not uploaded since the update, or when the user deleted the local database.
- If the user deletes the folder during an upload, the files uploaded just before can be missed: the manifest is written as usual, so nothing shows the delete. Usually this is only the second or two in which the manifest is written. During a first upload, it is the time until the first manifest is written.
- No database migration is needed. The format of the cloud files does not change. After going back to an older version, the device continues from the count in the manifest.
- Not solved here: when only the data files are deleted and the manifest stays, the data is not uploaded again. The same is true when the user deletes the app data on Google Drive.
