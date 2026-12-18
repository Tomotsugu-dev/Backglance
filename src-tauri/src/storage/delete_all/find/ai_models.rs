//! Collects AI assets (local model files, OCR models, inference binaries, and runtimes) into
//! [`DeletionPlan`].

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::app_files::find_app_folders;
use super::{push_prunable_dir, regular_files_in};
use crate::ai::models::{is_model_file_name, is_unfinished_model_file_name};
use crate::storage::delete_all::paths::AppPaths;
use crate::storage::delete_all::plan::DeletionPlan;

/// Dedicated AI subdirectories under a data root: llama.cpp binaries, ONNX runtime, and OCR models.
const AI_FOLDERS: [&str; 3] = ["ai/bin", "ai/runtime", "ai/ocr"];

/// Collects dedicated AI subdirectories, recognized model files, and prunable directories into
/// [`DeletionPlan`].
///
/// Scans model directories from database settings (`stored_dirs`) plus the default `ai/models`
/// under each data root. Inside model directories, only recognized model files and unfinished
/// download/import temporary files are collected; subdirectories and unrelated files are skipped.
pub(super) fn find_ai_models(
    paths: &AppPaths,
    stored_dirs: &BTreeSet<PathBuf>,
    plan: &mut DeletionPlan,
) {
    find_app_folders(paths, &AI_FOLDERS, plan);

    // Model directories can be user-configured and may contain unrelated files, so collect
    // matching files individually instead of adding `ai/models` to `AI_FOLDERS`.
    let default_dirs = paths
        .data_roots()
        .into_iter()
        .map(|r| r.join("ai").join("models"));
    let model_dirs: BTreeSet<PathBuf> = stored_dirs.iter().cloned().chain(default_dirs).collect();
    for dir in &model_dirs {
        for (path, name) in regular_files_in(dir) {
            if is_model_file_name(&name) || is_unfinished_model_file_name(&name) {
                plan.files.push(path);
            }
        }
        push_prunable_dir(paths, dir, plan);
    }
    for root in paths.data_roots() {
        push_prunable_dir(paths, &root.join("ai"), plan);
    }
}
