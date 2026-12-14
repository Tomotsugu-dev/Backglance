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

#[cfg(test)]
mod tests {
    use super::*;

    const SELF_ID: &str = "a";
    const CURSOR: &str = "2026-12-14T10:00:00Z";

    fn meta(name: &str, modified_time: &str) -> FileMeta {
        FileMeta {
            id: format!("id-{name}"),
            name: name.into(),
            modified_time: modified_time.into(),
            size: None,
        }
    }

    /// 文件名不重要的地方，只按修改时间造一串文件。
    fn files_at(times: &[&str]) -> Vec<FileMeta> {
        times
            .iter()
            .enumerate()
            .map(|(i, t)| {
                meta(
                    &format!("device.b.activities.2026-12-{:02}.ndjson", i + 1),
                    t,
                )
            })
            .collect()
    }

    /// 应用组文件排最前；应用组之间、其余文件之间都保持列表里的顺序。
    /// 认不出的文件名排在其余文件里，不排到前面。
    #[test]
    fn merge_order_puts_app_groups_first() {
        let files = [
            meta("device.b.app_group_members.json", "2026-12-14T10:01:00Z"),
            meta(
                "device.b.activities.2026-12-13.ndjson",
                "2026-12-14T10:02:00Z",
            ),
            meta("device.b.app_groups.json", "2026-12-14T10:03:00Z"),
            meta("readme.txt", "2026-12-14T10:04:00Z"),
            meta("device.c.app_groups.json", "2026-12-14T10:05:00Z"),
        ];
        assert_eq!(merge_order(&files), vec![2, 4, 0, 1, 3]);
    }

    /// 别的设备上传、属于本数据集、晚于游标的文件要合并，返回解析好的文件名。
    #[test]
    fn file_to_merge_returns_the_name_of_a_file_to_merge() {
        let f = meta(
            "device.b.activities.2026-12-13.ndjson",
            "2026-12-14T10:01:00Z",
        );
        assert_eq!(
            file_to_merge(&f, Dataset::Core, CURSOR, SELF_ID),
            Some(FileName {
                device_id: "b".into(),
                kind: FileKind::Activities("2026-12-13".parse().unwrap()),
            })
        );
    }

    /// 别的数据集的文件不归这里合并。
    #[test]
    fn file_to_merge_skips_a_file_of_another_dataset() {
        let f = meta("device.b.chat.json", "2026-12-14T10:01:00Z");
        assert_eq!(file_to_merge(&f, Dataset::Core, CURSOR, SELF_ID), None);
    }

    /// 修改时间等于游标的也跳过：游标之前的文件上一轮已经处理过。
    #[test]
    fn file_to_merge_skips_a_file_not_newer_than_the_cursor() {
        let same = meta("device.b.categories.json", CURSOR);
        let older = meta("device.b.categories.json", "2026-12-14T09:59:59Z");
        assert_eq!(file_to_merge(&same, Dataset::Core, CURSOR, SELF_ID), None);
        assert_eq!(file_to_merge(&older, Dataset::Core, CURSOR, SELF_ID), None);
    }

    /// 本机自己的文件不合并，墓碑也一样：合并本机自己的墓碑会删掉本机的数据。
    #[test]
    fn file_to_merge_skips_this_devices_own_file() {
        let f = meta("device.a.tombstone.json", "2026-12-14T10:01:00Z");
        assert_eq!(file_to_merge(&f, Dataset::Core, CURSOR, SELF_ID), None);
    }

    /// 认不出的文件名（多半是新版本加的种类）跳过。
    #[test]
    fn file_to_merge_skips_an_unknown_file_name() {
        let f = meta("device.b.notes.json", "2026-12-14T10:01:00Z");
        assert_eq!(file_to_merge(&f, Dataset::Core, CURSOR, SELF_ID), None);
    }

    /// 设计稿 2-pull.md 第 3 节的例子：f1、f2 能越过，f3 失败，游标停在 f2 的 10:01。
    /// f3 后面的 f4、f5 合并成功也不越过。
    #[test]
    fn next_cursor_stops_before_the_first_file_it_cannot_pass() {
        let files = files_at(&[
            "2026-12-14T10:00:00Z",
            "2026-12-14T10:01:00Z",
            "2026-12-14T10:02:00Z",
            "2026-12-14T10:02:00Z",
            "2026-12-14T10:03:00Z",
        ]);
        let handled = [true, true, false, true, true];
        assert_eq!(next_cursor(&files, &handled), Some("2026-12-14T10:01:00Z"));
    }

    /// f2 能越过，但和失败的 f3 时间相同：游标退到 f1 的时间。
    /// 游标停在 10:01 的话，下一轮只列晚于 10:01 的文件，f3 就再也列不到了。
    #[test]
    fn next_cursor_stays_before_a_failed_file_with_the_same_time() {
        let files = files_at(&[
            "2026-12-14T10:00:00Z",
            "2026-12-14T10:01:00Z",
            "2026-12-14T10:01:00Z",
        ]);
        let handled = [true, true, false];
        assert_eq!(next_cursor(&files, &handled), Some("2026-12-14T10:00:00Z"));
    }

    /// 第一个文件就不能越过，游标不动。
    #[test]
    fn next_cursor_is_none_when_the_first_file_cannot_pass() {
        let files = files_at(&[
            "2026-12-14T10:00:00Z",
            "2026-12-14T10:01:00Z",
            "2026-12-14T10:02:00Z",
        ]);
        let handled = [false, true, true];
        assert_eq!(next_cursor(&files, &handled), None);
    }

    /// 全部能越过，游标走到最后一个文件。
    #[test]
    fn next_cursor_reaches_the_last_file_when_every_file_passes() {
        let files = files_at(&[
            "2026-12-14T10:00:00Z",
            "2026-12-14T10:01:00Z",
            "2026-12-14T10:02:00Z",
        ]);
        let handled = [true, true, true];
        assert_eq!(next_cursor(&files, &handled), Some("2026-12-14T10:02:00Z"));
    }
}
