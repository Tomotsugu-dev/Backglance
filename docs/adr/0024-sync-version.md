# ADR-0024 · Sync version: a device that is behind stops syncing and asks for an update

- **Date**: 2026-12-13
- **Status**: Proposed
- **Related**: ADR-0006 · ADR-0011 · ADR-0022 · ADR-0023

Each device puts a small plain-text file in the cloud, `device.<id>.version.json`. It holds the device's sync version and app version. The sync version in the code, `SYNC_VERSION`, starts at 1 in 0.14.0. It goes up by 1 only when older versions would read new data wrongly or damage it. When this device finds another device with a higher sync version, it stops uploading and merging, and asks the user to update this device to that device's app version. Sync goes on by itself once all devices match. When another device is older, its device card shows "Update needed", and this device keeps syncing. This includes 0.13.x and earlier, which have no such file.

An older version that opens the database is still stopped by the layout version of ADR-0022. Versions released before this decision do not know the version file. They skip it without an error, but this decision does not protect them.
