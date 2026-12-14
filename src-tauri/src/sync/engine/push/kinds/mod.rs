//! Each kind of file has a submodule that reads its whole content from the local
//! tables. A submodule only reads tables: it does not touch the cloud, the
//! outbox or the cursors.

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

use super::build_table_rows;
use crate::error::{Error, Result};
use crate::memory::MemoryDb;
use crate::storage::DbPool;
use crate::sync::file_name::{Dataset, FileKind};

/// Builds the content of the files this device uploads, and the fingerprints
/// of the optional datasets.
///
/// Each kind of file goes to its own submodule.
pub(super) struct Builder<'a> {
    pool: &'a DbPool,
    /// Needed for chat history and screen memory. Those two datasets are only
    /// enabled while the memory database is open.
    mem: Option<&'a MemoryDb>,
    self_id: &'a str,
}

impl<'a> Builder<'a> {
    pub(super) fn new(pool: &'a DbPool, mem: Option<&'a MemoryDb>, self_id: &'a str) -> Self {
        Self { pool, mem, self_id }
    }

    /// Builds the whole plain content of the file `kind`.
    ///
    /// Returns an error for the tombstone and the version file: they are not
    /// built from the local tables.
    pub(super) async fn build(&self, kind: &FileKind) -> Result<Vec<u8>> {
        let pool = self.pool;
        match kind {
            FileKind::Activities(date) => {
                activities::build(pool, self.self_id, &date.to_string()).await
            }
            FileKind::Categories => categories::build(pool).await,
            FileKind::SuperCategories => super_categories::build(pool).await,
            FileKind::SiteRules => site_rules::build(pool).await,
            FileKind::DeviceMeta => device_meta::build(pool, self.self_id).await,
            FileKind::AppIcons => app_icons::build(pool).await,
            FileKind::AppGroups => app_groups::build(pool).await,
            FileKind::AppGroupMembers => app_group_members::build(pool).await,
            FileKind::AiSummaries => ai_summaries::build(pool).await,
            FileKind::Chat => chat::build(self.mem()?).await,
            FileKind::Memory(date) => memory::build(self.mem()?, &date.to_string()).await,
            FileKind::Tombstone | FileKind::Version => Err(Error::Other(format!(
                "{kind:?} is not built from the local tables"
            ))),
        }
    }

    /// Computes the current fingerprint of the optional dataset `dataset`.
    ///
    /// Returns an error for the other datasets: they have no fingerprint.
    pub(super) async fn fingerprint(&self, dataset: Dataset) -> Result<String> {
        match dataset {
            Dataset::AiSummaries => ai_summaries::fingerprint(self.pool).await,
            Dataset::Chat => chat::fingerprint(self.mem()?).await,
            Dataset::Memory => memory::fingerprint(self.mem()?).await,
            Dataset::Version | Dataset::Core | Dataset::SiteRules | Dataset::SuperCategories => {
                Err(Error::Other(format!(
                    "{} has no fingerprint",
                    dataset.name()
                )))
            }
        }
    }

    /// Returns the days on which a session of this device ended after the
    /// fingerprint `since`.
    pub(super) async fn changed_memory_days(&self, since: String) -> Result<Vec<String>> {
        memory::changed_days(self.mem()?, since).await
    }

    fn mem(&self) -> Result<&'a MemoryDb> {
        self.mem
            .ok_or_else(|| Error::Other("the memory database is not open".into()))
    }
}
