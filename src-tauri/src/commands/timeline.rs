//! Tauri commands for the All time page: the screenshots of one day and the color bar of each day.
//!
//! Each command only checks arguments and converts errors; the SQL lives in
//! [`crate::repo::timeline`]. A command queries one device. If all devices are selected, it
//! queries this device.

use chrono::NaiveDate;
use tauri::State;

use crate::error::{Error, Result};
use crate::repo::history_filter::DayRange;
use crate::repo::reports::DeviceFilter;
use crate::repo::timeline::{self, AppSegment, Screenshot};
use crate::storage::DbPool;

/// The maximum number of days in one color bar query.
const MAX_SEGMENT_DAYS: i64 = 31;

/// Returns the screenshots of `day`, oldest first.
#[tauri::command]
pub async fn get_screenshots(
    pool: State<'_, DbPool>,
    day: NaiveDate,
    device_id: Option<String>,
) -> std::result::Result<Vec<Screenshot>, String> {
    let device = device_to_query(device_id)?;
    timeline::screenshots(&pool, &device, day)
        .await
        .map_err(Into::into)
}

/// Returns the color bar segments of each day in `days`, oldest first.
///
/// # Errors
///
/// Returns an error if `days` is not 1 to 31 days.
#[tauri::command]
pub async fn get_app_segments(
    pool: State<'_, DbPool>,
    days: DayRange,
    device_id: Option<String>,
) -> std::result::Result<Vec<AppSegment>, String> {
    check_days(days)?;
    let device = device_to_query(device_id)?;
    timeline::app_segments(&pool, &device, days)
        .await
        .map_err(Into::into)
}

/// Checks that `days` is 1 to [`MAX_SEGMENT_DAYS`] days.
///
/// # Errors
///
/// Returns an error if the number of days is out of range.
fn check_days(days: DayRange) -> Result<()> {
    let count = (days.to - days.from).num_days() + 1;
    if !(1..=MAX_SEGMENT_DAYS).contains(&count) {
        return Err(Error::InvalidInputDyn(format!(
            "the date range must be 1 to {MAX_SEGMENT_DAYS} days"
        )));
    }
    Ok(())
}

/// Returns the id of the device to query.
///
/// If all devices are selected, this is the id of this device.
fn device_to_query(device_id: Option<String>) -> Result<String> {
    match DeviceFilter::from_option(device_id) {
        // Color bars of different devices would overlap, and the screenshots of other devices are
        // not on this device.
        DeviceFilter::All => Ok(crate::device::self_id()?.to_string()),
        DeviceFilter::Only(id) => Ok(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::{fresh_test_pool, TEST_SELF_ID};

    /// 2026 年 `from`（月, 日）到 `to`（月, 日）。
    fn range(from: (u32, u32), to: (u32, u32)) -> DayRange {
        let date = |(m, d)| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        DayRange {
            from: date(from),
            to: date(to),
        }
    }

    // 颜色条 1 到 31 天，两头都算：10 月 1 日到 31 日可以，到 11 月 1 日就超了；从比到晚也不行。
    #[test]
    fn color_bars_cover_1_to_31_days() {
        assert!(check_days(range((10, 1), (10, 1))).is_ok());
        assert!(check_days(range((10, 1), (10, 31))).is_ok());
        assert!(check_days(range((10, 1), (11, 1))).is_err());
        assert!(check_days(range((10, 2), (10, 1))).is_err());
    }

    // 选了一台就查那一台；没选、空的 id 是「所有设备」，查本机。
    #[tokio::test]
    async fn all_devices_means_this_device() {
        // 只为了设好本机的 id
        fresh_test_pool().await;

        let query = |id: Option<&str>| device_to_query(id.map(str::to_string)).unwrap();
        assert_eq!(query(Some("windows-pc")), "windows-pc");
        assert_eq!(query(None), TEST_SELF_ID);
        assert_eq!(query(Some("")), TEST_SELF_ID);
    }
}
