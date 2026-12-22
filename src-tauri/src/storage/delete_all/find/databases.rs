//! Discovers application SQLite databases and extracts persisted screenshot and model directories.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::regular_files_in;
use crate::repo::relink::root_of;
use crate::repo::settings::Settings;
use crate::storage::delete_all::paths::AppPaths;

/// SQLite companion file suffixes (WAL, shared memory, rollback journal).
const SIDE_FILE_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Custom directories extracted from application databases.
#[derive(Debug, Default)]
pub(super) struct StoredFolders {
    /// Screenshot roots from current settings and historical capture records.
    pub screenshot_dirs: BTreeSet<PathBuf>,
    /// Custom AI model directories from settings.
    pub model_dirs: BTreeSet<PathBuf>,
}

/// Scans all data roots and returns main and memory databases across all accounts, including
/// SQLite companion files.
///
/// For each `.sqlite` file, its `-wal`, `-shm`, and `-journal` companion paths are included even
/// if they do not exist yet, because opening a database read-only in [`read_stored_folders`] can
/// cause SQLite to create `-wal` and `-shm` files.
pub(super) fn find_databases(paths: &AppPaths) -> Vec<PathBuf> {
    let mut databases = Vec::new();
    for (path, name) in paths.data_roots().into_iter().flat_map(regular_files_in) {
        if !is_database_file_name(&name) {
            continue;
        }
        if name.ends_with(".sqlite") {
            for suffix in SIDE_FILE_SUFFIXES {
                databases.push(path.with_file_name(format!("{name}{suffix}")));
            }
        }
        databases.push(path);
    }
    databases
}

/// Opens each database read-only to extract screenshot and model directories; unreadable databases
/// are logged and skipped.
pub(super) fn read_stored_folders(databases: &[PathBuf]) -> StoredFolders {
    let mut stored = StoredFolders::default();
    for db in databases {
        let Some(name) = db.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Open only primary `.sqlite` files; skip `-wal`, `-shm`, and `-journal` side files.
        if !name.ends_with(".sqlite") {
            continue;
        }
        let conn = match Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => conn,
            Err(e) => {
                log::warn!("could not open {}: {e}", db.display());
                continue;
            }
        };
        // Main and memory databases are stored separately and can be cleared or corrupted
        // independently, so both are scanned for historical screenshot roots; only main databases
        // contain `settings_store`.
        if name.starts_with("hindsight-memory") {
            read_screenshot_roots(&conn, "SELECT path FROM frames", &mut stored);
        } else {
            read_settings_folders(&conn, &mut stored);
            read_screenshot_roots(&conn, "SELECT screenshot_path FROM activities", &mut stored);
        }
    }
    stored
}

/// Returns `true` if `name` matches an application database filename.
///
/// Accepted grammar: `(hindsight | hindsight-memory)[.<account>].sqlite[-wal | -shm | -journal]`,
/// where `<account>` is non-empty and contains no `.`.
fn is_database_file_name(name: &str) -> bool {
    let base = SIDE_FILE_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    let Some(stem) = base.strip_suffix(".sqlite") else {
        return false;
    };
    // Strip the longer `hindsight-memory` prefix first so `hindsight` does not leave `-memory`.
    let Some(rest) = stem
        .strip_prefix("hindsight-memory")
        .or_else(|| stem.strip_prefix("hindsight"))
    else {
        return false;
    };
    // Remaining text must be empty (default DB) or a single `.<account>` segment.
    match rest.strip_prefix('.') {
        None => rest.is_empty(),
        Some(account) => !account.is_empty() && !account.contains('.'),
    }
}

/// Reads the configured screenshot and AI model directories from `settings_store`.
fn read_settings_folders(conn: &Connection, stored: &mut StoredFolders) {
    let data: String =
        match conn.query_row("SELECT data FROM settings_store WHERE id = 1", [], |r| {
            r.get(0)
        }) {
            Ok(data) => data,
            Err(e) => {
                log::warn!("could not read the settings: {e}");
                return;
            }
        };
    let Ok(settings) = serde_json::from_str::<Settings>(&data) else {
        log::warn!("could not parse the settings");
        return;
    };
    stored
        .screenshot_dirs
        .extend(usable_dir(&settings.screenshot_path));
    stored
        .model_dirs
        .extend(usable_dir(&settings.ai.models_path));
}

/// Runs a single-column query of historical screenshot paths and derives their screenshot roots.
fn read_screenshot_roots(conn: &Connection, query: &str, stored: &mut StoredFolders) {
    let result = conn.prepare(query).and_then(|mut stmt| {
        let paths = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
        for path in paths.flatten().flatten() {
            if let Some(root) =
                root_of(Path::new(&path)).and_then(|r| usable_dir(&r.to_string_lossy()))
            {
                stored.screenshot_dirs.insert(root);
            }
        }
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("could not read the screenshot paths: {e}");
    }
}

/// Trims whitespace and returns an absolute path, or `None` if empty or relative.
fn usable_dir(path: &str) -> Option<PathBuf> {
    let path = Path::new(path.trim());
    path.is_absolute().then(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_file_names() {
        for name in [
            "hindsight.sqlite",
            "hindsight.sqlite-wal",
            "hindsight.webdav-23cc0b98dfc64390.sqlite-shm",
            "hindsight-memory.sqlite",
            "hindsight-memory.123456.sqlite-journal",
        ] {
            assert!(is_database_file_name(name), "{name}");
        }
        for name in [
            "hindsight-backup.sqlite",
            "hindsight.sqlite.bak",
            "hindsight..sqlite",
            "hindsight.a.b.sqlite",
            "notes.sqlite",
            "hindsight.db",
        ] {
            assert!(!is_database_file_name(name), "{name}");
        }
    }
}
