//! 端到端集成测试：同一个 tokio runtime 里 spin 出多个独立"设备"，共享一个
//! [`InMemoryDriveStore`]，验证 push / pull / tombstone / 幂等等跨设备语义。
//!
//! 每个 [`TestDevice`] 有自己的：
//! - in-memory SQLite DB（独立 connection，互不可见）
//! - device_id（注入到 [`SyncEngine::with_backend`] 的 self_id）
//! - fake auth token（直接 INSERT auth_state 表，绕过 OAuth）
//!
//! 共享：
//! - 一个 [`InMemoryDriveStore`]（模拟 Drive appDataFolder）；测 WebDAV 的用例
//!   换成一个假 WebDAV 服务器 [`FakeDav`]
//!
//! 跟 Plan B/C 的 `#[cfg(test)] mod tests` 不同 —— 那些测的是 pure 函数；这里测的是
//! "多个 SyncEngine 互相 push/pull 时整体行为正确"。

mod clear_and_remove;
mod core_data;
mod encryption;
mod failed_uploads;
mod fixtures;
mod optional_datasets;
mod pause;
mod private_data;
mod proptest;
mod push_round;
mod reupload_progress;
mod rounds;
mod site_rules;
mod super_categories;
mod version_gate;
mod webdav;
