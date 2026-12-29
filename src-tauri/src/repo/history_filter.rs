//! The range of days on the All time page, and the filter for keyword search: days, hours, apps,
//! categories and device.
//!
//! Entry points:
//! - [`HistoryFilter`]: the filter, with [`DayRange`] and [`HourRange`].
//! - [`matching_processes`]: returns the names of the processes that match the apps and
//!   categories of a filter.
//!
//! Days and hours use the current time zone of this device, the same as the times on the page.

use chrono::{DateTime, Days, FixedOffset, Local, NaiveDate, NaiveTime};
use serde::Deserialize;

use crate::error::Result;
use crate::repo::reports::DeviceFilter;
use crate::storage::{DbPool, SqliteResultExt};

/// The filter selected for keyword search on the All time page.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryFilter {
    /// The selected range of days. `None` means all days.
    pub days: Option<DayRange>,
    /// The selected hours, applied to every day in the range. `None` means the whole day.
    pub hours: Option<HourRange>,
    /// The selected apps: app group ids, or process names for processes without a group. An empty
    /// list means all apps.
    pub apps: Vec<String>,
    /// The selected categories: category ids, with `other` for uncategorized. An empty list means
    /// all categories.
    pub categories: Vec<String>,
    /// The selected device id. `None` or an empty id means all devices, as on the stats pages.
    pub device_id: Option<String>,
}

/// A range of days, including both `from` and `to`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct DayRange {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

/// A range of hours in a day, including `from` but not `to`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct HourRange {
    pub from: NaiveTime,
    /// The end time. 00:00 means the end of the day, because `NaiveTime` cannot hold 24:00.
    pub to: NaiveTime,
}

impl HistoryFilter {
    /// Checks whether both the app and the category match the filter.
    fn contains_app(&self, app_id: &str, category_id: &str) -> bool {
        let has = |ids: &[String], id: &str| ids.is_empty() || ids.iter().any(|i| i == id);
        has(&self.apps, app_id) && has(&self.categories, category_id)
    }

    /// Checks whether the device matches the filter.
    pub fn contains_device(&self, device_id: &str) -> bool {
        match DeviceFilter::from_option(self.device_id.clone()) {
            DeviceFilter::All => true,
            DeviceFilter::Only(id) => id == device_id,
        }
    }

    /// Checks whether `time` is in the selected days and hours.
    ///
    /// Days and hours are in the current time zone of this device.
    pub fn contains_time(&self, time: DateTime<FixedOffset>) -> bool {
        let time = time.with_timezone(&Local);
        self.days
            .is_none_or(|days| days.contains(time.date_naive()))
            && self.hours.is_none_or(|hours| hours.contains(time.time()))
    }
}

impl DayRange {
    pub fn contains(&self, day: NaiveDate) -> bool {
        self.from <= day && day <= self.to
    }

    /// Returns the `local_date` bounds to query for records that may overlap `self`.
    ///
    /// Because `local_date` is stored in the capture-time time zone and an activity can cross
    /// midnight, this range is wider than `self` so an indexed `local_date` query does not miss
    /// matching rows. It also pulls in neighboring days, so callers must still filter by exact
    /// timestamp.
    pub fn local_date_bounds(&self) -> DayRange {
        // Time zones differ by at most 26 hours, so capture-time `local_date` and the current
        // local date can differ by up to 2 days. Subtract 1 more day from `from` for activities
        // that started the previous day and crossed midnight into `self.from`.
        DayRange {
            from: self
                .from
                .checked_sub_days(Days::new(3))
                .unwrap_or(self.from),
            to: self.to.checked_add_days(Days::new(2)).unwrap_or(self.to),
        }
    }
}

impl HourRange {
    fn contains(&self, time: NaiveTime) -> bool {
        self.from <= time && (time < self.to || self.to == NaiveTime::MIN)
    }
}

