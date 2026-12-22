//! Collects application screenshots (`<root>/<YYYY-MM-DD>/<HHMMSS_NNN>.jpg`) into [`DeletionPlan`].

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use super::{is_real_dir, push_prunable_dir, regular_files_in};
use crate::storage::delete_all::paths::AppPaths;
use crate::storage::delete_all::plan::DeletionPlan;

/// OS thumbnail/metadata files generated inside image folders; removed so date folders can empty.
const SYSTEM_CACHE_FILES: [&str; 2] = ["Thumbs.db", ".DS_Store"];

/// Collects screenshots across database-referenced roots (`stored_dirs`) and default `screenshots`
/// subdirectories under each data root, scheduling date folders and roots for empty-dir removal.
pub(super) fn find_screenshots(
    paths: &AppPaths,
    stored_dirs: &BTreeSet<PathBuf>,
    plan: &mut DeletionPlan,
) {
    let default_dirs = paths
        .data_roots()
        .into_iter()
        .map(|r| r.join("screenshots"));
    let roots: BTreeSet<PathBuf> = stored_dirs.iter().cloned().chain(default_dirs).collect();
    for root in &roots {
        find_in_root(paths, root, plan);
    }
}

/// Scans a single screenshot root, collecting recognized screenshots and OS cache files inside
/// `YYYY-MM-DD` date folders and scheduling emptied folders for removal.
fn find_in_root(paths: &AppPaths, root: &Path, plan: &mut DeletionPlan) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let date_dir = entry.path();
        let is_date = entry.file_name().to_str().is_some_and(is_date_folder_name);
        if !is_date || !is_real_dir(&date_dir) {
            continue;
        }
        for (path, name) in regular_files_in(&date_dir) {
            if is_screenshot_file_name(&name) || SYSTEM_CACHE_FILES.contains(&name.as_str()) {
                plan.files.push(path);
            }
        }
        push_prunable_dir(paths, &date_dir, plan);
    }
    push_prunable_dir(paths, root, plan);
}

/// Returns `true` if `name` is a strict 10-character `YYYY-MM-DD` date folder name.
fn is_date_folder_name(name: &str) -> bool {
    name.len() == 10 && NaiveDate::parse_from_str(name, "%Y-%m-%d").is_ok()
}

/// Returns `true` if `name` matches the app's screenshot naming pattern `HHMMSS_NNN.jpg`.
fn is_screenshot_file_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".jpg") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() == 10
        && bytes[6] == b'_'
        && bytes[..6].iter().all(u8::is_ascii_digit)
        && bytes[7..].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_file_names() {
        assert!(is_screenshot_file_name("153012_123.jpg"));
        assert!(!is_screenshot_file_name("153012_123.png"));
        assert!(!is_screenshot_file_name("153012.jpg"));
        assert!(!is_screenshot_file_name("photo.jpg"));
        assert!(!is_screenshot_file_name("15301a_123.jpg"));
    }

    #[test]
    fn date_folder_names() {
        assert!(is_date_folder_name("2026-12-01"));
        assert!(!is_date_folder_name("2026-1-5"));
        assert!(!is_date_folder_name("holiday"));
        assert!(!is_date_folder_name("2026-13-01"));
    }
}
