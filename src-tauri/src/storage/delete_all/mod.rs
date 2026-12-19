//! Local data cleanup invoked by the uninstaller, supporting independent removal of user data
//! and AI models.
//!
//! The uninstaller script cannot read SQLite databases or discover user-configured screenshot
//! and model directories, so it launches this binary with CLI flags to perform the cleanup and
//! exit immediately.
//!
//! Safety boundaries:
//! - Only files matching known application naming rules are deleted; unknown files are untouched.
//! - Dedicated app subdirectories are removed recursively; config and data root directories are
//!   removed only if empty after cleanup.
//! - Protected directories (OS user directories and filesystem roots) are never removed, and
//!   matching subdirectories directly inside them are never removed recursively.
//! - Symlinks and directory junctions are never followed.

mod delete;
mod find;
mod paths;
mod plan;

use std::fs;

use delete::delete_planned;
use find::find_app_data;
use paths::AppPaths;
pub use plan::DeleteScope;

/// CLI flag passed by the uninstaller to remove user data.
pub const DELETE_USER_DATA_ARG: &str = "--delete-user-data";

/// CLI flag passed by the uninstaller to remove AI models and runtimes.
pub const DELETE_AI_MODELS_ARG: &str = "--delete-ai-models";

/// Filename for the leftover report written to the system temp directory (one path per line),
/// read by the uninstaller to notify the user.
const LEFTOVERS_FILE: &str = "Backglance-leftovers.txt";

impl DeleteScope {
    /// Parses cleanup flags from command-line arguments; returns `None` if no cleanup flag is set.
    pub fn from_args(args: &[String]) -> Option<Self> {
        let scope = Self {
            user_data: args.iter().any(|a| a == DELETE_USER_DATA_ARG),
            ai_models: args.iter().any(|a| a == DELETE_AI_MODELS_ARG),
        };
        (scope.user_data || scope.ai_models).then_some(scope)
    }
}

/// Scans and deletes local data within `scope`, returning the process exit code for the uninstaller.
///
/// - `0`: all planned targets were removed.
/// - `1`: some paths failed to delete or were skipped for safety; the leftover list is written to
///   [`LEFTOVERS_FILE`] in the system temp directory.
pub fn run_for_uninstaller(scope: DeleteScope) -> i32 {
    let report = std::env::temp_dir().join(LEFTOVERS_FILE);
    // Remove any stale report from a previous uninstall so the uninstaller cannot misread it.
    let _ = fs::remove_file(&report);

    let plan = find_app_data(&AppPaths::from_system(), scope);
    let leftovers = delete_planned(&plan);
    if leftovers.is_empty() {
        return 0;
    }
    let list: String = leftovers
        .iter()
        .map(|path| format!("{}\n", path.display()))
        .collect();
    if let Err(e) = fs::write(&report, list) {
        log::warn!("could not write the list of leftovers: {e}");
    }
    1
}

#[cfg(test)]
mod tests;
