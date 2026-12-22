//! Converts between the engine's flat file names and WebDAV paths.

use crate::sync::file_name::FileName;

// ─────────────── Directory Layout (ADR-0007 §1) ───────────────
//
// Paths are relative to the sync root (`/hindsight/` on the server); the
// client prepends the root. Which names exist, and which kinds are day
// files, is `file_name.rs`'s business; this module only places them.
//
//   device.<id>.<kind>.<date>.ndjson  ↔  <id>/<kind>/<year>/<date>.ndjson
//   device.<id>.<kind>.json           ↔  <id>/<kind>.json

/// Converts the engine's flat file name into a WebDAV path.
/// Returns `None` for names that do not match the sync file format.
pub(crate) fn flat_name_to_path(flat_name: &str) -> Option<String> {
    let FileName { device_id, kind } = FileName::parse(flat_name)?;
    if !is_valid_path(&device_id) {
        return None;
    }
    let segment = kind.segment();
    match kind.date() {
        // <id>/<kind>/<year>/<date>.ndjson
        Some(date) => Some(format!(
            "{device_id}/{segment}/{}/{date}.ndjson",
            date.format("%Y")
        )),
        // <id>/<kind>.json
        None => Some(format!("{device_id}/{segment}.json")),
    }
}

/// Converts a WebDAV path back into the engine's flat file name.
/// Returns `None` for paths that do not correspond to the sync file layout.
pub(crate) fn path_to_flat_name(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let flat_name = match parts.as_slice() {
        // <id>/<kind>/<year>/<date>.ndjson  ->  device.<id>.<kind>.<date>.ndjson
        [id, kind, year, file] if is_valid_path(id) => {
            let date = file.strip_suffix(".ndjson")?;
            if date.get(..4)? != *year {
                return None;
            }
            format!("device.{id}.{kind}.{date}.ndjson")
        }
        // <id>/<kind>.json  ->  device.<id>.<kind>.json
        [id, file] if is_valid_path(id) => {
            let kind = file.strip_suffix(".json")?;
            format!("device.{id}.{kind}.json")
        }
        _ => return None,
    };
    // The tree may hold files the engine never wrote; only names it knows come back.
    FileName::parse(&flat_name).map(|_| flat_name)
}

/// Returns a temporary upload path in the same directory as the final path.
pub(crate) fn temporary_upload_path(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/.tmp-{file}"),
        None => format!(".tmp-{path}"),
    }
}

/// Return true if the string is a valid path segment:
/// non-empty and does not contain '.' or '/'.
fn is_valid_path(s: &str) -> bool {
    !s.is_empty() && !s.contains(['.', '/'])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 三种文件各落到布局里的位置；日文件按年份分目录。
    #[test]
    fn flat_name_to_path_places_each_kind() {
        assert_eq!(
            flat_name_to_path("device.abc.activities.2026-09-20.ndjson").as_deref(),
            Some("abc/activities/2026/2026-09-20.ndjson")
        );
        assert_eq!(
            flat_name_to_path("device.abc.memory.2026-09-20.ndjson").as_deref(),
            Some("abc/memory/2026/2026-09-20.ndjson")
        );
        assert_eq!(
            flat_name_to_path("device.abc.categories.json").as_deref(),
            Some("abc/categories.json")
        );
    }

    /// 引擎不写的名字不给路径：前缀不对、日期不成形、设备 id 带点或为空、不认识的种类。
    #[test]
    fn flat_name_to_path_rejects_names_the_engine_never_writes() {
        assert_eq!(flat_name_to_path("readme.txt"), None);
        assert_eq!(
            flat_name_to_path("device.abc.activities.today.ndjson"),
            None
        );
        assert_eq!(flat_name_to_path("device.a.b.categories.json"), None);
        assert_eq!(flat_name_to_path("device..categories.json"), None);
        assert_eq!(flat_name_to_path("device.abc.notes.json"), None);
    }

    /// 扁平名 → 路径 → 扁平名回到原样，每种文件各走一遍。
    #[test]
    fn path_to_flat_name_inverts_flat_name_to_path() {
        for name in [
            "device.abc.activities.2026-09-20.ndjson",
            "device.abc.memory.2026-09-20.ndjson",
            "device.abc.tombstone.json",
        ] {
            let path = flat_name_to_path(name).unwrap();
            assert_eq!(path_to_flat_name(&path).as_deref(), Some(name), "{name}");
        }
    }

    /// 列目录会看到、但不能当成同步文件的东西：临时名、目录本身、放错年份的日文件、
    /// 多余层级、不认识的种类。
    #[test]
    fn path_to_flat_name_skips_what_a_listing_must_ignore() {
        assert_eq!(
            path_to_flat_name("abc/activities/2026/.tmp-2026-09-20.ndjson"),
            None
        );
        assert_eq!(path_to_flat_name("abc/.tmp-categories.json"), None);
        assert_eq!(path_to_flat_name("abc/notes.json"), None);
        assert_eq!(
            path_to_flat_name("abc/categories/2026/2026-09-20.ndjson"),
            None
        );
        assert_eq!(path_to_flat_name("abc/activities/2026"), None);
        assert_eq!(
            path_to_flat_name("abc/activities/2025/2026-09-20.ndjson"),
            None
        );
        assert_eq!(
            path_to_flat_name("abc/activities/2026/x/2026-09-20.ndjson"),
            None
        );
    }

    /// 设备 id 是空的路径不算同步文件，日文件和单份文件都一样。
    #[test]
    fn path_to_flat_name_rejects_an_empty_device_id() {
        assert_eq!(
            path_to_flat_name("/activities/2026/2026-09-20.ndjson"),
            None
        );
        assert_eq!(path_to_flat_name("/categories.json"), None);
    }

    /// 临时名留在同一目录，只改文件名。
    #[test]
    fn temporary_upload_path_stays_in_the_same_directory() {
        assert_eq!(
            temporary_upload_path("abc/activities/2026/2026-09-20.ndjson"),
            "abc/activities/2026/.tmp-2026-09-20.ndjson"
        );
    }
}
