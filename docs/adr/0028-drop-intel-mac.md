# ADR-0028 · Stop supporting Intel Macs

- **Date**: 2026-12-30
- **Status**: **Accepted**
- **Related**: —

llama.cpp no longer publishes a build for Intel Macs, so a newer local AI engine cannot run there. We build the macOS app only for Apple silicon. 0.15.1 is the last version for Intel Macs.

## Flow

An installed app asks `latest.json` for its own platform. The release build no longer writes an entry for Intel, so nothing can be installed there.

```mermaid
sequenceDiagram
    autonumber
    participant I as Backglance<br/>on an Intel Mac
    participant L as latest.json
    participant S as Backglance<br/>on Apple silicon

    S->>L: darwin-aarch64
    L-->>S: New version
    I->>L: darwin-x86_64
    L-->>I: No entry
    Note over I: The check ends<br/>with an error<br/>The app stays on<br/>its version
```

| Case | What happens |
|---|---|
| Intel Mac, automatic check | No message. The app stays on its version |
| Intel Mac, the About page | It asks the user to check the network connection, which is not the real cause |
| Intel Mac, with a version older than 0.15.1 | The app no longer finds 0.15.1. The user has to download it from GitHub |
| Intel Mac, the user downloads the new `.dmg` | macOS does not open the app |
| Apple silicon | Updates as before |
| Apple silicon, but the app is set to open with Rosetta | The app counts as Intel and stays on its version. The user has to install the new `.dmg` once |

## Context

- llama.cpp removed its macOS x64 build on 2026-12-11.
- In the last releases, the universal macOS build took 15 to 20 minutes. It was the slowest of the three platforms.

## Decision

We will **build the macOS app only for `aarch64-apple-darwin`**, and remove the Intel builds of llama.cpp and ONNX Runtime from the app.

## Alternatives

- **Only Apple silicon (chosen)**: one engine version for all platforms, and a shorter release build.
- **Keep Intel on the last engine that has a build**: we would have to test and maintain two engine versions.
- **A check in the app that blocks the update**: versions that are already installed cannot get this check. The missing entry in `latest.json` works for all of them.

## Consequences

- **Benefits**: one macOS build, and the engine can move to new versions.
- **Costs and risks**: Intel Mac users get no more fixes, including security fixes. 0.15.1 does not tell them that support has ended, in the app or in its release notes. The README and the release notes of the next version do.

## Data, compatibility, security, and privacy

- **Existing data and migration**: none. The data on an Intel Mac stays, and the installed version still opens it.
- **Mixed versions and rollback**: an Intel Mac can sync with newer devices until the sync version changes (ADR-0024). After that it stops syncing.
- **Security and privacy**: no change.

## Verification

- `latest.json` of the first release has `darwin-aarch64` and no `darwin-x86_64`.
- 0.15.1 on an Intel Mac, or under Rosetta, stays on its version.
