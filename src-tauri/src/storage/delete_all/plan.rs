//! Data types for uninstall cleanup: requested categories ([`DeleteScope`]) and the planned
//! filesystem operations ([`DeletionPlan`]).

use std::cmp::Reverse;
use std::path::PathBuf;

/// Categories selected for removal, corresponding to the checkboxes on the uninstall confirmation page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeleteScope {
    /// User data: identity/bootstrap files, all account databases, screenshots, icons, plugins, and themes.
    pub user_data: bool,
    /// AI models: model files in default and custom model directories, OCR models, and AI runtimes.
    pub ai_models: bool,
}

/// Planned cleanup actions collected during scanning, grouped by deletion strategy.
#[derive(Debug, Default)]
pub struct DeletionPlan {
    /// Individual files to delete via `remove_file`.
    pub files: Vec<PathBuf>,
    /// Dedicated app subdirectories to delete recursively via `remove_dir_all`.
    pub dirs_recursive: Vec<PathBuf>,
    /// Directories to remove via `remove_dir` only if empty after cleanup, ordered deepest-first
    /// after normalization.
    pub dirs_if_empty: Vec<PathBuf>,
    /// Matching paths intentionally skipped for safety, reported as leftovers to the uninstaller.
    pub skipped_for_safety: Vec<PathBuf>,
}

impl DeletionPlan {
    /// Deduplicates and sorts all path lists, ordering [`Self::dirs_if_empty`] deepest-first so
    /// child directories are removed before parent directories that may become empty.
    pub(super) fn normalize(self) -> Self {
        let mut dirs_if_empty = dedup_sorted(self.dirs_if_empty);
        dirs_if_empty.sort_by_key(|dir| Reverse(dir.components().count()));
        Self {
            files: dedup_sorted(self.files),
            dirs_recursive: dedup_sorted(self.dirs_recursive),
            dirs_if_empty,
            skipped_for_safety: dedup_sorted(self.skipped_for_safety),
        }
    }
}

/// Sorts and deduplicates `paths` lexicographically for deterministic execution and reporting.
fn dedup_sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths.dedup();
    paths
}
