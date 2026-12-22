//! Cloud sync state repositories: known devices, upload outbox queue, sync cursors/bookmarks, and
//! peer sync protocol versions.

pub mod devices;
pub mod outbox;
pub mod sync_cursor;
pub mod sync_versions;
