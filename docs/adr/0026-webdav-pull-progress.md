# ADR-0026 · WebDAV uses push counts, not time, to know which files it has pulled

- **Date**: 2026-12-22
- **Status**: **Accepted**
- **Related**: Supersedes ADR-0009 §4 · ADR-0006 · ADR-0011 · ADR-0018 · ADR-0024

## Problem

B pulls from A and C, but it keeps only **one shared time**. From this time, it guesses whether it has pulled everything from each device.

```mermaid
sequenceDiagram
    autonumber
    participant A as Device A
    participant C as Device C
    participant S as Server
    participant B as Device B

    A->>S: Push 1: 21 files<br/>manifest time 10:00:05
    S->>B: Round 1: download<br/>21 files of A
    Note over S,B: Shared time is now 10:00:05
    C->>S: Push 1<br/>manifest time also 10:00:05
    A->>S: Push 2: only 1 file changed<br/>manifest time 10:05:05
    Note over S,B: Round 2: C is not later<br/>than 10:00:05<br/>B thinks C is done, skips it<br/>Data is lost
    Note over S,B: Round 2: A is later<br/>than 10:00:05<br/>B thinks A is not done<br/>All 21 files again
```

## Decision

**B keeps separate bookmarks for each device. As soon as it finishes a file, it records the push count of that file.**

```mermaid
sequenceDiagram
    autonumber
    participant A as Device A
    participant C as Device C
    participant S as Server
    participant B as Device B

    A->>S: Push 1: 21 files
    loop Round 1: each file
        S->>B: Download and merge
        Note over S,B: Record it in A's bookmark at once
    end
    C->>S: Push 1
    A->>S: Push 2: only 1 file changed
    Note over S,B: Round 2: C's bookmark is empty
    S->>B: Download all files of C
    Note over S,B: Round 2: A's bookmark is at push 1
    S->>B: Download only<br/>the 1 changed file of A
```

| Case | Now | After |
|---|---|---|
| The manifests of A and C have the same second | C is skipped and data is lost | C is downloaded as usual |
| A has a new push in every round | Old files are downloaded again in every round | Only changed files are downloaded |
| The first sync stops halfway, because the app quits or the server limits requests | The next sync starts from the beginning | The next sync downloads only the rest |
| One file of A always fails | The files of C are downloaded again too | Only this file is tried again |

- The manifest time only shows whether a manifest has changed. An unchanged manifest is not downloaded. If this check is wrong, files arrive later, but they are not lost.
- The WebDAV backend keeps the bookmarks. The engine only reports which file is finished. Drive still uses time.
- If the app groups file is not finished, the group members file does not count as finished either. Otherwise, members would be lost. Drive follows the same rule.

## Costs and compatibility

- Data that was already missed does not come back by itself. It comes back only when the other device changes that file again.
- Not solved here: a file that is gone from the cloud is still tried again in every round (ADR-0008). Files can still be missed after the user deletes a manifest (ADR-0009).
- No database migration is needed. The format of the cloud files does not change, and old bookmarks still work.
- After going back to an older version, some files are downloaded again, but no data is lost. For this, the new version must delete the old WebDAV cursors.
