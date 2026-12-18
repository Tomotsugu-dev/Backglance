//! Collects fixed-path application files and dedicated subdirectories into [`DeletionPlan`].

use super::{is_real_dir, push_prunable_dir, push_regular_file};
use crate::storage::delete_all::paths::AppPaths;
use crate::storage::delete_all::plan::DeletionPlan;

/// Identity and bootstrap files in the config directory: device ID, data root pointer, active account.
const IDENTITY_FILES: [&str; 3] = ["device.json", "bootstrap.json", "active_user.json"];

/// Top-level app-owned files in a data root: island window position, corrupt settings backup,
/// and macOS screen-recording prompt marker.
const APP_FILES: [&str; 3] = [
    "island.json",
    "settings_store.corrupt.json",
    ".screen_recording_requested",
];

/// Dedicated app subdirectories under a data root belonging to user data.
pub(super) const USER_DATA_FOLDERS: [&str; 5] =
    ["icons", "site-icons", "plugins", "plugin-zips", "themes"];

/// Collects config identity files and their `.tmp` staging files into [`DeletionPlan::files`],
/// and schedules the config directory for empty-dir removal if unprotected.
pub(super) fn find_identity_files(paths: &AppPaths, plan: &mut DeletionPlan) {
    let Some(dir) = &paths.config_dir else {
        return;
    };
    for name in IDENTITY_FILES {
        push_regular_file(dir.join(name), plan);
        push_regular_file(dir.join(format!("{name}.tmp")), plan);
    }
    push_prunable_dir(paths, dir, plan);
}

/// Collects top-level app-owned files across all data roots into [`DeletionPlan::files`].
pub(super) fn find_app_files(paths: &AppPaths, plan: &mut DeletionPlan) {
    for root in paths.data_roots() {
        for name in APP_FILES {
            push_regular_file(root.join(name), plan);
        }
    }
}

/// Scans all data roots for existing real subdirectories in `names` and classifies them into
/// [`DeletionPlan`].
///
/// - Subdirectories under normal data roots are added to [`DeletionPlan::dirs_recursive`].
/// - Subdirectories directly under a protected directory may belong to the user and are recorded
///   in [`DeletionPlan::skipped_for_safety`] instead.
pub(super) fn find_app_folders(paths: &AppPaths, names: &[&str], plan: &mut DeletionPlan) {
    for root in paths.data_roots() {
        for name in names {
            let dir = root.join(name);
            if !is_real_dir(&dir) {
                continue;
            }
            if paths.is_protected(root) {
                plan.skipped_for_safety.push(dir);
            } else {
                plan.dirs_recursive.push(dir);
            }
        }
    }
}
