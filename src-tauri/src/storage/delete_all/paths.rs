//! Host directory paths used when scanning for local application data (config dir, data roots,
//! and protected directories).

use std::path::{Path, PathBuf};

/// Base filesystem directories relevant to uninstall cleanup on this machine.
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// Application config directory holding `device.json`, `bootstrap.json`, and `active_user.json`.
    pub config_dir: Option<PathBuf>,
    /// Currently active data root directory.
    pub data_root: PathBuf,
    /// Default data root directory; may still contain legacy data if the user moved `data_root`.
    pub default_data_root: PathBuf,
    /// Protected OS user directories (Home, Desktop, Documents, Downloads, Pictures, Videos, Music).
    pub protected_dirs: Vec<PathBuf>,
}

impl AppPaths {
    /// Resolves real paths from the current OS environment and application configuration.
    pub fn from_system() -> Self {
        let protected_dirs = [
            dirs::home_dir(),
            dirs::desktop_dir(),
            dirs::document_dir(),
            dirs::download_dir(),
            dirs::picture_dir(),
            dirs::video_dir(),
            dirs::audio_dir(),
        ]
        .into_iter()
        .flatten()
        .collect();
        Self {
            config_dir: crate::platform::config_dir(),
            data_root: crate::bootstrap::data_root(),
            default_data_root: crate::bootstrap::default_data_root(),
            protected_dirs,
        }
    }

    /// Returns deduplicated absolute data root directories to scan (active and default).
    pub(super) fn data_roots(&self) -> Vec<&Path> {
        let mut roots: Vec<&Path> = Vec::new();
        for root in [&self.data_root, &self.default_data_root] {
            if root.is_absolute() && !roots.contains(&root.as_path()) {
                roots.push(root);
            }
        }
        roots
    }

    /// Returns `true` if `dir` is a protected directory (an OS user directory or filesystem root).
    ///
    /// Protected directories are never removed even when empty, and matching subdirectories inside
    /// a protected data root are never removed recursively.
    pub(super) fn is_protected(&self, dir: &Path) -> bool {
        dir.parent().is_none() || self.protected_dirs.iter().any(|p| p == dir)
    }
}
