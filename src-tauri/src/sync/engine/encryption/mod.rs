//! 同步引擎的本机独立端到端加密（ADR-0023）。
//!
//! 内部清晰分为纯密码学与引擎协调两层：
//! - `key`：随机口令生成、Argon2id 确定性密钥派生与 `KeyId`（零 IO）；
//! - `envelope`：数据文件的二进制密文信封封装与解封（零 IO）；
//! - `coordinator`：本机密钥表持久化、每轮清理旧云文件、`enable` / `disable` 与前端状态。

mod coordinator;
mod envelope;
mod key;

pub use coordinator::EncryptionStatus;
pub use key::generate_passphrase;

pub(super) use coordinator::{
    active_key, clear_reupload_if_done, disable, enable, prepare_round, status,
};
pub(super) use envelope::{open_file, seal_if_needed, OpenResult};
pub(super) use key::SyncKey;
