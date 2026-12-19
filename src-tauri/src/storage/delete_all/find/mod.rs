//! Read-only scanning phase: collects files and directories matching a [`DeleteScope`] into a
//! normalized [`DeletionPlan`].

mod ai_models;
mod app_files;
mod databases;
mod screenshots;

use std::fs;
use std::path::{Path, PathBuf};

use super::paths::AppPaths;
use super::plan::{DeleteScope, DeletionPlan};

/// Scans local application data for `scope` and returns a normalized deletion plan.
pub fn find_app_data(paths: &AppPaths, scope: DeleteScope) -> DeletionPlan {
    let mut plan = DeletionPlan::default();
    // Custom screenshot and model directories live inside the databases, so read them first.
    let databases = databases::find_databases(paths);
    let stored = databases::read_stored_folders(&databases);

    if scope.user_data {
        app_files::find_identity_files(paths, &mut plan);
        plan.files.extend(databases);
        app_files::find_app_files(paths, &mut plan);
        app_files::find_app_folders(paths, &app_files::USER_DATA_FOLDERS, &mut plan);
        screenshots::find_screenshots(paths, &stored.screenshot_dirs, &mut plan);
        for root in paths.data_roots() {
            push_prunable_dir(paths, root, &mut plan);
        }
    }
    if scope.ai_models {
        ai_models::find_ai_models(paths, &stored.model_dirs, &mut plan);
    }
    plan.normalize()
}

/// Returns `true` if `path` is a real directory (`false` for symlinks and junctions).
fn is_real_dir(path: &Path) -> bool {
    // Use `symlink_metadata` to avoid following symlinks into external directories.
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Lists direct regular-file children of `dir` with valid UTF-8 filenames; skips symlinks,
/// subdirectories, and unreadable directories.
fn regular_files_in(dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((entry.path(), name))
        })
        .collect()
}

/// Appends `path` to [`DeletionPlan::files`] if it exists and is a regular file (skipping
/// directories and symlinks).
fn push_regular_file(path: PathBuf, plan: &mut DeletionPlan) {
    // Use `symlink_metadata` so symlinks are neither followed nor deleted.
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        plan.files.push(path);
    }
}

/// Schedules `dir` in [`DeletionPlan::dirs_if_empty`] unless it is protected.
fn push_prunable_dir(paths: &AppPaths, dir: &Path, plan: &mut DeletionPlan) {
    if !paths.is_protected(dir) {
        plan.dirs_if_empty.push(dir.to_path_buf());
    }
}