// TODO: `Apps` in `ai/tools/kinds/search/ocr.rs` also looks up the app and category of a process.
// Use one lookup for both
/// Returns the names in `processes` that match the apps and categories of `filter`.
///
/// Uses the category of the app itself, without website rules.
pub async fn matching_processes(
    pool: &DbPool,
    processes: Vec<String>,
    filter: &HistoryFilter,
) -> Result<Vec<String>> {
    let processes = serde_json::to_string(&processes)?;
    let apps: Vec<(String, String, String)> = pool
        .0
        .call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT p.value, COALESCE(g.id, p.value), COALESCE(c.id, 'other')
                       FROM json_each(?1) p
                       LEFT JOIN app_group_members gm
                         ON gm.process_name = p.value AND gm.deleted_at IS NULL
                       LEFT JOIN app_groups g ON g.id = gm.group_id AND g.deleted_at IS NULL
                       LEFT JOIN categories c ON c.id = g.category_id AND c.deleted_at IS NULL
                      ORDER BY p.key",
                )
                .db()?;
            let apps = stmt
                .query_map([processes], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(apps)
        })
        .await?;
    Ok(apps
        .into_iter()
        .filter(|(_, app_id, category_id)| filter.contains_app(app_id, category_id))
        .map(|(process, _, _)| process)
        .collect())
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;
    use crate::repo::classification::site_rules;
    use crate::repo::test_util::{fresh_test_pool, group, solo, strings};

    /// 测试里的「这一天」。
    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()
    }

    /// 离「这一天」`offset` 天的日期。
    fn day_off(offset: i64) -> NaiveDate {
        day() + Duration::days(offset)
    }

    /// 本机时区下 `date` 的 h 点 m 分。
    fn at(date: NaiveDate, h: u32, m: u32) -> DateTime<Local> {
        Local
            .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
            .single()
            .unwrap()
    }

    /// 时段写成（时, 分）。
    fn hour_range(from: (u32, u32), to: (u32, u32)) -> HourRange {
        let time = |(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        HourRange {
            from: time(from),
            to: time(to),
        }
    }

    fn of_apps(apps: &[&str]) -> HistoryFilter {
        HistoryFilter {
            apps: strings(apps),
            ..Default::default()
        }
    }

    fn of_categories(categories: &[&str]) -> HistoryFilter {
        HistoryFilter {
            categories: strings(categories),
            ..Default::default()
        }
    }

    /// `processes` 里符合 `filter` 的进程。
    async fn matching(pool: &DbPool, processes: &[&str], filter: &HistoryFilter) -> Vec<String> {
        matching_processes(pool, strings(processes), filter)
            .await
            .unwrap()
    }

    // 页面发来的条件：日期是 YYYY-MM-DD，钟点是 HH:MM，没选的是 null。
    #[test]
    fn history_filter_reads_what_the_page_sends() {
        let nothing: HistoryFilter = serde_json::from_str(
            r#"{"days":null,"hours":null,"apps":[],"categories":[],"deviceId":null}"#,
        )
        .unwrap();
        let everything: HistoryFilter = serde_json::from_str(
            r#"{
                "days": { "from": "2026-11-24", "to": "2026-11-25" },
                "hours": { "from": "18:00", "to": "00:00" },
                "apps": ["Chrome"],
                "categories": ["video"],
                "deviceId": "windows-pc"
            }"#,
        )
        .unwrap();

        assert_eq!(nothing, HistoryFilter::default());
        assert_eq!(
            everything,
            HistoryFilter {
                days: Some(DayRange {
                    from: day_off(-1),
                    to: day(),
                }),
                hours: Some(hour_range((18, 0), (0, 0))),
                apps: strings(&["Chrome"]),
                categories: strings(&["video"]),
                device_id: Some("windows-pc".into()),
            }
        );
    }

    // 选了一台设备就只要那一台；没选，哪台都行。空的 id 和统计页一样，也是所有设备。
    #[test]
    fn history_filter_contains_the_selected_device() {
        let on = |device: &str| HistoryFilter {
            device_id: Some(device.into()),
            ..Default::default()
        };

        assert!(on("mac").contains_device("mac"));
        assert!(!on("mac").contains_device("windows-pc"));
        assert!(on("").contains_device("windows-pc"));
        assert!(HistoryFilter::default().contains_device("windows-pc"));
    }

    // 日期两头都算，时段不含结束那一刻，两个都选了要同时满足；都没选，什么时间都行。
    #[test]
    fn history_filter_contains_the_selected_days_and_hours() {
        let both = HistoryFilter {
            days: Some(DayRange {
                from: day(),
                to: day_off(1),
            }),
            hours: Some(hour_range((9, 0), (10, 0))),
            ..Default::default()
        };
        let contains = |date, h, m| both.contains_time(at(date, h, m).fixed_offset());

        assert!(contains(day(), 9, 0));
        assert!(contains(day_off(1), 9, 59));
        assert!(!contains(day(), 10, 0));
        assert!(!contains(day(), 8, 59));
        assert!(!contains(day_off(-1), 9, 30));
        assert!(!contains(day_off(2), 9, 30));
        assert!(HistoryFilter::default().contains_time(at(day(), 3, 0).fixed_offset()));
    }

    // 到 00:00 是到这一天结束：18:00 到 00:00 包含 23:59，不包含这一天开头的 00:00；00:00 到
    // 00:00 是全天。别的时候从不早于到，什么时间都不包含。
    #[test]
    fn history_filter_treats_an_end_of_midnight_as_the_end_of_the_day() {
        let contains = |from, to, h, m| {
            let filter = HistoryFilter {
                hours: Some(hour_range(from, to)),
                ..Default::default()
            };
            filter.contains_time(at(day(), h, m).fixed_offset())
        };

        assert!(contains((18, 0), (0, 0), 18, 0));
        assert!(contains((18, 0), (0, 0), 23, 59));
        assert!(!contains((18, 0), (0, 0), 17, 59));
        assert!(!contains((18, 0), (0, 0), 0, 0));
        assert!(contains((0, 0), (0, 0), 0, 0));
        assert!(contains((0, 0), (0, 0), 23, 59));
        assert!(!contains((9, 10), (9, 10), 9, 10));
        assert!(!contains((10, 5), (9, 15), 9, 30));
    }

    // 按本机当前时区算：在快 3 小时的时区记的本机 22:30，写成第二天 01:30，仍算这一天的 22 点。
    #[test]
    fn history_filter_reads_times_in_the_time_zone_of_this_computer() {
        let time = at(day(), 22, 30);
        let offset = FixedOffset::east_opt(time.offset().local_minus_utc() + 3 * 3600).unwrap();
        let filter = HistoryFilter {
            days: Some(DayRange {
                from: day(),
                to: day(),
            }),
            hours: Some(hour_range((22, 0), (23, 0))),
            ..Default::default()
        };

        assert!(filter.contains_time(time.with_timezone(&offset)));
        assert!(!filter.contains_time((time + Duration::hours(3)).fixed_offset()));
    }

    // 开头多三天，结尾多两天。日期已经到头时不多圈，也不能 panic。
    #[test]
    fn local_date_bounds_reach_past_the_days_on_both_sides() {
        let bounds = |from, to| DayRange { from, to }.local_date_bounds();

        assert_eq!(
            bounds(day(), day_off(1)),
            DayRange {
                from: day_off(-3),
                to: day_off(3),
            }
        );
        let every_day = DayRange {
            from: NaiveDate::MIN,
            to: NaiveDate::MAX,
        };
        assert_eq!(bounds(every_day.from, every_day.to), every_day);
    }

    // 选应用：组 id 对上的进程都要，一个组可以有几个进程；没有组的进程用进程名选。
    #[tokio::test]
    async fn matching_processes_filters_by_app() {
        let pool = fresh_test_pool().await;
        group(
            &pool,
            "Visual Studio Code",
            "VS Code",
            Some("code"),
            &["Code", "Code.exe"],
        )
        .await;
        solo(&pool, "Chrome", "browse").await;
        let all = ["Code", "Code.exe", "Chrome", "mystery"];

        let vscode = of_apps(&["Visual Studio Code"]);
        assert_eq!(matching(&pool, &all, &vscode).await, ["Code", "Code.exe"]);
        let two = of_apps(&["Chrome", "mystery"]);
        assert_eq!(matching(&pool, &all, &two).await, ["Chrome", "mystery"]);
        let absent = of_apps(&["Slack"]);
        assert!(matching(&pool, &all, &absent).await.is_empty());
    }

    // 选分类：用应用自己的分类，没有组的进程、分类被删掉的应用都是 other。网站规则不算：
    // Chrome 有视频网站的规则，选「视频」也选不到它。
    #[tokio::test]
    async fn matching_processes_filters_by_the_category_of_the_app() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Code", "code").await;
        solo(&pool, "Chrome", "browse").await;
        solo(&pool, "Orphan", "no-such-category").await;
        site_rules::set(&pool, "bilibili.com", "video")
            .await
            .unwrap();
        let all = ["Code", "Chrome", "Orphan", "mystery"];

        let code = of_categories(&["code"]);
        assert_eq!(matching(&pool, &all, &code).await, ["Code"]);
        let other = of_categories(&["other"]);
        assert_eq!(matching(&pool, &all, &other).await, ["Orphan", "mystery"]);
        let video = of_categories(&["video"]);
        assert!(matching(&pool, &all, &video).await.is_empty());
    }

    // 应用和分类都选了，要同时符合；都没选，全部都要。
    #[tokio::test]
    async fn matching_processes_needs_both_the_app_and_the_category() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Code", "code").await;
        solo(&pool, "Chrome", "browse").await;
        let all = ["Code", "Chrome"];

        let both = HistoryFilter {
            apps: strings(&["Code", "Chrome"]),
            categories: strings(&["browse"]),
            ..Default::default()
        };
        assert_eq!(matching(&pool, &all, &both).await, ["Chrome"]);
        let nothing = HistoryFilter::default();
        assert_eq!(matching(&pool, &all, &nothing).await, all);
    }
}
