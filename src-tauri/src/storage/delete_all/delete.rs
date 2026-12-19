//! Execution phase: applies a [`DeletionPlan`] to the filesystem and collects leftovers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::plan::DeletionPlan;

/// Executes `plan` and returns paths that remain (failed deletions plus [`DeletionPlan::skipped_for_safety`]).
///
/// Deletion errors are logged and recorded without aborting the remaining items.
pub fn delete_planned(plan: &DeletionPlan) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    for file in &plan.files {
        if let Err(e) = fs::remove_file(file) {
            note_failure(&mut leftovers, file, &e);
        }
    }
    // `remove_dir_all` does not follow symlinks; it removes the link entry itself.
    for dir in &plan.dirs_recursive {
        if let Err(e) = fs::remove_dir_all(dir) {
            note_failure(&mut leftovers, dir, &e);
        }
    }
    // Non-empty directories fail `remove_dir` and are intentionally left intact, not reported as leftovers.
    for dir in &plan.dirs_if_empty {
        let _ = fs::remove_dir(dir);
    }
    leftovers.extend(plan.skipped_for_safety.iter().cloned());
    leftovers
}

/// Logs a deletion error and appends `path` to `leftovers`, ignoring already-missing paths.
fn note_failure(leftovers: &mut Vec<PathBuf>, path: &Path, e: &io::Error) {
    if e.kind() == io::ErrorKind::NotFound {
        return;
    }
    log::warn!("could not delete {}: {e}", path.display());
    leftovers.push(path.to_path_buf());
}
