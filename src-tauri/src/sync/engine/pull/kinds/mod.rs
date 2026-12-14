//! Per-file-kind merge modules, one submodule per [`FileKind`].
//!
//! Submodules only write file payloads into local tables; they never access
//! the cloud backend or pull cursors.

mod activities;
mod ai_summaries;
mod app_group_members;
mod app_groups;
mod app_icons;
mod categories;
mod chat;
mod device_meta;
mod memory;
mod site_rules;
mod super_categories;
#[cfg(test)]
mod test_util;
mod tombstone;
mod version;

use super::{is_remote_newer, merge_lww_simple, parse_rows};
use crate::capture::ignore::IgnoreRule;
use crate::error::Result;
use crate::memory::MemoryDb;
use crate::storage::DbPool;
use crate::sync::file_name::{FileKind, FileName};

/// Dispatches downloaded sync files to their corresponding per-kind merge
/// submodule.
pub(super) struct Merger<'a> {
    pool: &'a DbPool,
    /// Required for `Chat` and `Memory` files. Always `Some` when merging those
    /// kinds because their datasets are gated on the memory database being open.
    mem: Option<&'a MemoryDb>,
    ignore_rules: &'a [IgnoreRule],
}

impl<'a> Merger<'a> {
    pub(super) fn new(
        pool: &'a DbPool,
        mem: Option<&'a MemoryDb>,
        ignore_rules: &'a [IgnoreRule],
    ) -> Self {
        Self {
            pool,
            mem,
            ignore_rules,
        }
    }

    /// Merges one file payload into the local database by dispatching on
    /// `name.kind`, using the device ID and date from `name`.
    pub(super) async fn merge(&self, name: &FileName, body: &[u8]) -> Result<()> {
        let pool = self.pool;
        let device_id = name.device_id.as_str();
        match &name.kind {
            FileKind::DeviceMeta => device_meta::merge(pool, device_id, body).await,
            FileKind::Activities(local_date) => {
                let day = local_date.to_string();
                activities::merge(pool, device_id, &day, body, self.ignore_rules).await
            }
            FileKind::Categories => categories::merge(pool, body).await,
            FileKind::SuperCategories => super_categories::merge(pool, body).await,
            FileKind::SiteRules => site_rules::merge(pool, body).await,
            FileKind::AppIcons => app_icons::merge(pool, body).await,
            FileKind::AppGroups => app_groups::merge(pool, body).await,
            FileKind::AppGroupMembers => app_group_members::merge(pool, body).await,
            FileKind::AiSummaries => ai_summaries::merge(pool, body).await,
            FileKind::Chat => chat::merge(self.mem.expect("gated"), body).await,
            FileKind::Memory(local_date) => {
                let mem = self.mem.expect("gated");
                let day = local_date.to_string();
                memory::merge(pool, mem, device_id, &day, body).await
            }
            FileKind::Tombstone => tombstone::merge(pool, device_id, body).await,
            FileKind::Version => version::merge(pool, device_id, body).await,
        }
    }
}
