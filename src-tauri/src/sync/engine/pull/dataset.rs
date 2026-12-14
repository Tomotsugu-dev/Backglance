//! Pure helpers for pulling a single dataset: ordering files for merge,
//! filtering files to merge, and computing the next pull cursor.

use crate::sync::cloud::FileMeta;
use crate::sync::file_name::{Dataset, FileKind, FileName};

/// Returns indices into `files` in merge order: `AppGroups` files come first,
/// and all other files keep their original relative order.
pub(super) fn merge_order(files: &[FileMeta]) -> Vec<usize> {
    // Group files go first: `app_group_members.group_id` is a foreign key, so a
    // member merged before its group is rejected, and the cursor then moves past
    // the file for good. Indices are sorted rather than `files` itself because
    // `handled[i]` must stay in the list order the cursor is computed from.
    let rank = |name: &str| -> u8 {
        match FileName::parse(name) {
            Some(FileName {
                kind: FileKind::AppGroups,
                ..
            }) => 0,
            _ => 1,
        }
    };
    let mut idx: Vec<usize> = (0..files.len()).collect();
    idx.sort_by_key(|&i| rank(&files[i].name));
    idx
}

/// Returns the parsed [`FileName`] if `f` should be merged by `dataset`, or
/// `None` if it can be skipped and passed by the cursor.
pub(super) fn file_to_merge(
    f: &FileMeta,
    dataset: Dataset,
    cursor: &str,
    self_id: &str,
) -> Option<FileName> {
    // Unknown file name (likely from a newer version): skip and let the cursor pass.
    let name = FileName::parse(&f.name)?;
    // Belongs to another dataset or already merged in an earlier round.
    if name.kind.dataset() != dataset || f.modified_time.as_str() <= cursor {
        return None;
    }
    // This device's own files are never merged: its rows are the originals. Its
    // own tombstone in particular must not be: removing this device while keeping
    // local data uploads one, and applying it would delete that data here.
    if name.device_id == self_id {
        return None;
    }
    Some(name)
}

/// Returns the latest modification timestamp the pull cursor may advance to, or
/// `None` if it cannot advance past any file.
///
/// `handled[i]` corresponds to `files[i]` and is `true` when the cursor may
/// pass that file.
pub(super) fn next_cursor<'f>(files: &'f [FileMeta], handled: &[bool]) -> Option<&'f str> {
    // The next list asks for files modified after the cursor, so it may only move
    // past handled files, and only to a time strictly before the first unhandled
    // one: a failed file sharing that time would never be listed again.
    let first_unhandled_time = files
        .iter()
        .zip(handled)
        .find(|(_, ok)| !**ok)
        .map(|(f, _)| f.modified_time.as_str());
    files
        .iter()
        .zip(handled)
        .take_while(|(_, ok)| **ok)
        .map(|(f, _)| f.modified_time.as_str())
        .filter(|t| match first_unhandled_time {
            Some(fu) => *t < fu,
            None => true,
        })
        .last()
}
