//! Queries the screenshots and color bars shown on the All time page.
//!
//! Entry points:
//! - [`screenshots`]: returns the screenshots of one device that match a filter.
//! - [`HistoryFilter`]: the filter: days ([`DayRange`]), hours ([`HourRange`]), apps and
//!   categories.
//! - [`Screenshot`]: the file path, capture time, window title, app and category of one
//!   screenshot.
//! - [`app_segments`]: returns the color bars of one device, which show the app in use at each
//!   time of the day.
//! - [`AppSegment`]: the start time, end time, app and category of one segment of a color bar.
//! - [`matching_processes`]: returns the names of the processes that match the apps and
//!   categories of a filter.
//!
//! Categories and exclusions follow the same rules as the stats pages: website rules come before
//! the category of the app, and ignored windows and the "Excluded from stats" and "Private"
//! categories are left out.
//! Days and hours use the current time zone of this device, the same as the times on the page.
//! Each query covers one device, because screenshot files stay on the device that took them.

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::repo::classification::sql::{from_stats_category_sql, matching_rule_host_sql};
use crate::repo::reports::{parse_stored_time, split_by_date};
use crate::storage::{DbPool, SqliteResultExt};

/// Filter for screenshots. A screenshot must match every field.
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
    /// Checks whether `screenshot` matches the hours, apps and categories.
    ///
    /// Does not check `days`: [`load_screenshots_for_days`] already filters by them. `captured_at`
    /// is the capture time in the current time zone of this device.
    fn matches(&self, captured_at: NaiveTime, screenshot: &Screenshot) -> bool {
        self.hours.is_none_or(|hours| hours.contains(captured_at))
            && self.contains_app(&screenshot.app_id, &screenshot.category_id)
    }

    /// Checks whether both the app and the category match the filter.
    fn contains_app(&self, app_id: &str, category_id: &str) -> bool {
        let has = |ids: &[String], id: &str| ids.is_empty() || ids.iter().any(|i| i == id);
        has(&self.apps, app_id) && has(&self.categories, category_id)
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
    fn contains(&self, day: NaiveDate) -> bool {
        self.from <= day && day <= self.to
    }
}

impl HourRange {
    fn contains(&self, time: NaiveTime) -> bool {
        self.from <= time && (time < self.to || self.to == NaiveTime::MIN)
    }
}

/// One screenshot, with its app and category.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Screenshot {
    /// Absolute path of the image. The file may already be cleaned up.
    pub screenshot_path: String,
    /// Capture time in RFC 3339, with the time zone offset at capture.
    pub captured_at: String,
    /// Window title at capture, or an empty string if there was none.
    pub window_title: String,
    /// App group id, or the process name if the process has no group.
    pub app_id: String,
    /// Display name of the app group, or the process name if the process has no group.
    pub app_name: String,
    /// Process name, used to look up the app icon.
    pub app_process: String,
    /// Category id, `other` if uncategorized.
    pub category_id: String,
}

/// One segment of a color bar: one app in one category, used without a break.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSegment {
    /// Start time in RFC 3339, in the current time zone of this device.
    pub started_at: String,
    /// End time, in the same format as `started_at`. Midnight is 00:00 of the next day.
    pub ended_at: String,
    /// App group id, or the process name if the process has no group.
    pub app_id: String,
    /// Display name of the app group, or the process name if the process has no group.
    pub app_name: String,
    /// Process name, used to look up the app icon.
    pub app_process: String,
    /// Category id, `other` if uncategorized.
    pub category_id: String,
}

impl AppSegment {
    /// Checks whether this segment can extend `last`.
    ///
    /// Both must have the same day, app and category, with no gap between them.
    fn can_extend(&self, last: &AppSegment) -> bool {
        self.started_at == last.ended_at
            // Two segments cut at midnight have no gap between them, but belong to different days.
            // The first 10 characters of RFC 3339 are the date.
            && self.started_at.get(..10) == last.started_at.get(..10)
            // Different apps need separate segments, even if they have the same category.
            && self.app_id == last.app_id
            // Different websites in the same browser can have different categories.
            && self.category_id == last.category_id
    }
}

/// Returns the screenshots of `device` that match `filter`, oldest first.
pub async fn screenshots(
    pool: &DbPool,
    device: &str,
    filter: &HistoryFilter,
) -> Result<Vec<Screenshot>> {
    let mut found: Vec<_> = load_screenshots_for_days(pool, device, filter.days)
        .await?
        .into_iter()
        .filter_map(|screenshot| Some((parse_stored_time(&screenshot.captured_at)?, screenshot)))
        .filter(|(captured_at, screenshot)| {
            filter.matches(captured_at.with_timezone(&Local).time(), screenshot)
        })
        .collect();
    // Records can have different time zone offsets, so sort by the parsed time, not by the string.
    found.sort_by_key(|(captured_at, _)| *captured_at);
    Ok(found
        .into_iter()
        .map(|(_, screenshot)| screenshot)
        .collect())
}

/// Loads the screenshots `device` took in `days`, in no particular order.
///
/// If `days` is `None`, returns the screenshots of all days.
async fn load_screenshots_for_days(
    pool: &DbPool,
    device: &str,
    days: Option<DayRange>,
) -> Result<Vec<Screenshot>> {
    let device = device.to_string();
    let from_day = days.map(|days| days.from.to_string());
    let to_day = days.map(|days| days.to.to_string());
    let screenshots = pool
        .0
        .call(move |conn| {
            // Do not use `local_date`: it is the date in the time zone at capture, which can differ
            // from the date in the current time zone of this device.
            let sql = format!(
                "WITH RECURSIVE {host_rule}
                 SELECT a.screenshot_path, a.started_at, COALESCE(a.window_title, ''),
                        COALESCE(g.id, a.process_name), COALESCE(g.display_name, a.process_name),
                        a.process_name, COALESCE(c.id, 'other')
                 {from}
                  WHERE a.device_id = ?1
                    AND (?2 IS NULL OR date(a.started_at, 'localtime') BETWEEN ?2 AND ?3)
                    AND a.screenshot_path IS NOT NULL
                    AND a.excluded = 0
                    AND c.id IS NOT 'hidden' AND c.id IS NOT 'private'",
                host_rule = matching_rule_host_sql(
                    "SELECT DISTINCT url_host FROM activities WHERE url_host <> ''"
                ),
                from = from_stats_category_sql("activities"),
            );
            let mut stmt = conn.prepare(&sql).db()?;
            let screenshots = stmt
                .query_map(rusqlite::params![device, from_day, to_day], |row| {
                    Ok(Screenshot {
                        screenshot_path: row.get(0)?,
                        captured_at: row.get(1)?,
                        window_title: row.get(2)?,
                        app_id: row.get(3)?,
                        app_name: row.get(4)?,
                        app_process: row.get(5)?,
                        category_id: row.get(6)?,
                    })
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(screenshots)
        })
        .await?;
    Ok(screenshots)
}

/// Returns the color bar segments of `device` in `days`, oldest first.
///
/// Each segment belongs to one day. A gap is time with no record, or with a record that is left
/// out.
pub async fn app_segments(pool: &DbPool, device: &str, days: DayRange) -> Result<Vec<AppSegment>> {
    let mut segments: Vec<AppSegment> = Vec::new();
    for record in load_records_for_days(pool, device, days).await? {
        let (Some(start), Some(end)) = (
            parse_stored_time(&record.started_at),
            parse_stored_time(&record.ended_at),
        ) else {
            continue;
        };
        // `split_by_date` cuts at midnight in the time zone of its input, so convert to the current
        // time zone of this device first.
        let start = start.with_timezone(&Local).fixed_offset();
        let end = end.with_timezone(&Local).fixed_offset();
        for (day, start, end) in split_by_date(start, end) {
            if !days.contains(day) {
                continue;
            }
            let segment = AppSegment {
                started_at: start.to_rfc3339(),
                ended_at: end.to_rfc3339(),
                ..record.clone()
            };
            match segments.last_mut() {
                Some(last) if segment.can_extend(last) => last.ended_at = segment.ended_at,
                _ => segments.push(segment),
            }
        }
    }
    Ok(segments)
}

/// Loads the activity records of `device` that overlap `days`, oldest first.
///
/// Each record is one segment that can still cross midnight, with the times as stored.
async fn load_records_for_days(
    pool: &DbPool,
    device: &str,
    days: DayRange,
) -> Result<Vec<AppSegment>> {
    let device = device.to_string();
    let from_day = days.from.to_string();
    let to_day = days.to.to_string();
    let records = pool
        .0
        .call(move |conn| {
            let sql = format!(
                "WITH RECURSIVE {host_rule}
                 SELECT a.started_at, a.ended_at,
                        COALESCE(g.id, a.process_name), COALESCE(g.display_name, a.process_name),
                        a.process_name, COALESCE(c.id, 'other')
                 {from}
                  WHERE a.device_id = ?1
                    AND date(a.ended_at, 'localtime') >= ?2
                    AND date(a.started_at, 'localtime') <= ?3
                    AND a.excluded = 0
                    AND c.id IS NOT 'hidden' AND c.id IS NOT 'private'
                  ORDER BY julianday(a.started_at)",
                host_rule = matching_rule_host_sql(
                    "SELECT DISTINCT url_host FROM activities WHERE url_host <> ''"
                ),
                from = from_stats_category_sql("activities"),
            );
            let mut stmt = conn.prepare(&sql).db()?;
            let records = stmt
                .query_map(rusqlite::params![device, from_day, to_day], |row| {
                    Ok(AppSegment {
                        started_at: row.get(0)?,
                        ended_at: row.get(1)?,
                        app_id: row.get(2)?,
                        app_name: row.get(3)?,
                        app_process: row.get(4)?,
                        category_id: row.get(5)?,
                    })
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(records)
        })
        .await?;
    Ok(records)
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
    use chrono::{Duration, TimeZone, Timelike};

    use super::*;
    use crate::repo::test_util::{fresh_test_pool, TEST_SELF_ID};

    /// 测试里的「这一天」。
    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()
    }

    /// 离「这一天」`offset` 天的日期。
    fn day_off(offset: i64) -> NaiveDate {
        day() + Duration::days(offset)
    }

    /// 本机时区下 `date` 的 h 点 m 分 s 秒。带纳秒，和真实的 `Local::now()` 一样。
    fn at_on(date: NaiveDate, h: u32, m: u32, s: u32) -> DateTime<Local> {
        Local
            .from_local_datetime(&date.and_hms_nano_opt(h, m, s, 123_456_789).unwrap())
            .single()
            .unwrap()
    }

    fn at(h: u32, m: u32) -> DateTime<Local> {
        at_on(day(), h, m, 0)
    }

    /// activities 表里的一行。时间字段照真实的写法：`started_at` 和 `ended_at` 是带本机
    /// 时区偏移的 RFC 3339，`local_date` 和 `local_hour` 取拍摄时的日期和钟点。
    struct Row {
        device: String,
        local_date: String,
        local_hour: u32,
        started: String,
        ended: String,
        process: String,
        title: Option<String>,
        path: Option<String>,
        excluded: bool,
        host: Option<String>,
    }

    /// `process` 在 `t` 拍的一张截图，本机的，没被忽略，没有网站。路径写成
    /// `/shots/<进程>-<时分>.jpg`，断言时一眼看出是哪张。
    fn row_at(process: &str, t: DateTime<Local>) -> Row {
        Row {
            device: TEST_SELF_ID.into(),
            local_date: t.date_naive().to_string(),
            local_hour: t.hour(),
            started: t.to_rfc3339(),
            ended: (t + Duration::seconds(30)).to_rfc3339(),
            process: process.into(),
            title: Some(format!("{process} window")),
            path: Some(path(process, t.hour(), t.minute())),
            excluded: false,
            host: None,
        }
    }

    /// `process` 在 `day()` 的 h 点 m 分拍的一张截图。
    fn row(process: &str, h: u32, m: u32) -> Row {
        row_at(process, at(h, m))
    }

    /// `process` 在 `t` 这一刻拍的，但拍的时候电脑在比本机快 `ahead` 小时的时区。库里的
    /// 时刻、日期、钟点都按那个时区写；路径按本机的钟点起名。
    fn row_away(process: &str, t: DateTime<Local>, ahead: i32) -> Row {
        let offset = FixedOffset::east_opt(t.offset().local_minus_utc() + ahead * 3600).unwrap();
        let away = t.with_timezone(&offset);
        Row {
            local_date: away.date_naive().to_string(),
            local_hour: away.hour(),
            started: away.to_rfc3339(),
            ended: (away + Duration::seconds(30)).to_rfc3339(),
            ..row_at(process, t)
        }
    }

    /// 浏览器在 `day()` 的 9 点 m 分拍的一张截图，开着 `host`。
    fn page(browser: &str, m: u32, host: &str) -> Row {
        Row {
            host: Some(host.into()),
            ..row(browser, 9, m)
        }
    }

    fn path(process: &str, h: u32, m: u32) -> String {
        format!("/shots/{process}-{h:02}{m:02}.jpg")
    }

    /// 写进 activities。别的设备的行照同步拉下来的样子标成 `remote`。
    async fn insert(pool: &DbPool, r: Row) {
        pool.0
            .call(move |conn| {
                let origin = if r.device == TEST_SELF_ID {
                    "local"
                } else {
                    "remote"
                };
                conn.execute(
                    "INSERT INTO activities(
                        started_at, ended_at, duration_secs, local_date, local_hour,
                        process_name, window_title, category_id, screenshot_path,
                        device_id, updated_at, origin, excluded, url_host
                     ) VALUES(?1, ?2, 30, ?3, ?4, ?5, ?6, 'other', ?7, ?8, ?2, ?9, ?10, ?11)",
                    rusqlite::params![
                        r.started,
                        r.ended,
                        r.local_date,
                        r.local_hour,
                        r.process,
                        r.title,
                        r.path,
                        r.device,
                        origin,
                        r.excluded,
                        r.host,
                    ],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// 建一个应用组：`members` 这些进程都算进 `id` 这个组，组的分类是 `category`。
    async fn group(
        pool: &DbPool,
        id: &str,
        display: &str,
        category: Option<&str>,
        members: &[&str],
    ) {
        let (id, display) = (id.to_string(), display.to_string());
        let category = category.map(str::to_string);
        let members = strings(members);
        pool.0
            .call(move |conn| {
                let now = "2026-11-25T00:00:00Z";
                conn.execute(
                    "INSERT INTO app_groups(id, display_name, category_id, updated_at, deleted_at)
                     VALUES(?1, ?2, ?3, ?4, NULL)",
                    rusqlite::params![id, display, category, now],
                )
                .db()?;
                for m in members {
                    conn.execute(
                        "INSERT INTO app_group_members(process_name, group_id, updated_at, deleted_at)
                         VALUES(?1, ?2, ?3, NULL)",
                        rusqlite::params![m, id, now],
                    )
                    .db()?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// 只有一个进程、名字和进程名一样的应用组。
    async fn solo(pool: &DbPool, process: &str, category: &str) {
        group(pool, process, process, Some(category), &[process]).await;
    }

    async fn exec(pool: &DbPool, sql: &'static str) {
        pool.0
            .call(move |conn| {
                conn.execute(sql, []).db()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn rule(pool: &DbPool, host: &str, category: &str) {
        crate::repo::classification::site_rules::set(pool, host, category)
            .await
            .unwrap();
    }

    /// 本机满足 `filter` 的截图。
    async fn list(pool: &DbPool, filter: &HistoryFilter) -> Vec<Screenshot> {
        screenshots(pool, TEST_SELF_ID, filter).await.unwrap()
    }

    /// 本机所有的截图。
    async fn list_all(pool: &DbPool) -> Vec<Screenshot> {
        list(pool, &HistoryFilter::default()).await
    }

    fn on_days(from: NaiveDate, to: NaiveDate) -> HistoryFilter {
        HistoryFilter {
            days: Some(DayRange { from, to }),
            ..Default::default()
        }
    }

    /// 时段写成（时, 分）。
    fn hour_range(from: (u32, u32), to: (u32, u32)) -> HourRange {
        let time = |(h, m)| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        HourRange {
            from: time(from),
            to: time(to),
        }
    }

    fn in_hours(from: (u32, u32), to: (u32, u32)) -> HistoryFilter {
        HistoryFilter {
            hours: Some(hour_range(from, to)),
            ..Default::default()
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

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn paths(shots: &[Screenshot]) -> Vec<String> {
        shots.iter().map(|s| s.screenshot_path.clone()).collect()
    }

    /// 每张截图的（路径, 某个字段）。
    fn pick(shots: &[Screenshot], field: impl Fn(&Screenshot) -> &str) -> Vec<(String, String)> {
        shots
            .iter()
            .map(|s| (s.screenshot_path.clone(), field(s).to_string()))
            .collect()
    }

    // 一个平的列表，从早到晚。插入顺序打乱，结果仍按拍摄时间排。
    #[tokio::test]
    async fn screenshots_are_listed_oldest_first() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("Code", 14, 0)).await;
        insert(&pool, row("Slack", 9, 20)).await;
        insert(&pool, row("Code", 9, 5)).await;
        insert(&pool, row("Code", 10, 30)).await;

        assert_eq!(
            paths(&list_all(&pool).await),
            vec![
                path("Code", 9, 5),
                path("Slack", 9, 20),
                path("Code", 10, 30),
                path("Code", 14, 0),
            ]
        );
    }

    // 按时刻排，不按库里的字符串排：09:05 那张是在快 3 小时的时区拍的，库里写成 12:05，
    // 仍排在 10:00 那张前面。
    #[tokio::test]
    async fn screenshots_sort_by_time_across_time_zones() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("Slack", 10, 0)).await;
        insert(&pool, row_away("Code", at(9, 5), 3)).await;

        assert_eq!(
            paths(&list_all(&pool).await),
            vec![path("Code", 9, 5), path("Slack", 10, 0)]
        );
    }

    // 一张截图带出的每个字段：时刻原样给库里的字符串（带纳秒和时区偏移）；应用名、分类来自
    // 应用组；进程是这一行自己的；标题是窗口标题。
    #[tokio::test]
    async fn screenshots_carry_the_app_title_and_time() {
        let pool = fresh_test_pool().await;
        group(
            &pool,
            "Visual Studio Code",
            "VS Code",
            Some("code"),
            &["Code"],
        )
        .await;
        insert(&pool, row("Code", 9, 5)).await;

        assert_eq!(
            list_all(&pool).await,
            vec![Screenshot {
                screenshot_path: path("Code", 9, 5),
                captured_at: at(9, 5).to_rfc3339(),
                window_title: "Code window".into(),
                app_id: "Visual Studio Code".into(),
                app_name: "VS Code".into(),
                app_process: "Code".into(),
                category_id: "code".into(),
            }]
        );
    }

    // 没进应用组的进程：应用 id 和名字都是进程名，分类是 other。
    #[tokio::test]
    async fn screenshots_name_an_app_without_a_group_by_its_process() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("mystery", 9, 5)).await;

        let shots = list_all(&pool).await;

        assert_eq!(shots.len(), 1);
        assert_eq!(shots[0].app_id, "mystery");
        assert_eq!(shots[0].app_name, "mystery");
        assert_eq!(shots[0].app_process, "mystery");
        assert_eq!(shots[0].category_id, "other");
    }

    // 分类链断了的都算 other：组被删了（这时应用 id 退回进程名）、组还没分类、组的分类被删了。
    #[tokio::test]
    async fn screenshots_count_a_broken_category_chain_as_other() {
        let pool = fresh_test_pool().await;
        group(&pool, "gone-group", "Gone", Some("code"), &["Gone"]).await;
        exec(
            &pool,
            "UPDATE app_groups SET deleted_at = '2026-11-25T00:00:00Z' WHERE id = 'gone-group'",
        )
        .await;
        group(&pool, "New", "New", None, &["New"]).await;
        solo(&pool, "Orphan", "design").await;
        exec(
            &pool,
            "UPDATE categories SET deleted_at = '2026-11-25T00:00:00Z' WHERE id = 'design'",
        )
        .await;
        insert(&pool, row("Gone", 9, 0)).await;
        insert(&pool, row("New", 9, 5)).await;
        insert(&pool, row("Orphan", 9, 10)).await;

        let shots = list_all(&pool).await;

        assert_eq!(
            pick(&shots, |s| &s.category_id),
            vec![
                (path("Gone", 9, 0), "other".to_string()),
                (path("New", 9, 5), "other".to_string()),
                (path("Orphan", 9, 10), "other".to_string()),
            ]
        );
        assert_eq!(
            pick(&shots, |s| &s.app_id),
            vec![
                (path("Gone", 9, 0), "Gone".to_string()),
                (path("New", 9, 5), "New".to_string()),
                (path("Orphan", 9, 10), "Orphan".to_string()),
            ]
        );
    }

    // 窗口标题在库里可以是 NULL：给空串，不能让整次查询报错。
    #[tokio::test]
    async fn screenshots_use_an_empty_title_when_there_is_none() {
        let pool = fresh_test_pool().await;
        insert(
            &pool,
            Row {
                title: None,
                ..row("Code", 9, 5)
            },
        )
        .await;

        assert_eq!(
            pick(&list_all(&pool).await, |s| &s.window_title),
            vec![(path("Code", 9, 5), String::new())]
        );
    }

    // 没有截图的行不出现：截图关了、隐私规则跳过、清理以后、别的设备同步来的。
    #[tokio::test]
    async fn screenshots_skip_rows_without_a_picture() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("Code", 9, 0)).await;
        insert(
            &pool,
            Row {
                path: None,
                ..row("Code", 9, 5)
            },
        )
        .await;

        assert_eq!(paths(&list_all(&pool).await), vec![path("Code", 9, 0)]);
    }

    // 时间写坏的一行跳过，别的照样列出来，不能让整次查询报错。
    #[tokio::test]
    async fn screenshots_skip_rows_with_a_broken_time() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("Code", 9, 0)).await;
        insert(
            &pool,
            Row {
                started: "not a time".into(),
                ..row("Slack", 9, 5)
            },
        )
        .await;

        assert_eq!(paths(&list_all(&pool).await), vec![path("Code", 9, 0)]);
    }

    // 只要传进来的那台设备。截图文件只在拍它的那台电脑上，别的设备的截图打不开。
    #[tokio::test]
    async fn screenshots_come_from_the_given_device_only() {
        let pool = fresh_test_pool().await;
        insert(&pool, row("Code", 9, 5)).await;
        insert(
            &pool,
            Row {
                device: "device-win".into(),
                ..row("Code.exe", 9, 6)
            },
        )
        .await;

        let theirs = screenshots(&pool, "device-win", &HistoryFilter::default())
            .await
            .unwrap();

        assert_eq!(paths(&list_all(&pool).await), vec![path("Code", 9, 5)]);
        assert_eq!(paths(&theirs), vec![path("Code.exe", 9, 6)]);
    }

    // 口径和统计页一样：
    // - 被忽略的窗口照常截图，但不显示；
    // - 「不计入统计」的应用不显示；
    // - 网站规则把一个网站归到「不计入统计」，这个网站的截图不显示；
    // - 浏览器本身「不计入统计」时，就算网站规则把网站归到别的分类，也不显示。
    #[tokio::test]
    async fn screenshots_leave_out_ignored_windows_and_hidden_apps() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Steam", "hidden").await;
        solo(&pool, "Chrome", "browse").await;
        solo(&pool, "Edge", "hidden").await;
        rule(&pool, "secret.example", "hidden").await;
        rule(&pool, "bilibili.com", "video").await;
        insert(&pool, row("Code", 9, 0)).await;
        insert(
            &pool,
            Row {
                excluded: true,
                ..row("Code", 9, 5)
            },
        )
        .await;
        insert(&pool, row("Steam", 9, 10)).await;
        insert(&pool, page("Chrome", 15, "secret.example")).await;
        insert(&pool, page("Chrome", 20, "github.com")).await;
        insert(&pool, page("Edge", 25, "bilibili.com")).await;

        assert_eq!(
            paths(&list_all(&pool).await),
            vec![path("Code", 9, 0), path("Chrome", 9, 20)]
        );
    }

    // 私密应用本来不记录，旧记录也会删掉；万一库里还有，截图也不显示。网站规则归到隐私的
    // 网站一样。
    #[tokio::test]
    async fn screenshots_leave_out_private_apps_and_websites() {
        let pool = fresh_test_pool().await;
        solo(&pool, "1Password", "private").await;
        solo(&pool, "Chrome", "browse").await;
        rule(&pool, "bank.example", "private").await;
        insert(&pool, row("Code", 9, 0)).await;
        insert(&pool, row("1Password", 9, 5)).await;
        insert(&pool, page("Chrome", 10, "bank.example")).await;

        assert_eq!(paths(&list_all(&pool).await), vec![path("Code", 9, 0)]);
    }

    // 浏览器的截图按网站规则归分类，子域名跟着母域名；没有规则的网站和没读到网站的，用浏览器
    // 自己的分类。
    #[tokio::test]
    async fn screenshots_take_the_category_of_website_rules() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Chrome", "browse").await;
        rule(&pool, "bilibili.com", "video").await;
        insert(&pool, page("Chrome", 0, "bilibili.com")).await;
        insert(&pool, page("Chrome", 5, "live.bilibili.com")).await;
        insert(&pool, page("Chrome", 10, "github.com")).await;
        insert(&pool, row("Chrome", 9, 15)).await;

        assert_eq!(
            pick(&list_all(&pool).await, |s| &s.category_id),
            vec![
                (path("Chrome", 9, 0), "video".to_string()),
                (path("Chrome", 9, 5), "video".to_string()),
                (path("Chrome", 9, 10), "browse".to_string()),
                (path("Chrome", 9, 15), "browse".to_string()),
            ]
        );
    }

    // 选日期：两头都算；只选一天时从和到相等；不选就是所有日期；从比到晚时一张也没有。
    #[tokio::test]
    async fn screenshots_filter_by_days() {
        let pool = fresh_test_pool().await;
        for (process, offset) in [("A", -2), ("B", -1), ("C", 0), ("D", 1)] {
            insert(&pool, row_at(process, at_on(day_off(offset), 9, 0, 0))).await;
        }

        let two = list(&pool, &on_days(day_off(-1), day())).await;
        let one = list(&pool, &on_days(day(), day())).await;
        let reversed = list(&pool, &on_days(day(), day_off(-1))).await;

        assert_eq!(paths(&two), vec![path("B", 9, 0), path("C", 9, 0)]);
        assert_eq!(paths(&one), vec![path("C", 9, 0)]);
        assert_eq!(paths(&reversed), Vec::<String>::new());
        assert_eq!(list_all(&pool).await.len(), 4);
    }

    // 统计页会把前一天跨过午夜的一行算进今天，截图不跟：截图在这一行开始时拍，属于前一天。
    // 这一天的头一分钟和最后一秒都算这一天。
    #[tokio::test]
    async fn screenshots_leave_out_the_night_before() {
        let pool = fresh_test_pool().await;
        let night = at_on(day_off(-1), 23, 50, 0);
        insert(
            &pool,
            Row {
                ended: (night + Duration::minutes(20)).to_rfc3339(),
                ..row_at("Code", night)
            },
        )
        .await;
        insert(&pool, row("Code", 0, 0)).await;
        insert(&pool, row_at("Code", at_on(day(), 23, 59, 59))).await;

        assert_eq!(
            paths(&list(&pool, &on_days(day(), day())).await),
            vec![path("Code", 0, 0), path("Code", 23, 59)]
        );
    }

    // 哪一天、几点都按这台电脑现在的时区算，和页面上显示的时刻一致。三张都是在比本机快 3
    // 小时的时区拍的：
    // - 本机 09:05 那张，库里存成 12:05，按 9 点筛得到，按 12 点筛不到；
    // - 本机这一天 22:30 那张，库里的日期是第二天，仍算这一天；
    // - 本机前一天 22:30 那张，库里的日期是这一天，不算。
    #[tokio::test]
    async fn screenshots_follow_the_time_zone_of_this_computer() {
        let pool = fresh_test_pool().await;
        insert(&pool, row_away("Code", at(9, 5), 3)).await;
        insert(&pool, row_away("Code", at(22, 30), 3)).await;
        let night_before = at_on(day_off(-1), 22, 30, 0);
        insert(&pool, row_away("Slack", night_before, 3)).await;

        let today = list(&pool, &on_days(day(), day())).await;
        let nine = list(&pool, &in_hours((9, 0), (10, 0))).await;
        let noon = list(&pool, &in_hours((12, 0), (13, 0))).await;

        assert_eq!(
            paths(&today),
            vec![path("Code", 9, 5), path("Code", 22, 30)]
        );
        assert_eq!(paths(&nine), vec![path("Code", 9, 5)]);
        assert_eq!(paths(&noon), Vec::<String>::new());
    }

    // 哪一天只看拍摄时刻，不看库里的 `local_date`：它早两天、晚两天都照样找到。
    #[tokio::test]
    async fn screenshots_ignore_the_stored_date() {
        let pool = fresh_test_pool().await;
        for (process, offset) in [("Before", -2), ("After", 2)] {
            insert(
                &pool,
                Row {
                    local_date: day_off(offset).to_string(),
                    ..row(process, 9, 0)
                },
            )
            .await;
        }

        assert_eq!(list(&pool, &on_days(day(), day())).await.len(), 2);
    }

    // 时段不含结束的那一刻。09:10 到 09:20 要 09:10 和 09:19:30，不要 09:05 和 09:20；
    // 可以跨整点；从不早于到时一张也没有。
    #[tokio::test]
    async fn screenshots_filter_by_hours() {
        let pool = fresh_test_pool().await;
        for (h, m) in [(9, 5), (9, 10), (9, 20), (10, 0), (10, 10)] {
            insert(&pool, row("Code", h, m)).await;
        }
        insert(&pool, row_at("Slack", at_on(day(), 9, 19, 30))).await;

        let inside = list(&pool, &in_hours((9, 10), (9, 20))).await;
        let across = list(&pool, &in_hours((9, 15), (10, 5))).await;
        let empty = list(&pool, &in_hours((9, 10), (9, 10))).await;
        let reversed = list(&pool, &in_hours((10, 5), (9, 15))).await;

        assert_eq!(
            paths(&inside),
            vec![path("Code", 9, 10), path("Slack", 9, 19)]
        );
        assert_eq!(
            paths(&across),
            vec![
                path("Slack", 9, 19),
                path("Code", 9, 20),
                path("Code", 10, 0)
            ]
        );
        assert_eq!(paths(&empty), Vec::<String>::new());
        assert_eq!(paths(&reversed), Vec::<String>::new());
    }

    // 到 00:00 是到这一天结束：18:00 到 00:00 要 18:00 和 23:59:59，不要 17:59，也不要这一天
    // 开头的 00:00；00:00 到 00:00 是全天。
    #[tokio::test]
    async fn screenshots_treat_an_end_of_midnight_as_the_end_of_the_day() {
        let pool = fresh_test_pool().await;
        for (h, m) in [(0, 0), (17, 59), (18, 0)] {
            insert(&pool, row("Code", h, m)).await;
        }
        insert(&pool, row_at("Code", at_on(day(), 23, 59, 59))).await;

        let evening = list(&pool, &in_hours((18, 0), (0, 0))).await;
        let whole_day = list(&pool, &in_hours((0, 0), (0, 0))).await;

        assert_eq!(
            paths(&evening),
            vec![path("Code", 18, 0), path("Code", 23, 59)]
        );
        assert_eq!(whole_day.len(), 4);
    }

    // 选了几天时，每一天都只要这个时段，不是从第一天的几点连到最后一天的几点。
    #[tokio::test]
    async fn screenshots_use_the_same_hours_on_every_day() {
        let pool = fresh_test_pool().await;
        for (process, offset) in [("A", -1), ("B", 0)] {
            for h in [8, 9, 20] {
                insert(&pool, row_at(process, at_on(day_off(offset), h, 0, 0))).await;
            }
        }

        let filter = HistoryFilter {
            hours: Some(hour_range((9, 0), (10, 0))),
            ..on_days(day_off(-1), day())
        };

        assert_eq!(
            paths(&list(&pool, &filter).await),
            vec![path("A", 9, 0), path("B", 9, 0)]
        );
    }

    // 应用按组 id 筛。合并成一个组的几个进程都算，各自带着自己的进程；进了组的进程，用进程名
    // 筛不到；没进组的进程用进程名当 id。
    #[tokio::test]
    async fn screenshots_filter_by_apps() {
        let pool = fresh_test_pool().await;
        group(
            &pool,
            "Visual Studio Code",
            "Visual Studio Code",
            Some("code"),
            &["Code", "Code - Insiders"],
        )
        .await;
        insert(&pool, row("Code", 9, 0)).await;
        insert(&pool, row("Code - Insiders", 9, 5)).await;
        insert(&pool, row("mystery", 9, 10)).await;
        insert(&pool, row("Slack", 9, 15)).await;

        let vscode = list(&pool, &of_apps(&["Visual Studio Code"])).await;
        let two = list(&pool, &of_apps(&["Visual Studio Code", "mystery"])).await;
        let by_process = list(&pool, &of_apps(&["Code"])).await;

        assert_eq!(
            pick(&vscode, |s| &s.app_process),
            vec![
                (path("Code", 9, 0), "Code".to_string()),
                (path("Code - Insiders", 9, 5), "Code - Insiders".to_string()),
            ]
        );
        assert_eq!(
            paths(&two),
            vec![
                path("Code", 9, 0),
                path("Code - Insiders", 9, 5),
                path("mystery", 9, 10)
            ]
        );
        assert_eq!(paths(&by_process), Vec::<String>::new());
    }

    // 分类按网站规则算过以后的分类筛，不按浏览器自己的分类；没有分类的按 other 筛得到。
    #[tokio::test]
    async fn screenshots_filter_by_categories_after_website_rules() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Chrome", "browse").await;
        rule(&pool, "bilibili.com", "video").await;
        insert(&pool, page("Chrome", 0, "bilibili.com")).await;
        insert(&pool, page("Chrome", 5, "github.com")).await;
        insert(&pool, row("mystery", 9, 10)).await;

        let video = list(&pool, &of_categories(&["video"])).await;
        let browse = list(&pool, &of_categories(&["browse"])).await;
        let other = list(&pool, &of_categories(&["other"])).await;
        let both = list(&pool, &of_categories(&["video", "browse"])).await;

        assert_eq!(paths(&video), vec![path("Chrome", 9, 0)]);
        assert_eq!(paths(&browse), vec![path("Chrome", 9, 5)]);
        assert_eq!(paths(&other), vec![path("mystery", 9, 10)]);
        assert_eq!(
            paths(&both),
            vec![path("Chrome", 9, 0), path("Chrome", 9, 5)]
        );
    }

    // 四个条件要同时满足。除了 09:00 那张，每张都只差一个条件：分类、应用、时段、日期。
    #[tokio::test]
    async fn screenshots_need_every_filter_to_match() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Chrome", "browse").await;
        solo(&pool, "mpv", "video").await;
        rule(&pool, "bilibili.com", "video").await;
        insert(&pool, page("Chrome", 0, "bilibili.com")).await;
        insert(&pool, page("Chrome", 5, "github.com")).await;
        insert(&pool, row("mpv", 9, 10)).await;
        insert(&pool, page("Chrome", 30, "bilibili.com")).await;
        insert(
            &pool,
            Row {
                host: Some("bilibili.com".into()),
                ..row_at("Chrome", at_on(day_off(-1), 9, 15, 0))
            },
        )
        .await;

        let filter = HistoryFilter {
            days: Some(DayRange {
                from: day(),
                to: day(),
            }),
            hours: Some(hour_range((9, 0), (9, 30))),
            apps: strings(&["Chrome"]),
            categories: strings(&["video"]),
        };

        assert_eq!(
            paths(&list(&pool, &filter).await),
            vec![path("Chrome", 9, 0)]
        );
    }

    // 页面发来的条件：日期是 YYYY-MM-DD，钟点是 HH:MM，没选的是 null。
    #[test]
    fn history_filter_reads_what_the_page_sends() {
        let nothing: HistoryFilter =
            serde_json::from_str(r#"{"days":null,"hours":null,"apps":[],"categories":[]}"#)
                .unwrap();
        let everything: HistoryFilter = serde_json::from_str(
            r#"{
                "days": { "from": "2026-11-24", "to": "2026-11-25" },
                "hours": { "from": "18:00", "to": "00:00" },
                "apps": ["Chrome"],
                "categories": ["video"]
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
            }
        );
    }

    // 发给页面的字段名。
    #[test]
    fn screenshot_writes_what_the_page_reads() {
        let shot = Screenshot {
            screenshot_path: "/shots/a.jpg".into(),
            captured_at: "2026-11-25T09:05:00+09:00".into(),
            window_title: "GitHub".into(),
            app_id: "Chrome".into(),
            app_name: "Google Chrome".into(),
            app_process: "chrome.exe".into(),
            category_id: "browse".into(),
        };

        assert_eq!(
            serde_json::to_value(&shot).unwrap(),
            serde_json::json!({
                "screenshotPath": "/shots/a.jpg",
                "capturedAt": "2026-11-25T09:05:00+09:00",
                "windowTitle": "GitHub",
                "appId": "Chrome",
                "appName": "Google Chrome",
                "appProcess": "chrome.exe",
                "categoryId": "browse"
            })
        );
    }

    // ---- 关键词搜索用的筛选 ----

    /// `processes` 里符合 `filter` 的进程。
    async fn matching(pool: &DbPool, processes: &[&str], filter: &HistoryFilter) -> Vec<String> {
        matching_processes(pool, strings(processes), filter)
            .await
            .unwrap()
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
        rule(&pool, "bilibili.com", "video").await;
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
        let contains = |date, h, m| both.contains_time(at_on(date, h, m, 0).fixed_offset());

        assert!(contains(day(), 9, 0));
        assert!(contains(day_off(1), 9, 59));
        assert!(!contains(day(), 10, 0));
        assert!(!contains(day(), 8, 59));
        assert!(!contains(day_off(-1), 9, 30));
        assert!(!contains(day_off(2), 9, 30));
        assert!(HistoryFilter::default().contains_time(at(3, 0).fixed_offset()));
    }

    // 按本机当前时区算：在快 3 小时的时区记的本机 22:30，写成第二天 01:30，仍算这一天的 22 点。
    #[test]
    fn history_filter_reads_times_in_the_time_zone_of_this_computer() {
        let time = at(22, 30);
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

    // ---- 颜色条 ----

    /// `process` 从 `start` 用到 `end` 的一条记录，没有截图：颜色条不看有没有截图。
    fn used(process: &str, start: DateTime<Local>, end: DateTime<Local>) -> Row {
        Row {
            ended: end.to_rfc3339(),
            path: None,
            ..row_at(process, start)
        }
    }

    /// 浏览器在 `day()` 从 9 点 `from` 分用到 9 点 `to` 分，开着 `host`。
    fn browsed(browser: &str, from: u32, to: u32, host: &str) -> Row {
        Row {
            host: Some(host.into()),
            ..used(browser, at(9, from), at(9, to))
        }
    }

    /// 本机从 `from` 到 `to` 这几天的颜色条。
    async fn bar(pool: &DbPool, from: NaiveDate, to: NaiveDate) -> Vec<AppSegment> {
        app_segments(pool, TEST_SELF_ID, DayRange { from, to })
            .await
            .unwrap()
    }

    /// 每一段写成「应用 开始-结束」，日期是月-日，断言时一眼看出是哪段。
    fn spans(segments: &[AppSegment]) -> Vec<String> {
        let show = |time: &str| {
            DateTime::parse_from_rfc3339(time)
                .unwrap()
                .format("%m-%d %H:%M")
                .to_string()
        };
        segments
            .iter()
            .map(|s| {
                let (from, to) = (show(&s.started_at), show(&s.ended_at));
                format!("{} {from} ~ {to}", s.app_id)
            })
            .collect()
    }

    // 同一个应用接连的几条记录（换了窗口，或者是同一组的另一个进程）合成一段：从第一条开始，
    // 到最后一条结束，进程用第一条的。
    #[tokio::test]
    async fn segments_join_neighbors_of_the_same_app() {
        let pool = fresh_test_pool().await;
        group(
            &pool,
            "Visual Studio Code",
            "VS Code",
            Some("code"),
            &["Code", "Code Helper"],
        )
        .await;
        insert(&pool, used("Code", at(9, 0), at(9, 10))).await;
        insert(&pool, used("Code", at(9, 10), at(9, 20))).await;
        insert(&pool, used("Code Helper", at(9, 20), at(9, 30))).await;

        assert_eq!(
            bar(&pool, day(), day()).await,
            vec![AppSegment {
                started_at: at(9, 0).to_rfc3339(),
                ended_at: at(9, 30).to_rfc3339(),
                app_id: "Visual Studio Code".into(),
                app_name: "VS Code".into(),
                app_process: "Code".into(),
                category_id: "code".into(),
            }]
        );
    }

    // 换了应用就是新的一段，两个应用的分类相同也一样（Code 和 Slack 都没有分类）。同一个浏览器里
    // 换到别的分类的网站，也是新的一段，因为颜色不同。
    #[tokio::test]
    async fn segments_split_when_the_app_or_the_category_changes() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Chrome", "browse").await;
        rule(&pool, "bilibili.com", "video").await;
        insert(&pool, used("Code", at(8, 50), at(9, 0))).await;
        insert(&pool, browsed("Chrome", 0, 10, "github.com")).await;
        insert(&pool, browsed("Chrome", 10, 20, "bilibili.com")).await;
        insert(&pool, browsed("Chrome", 20, 30, "live.bilibili.com")).await;
        insert(&pool, used("Code", at(9, 30), at(9, 40))).await;
        insert(&pool, used("Slack", at(9, 40), at(9, 50))).await;

        let segments = bar(&pool, day(), day()).await;

        assert_eq!(
            spans(&segments),
            vec![
                "Code 11-25 08:50 ~ 11-25 09:00",
                "Chrome 11-25 09:00 ~ 11-25 09:10",
                "Chrome 11-25 09:10 ~ 11-25 09:30",
                "Code 11-25 09:30 ~ 11-25 09:40",
                "Slack 11-25 09:40 ~ 11-25 09:50",
            ]
        );
        let categories: Vec<_> = segments.iter().map(|s| s.category_id.as_str()).collect();
        assert_eq!(
            categories,
            vec!["other", "browse", "video", "other", "other"]
        );
    }

    // 中间断开的不合并，哪怕只差一秒：断开的时候人不在，或者用的是不显示的应用。
    #[tokio::test]
    async fn segments_keep_the_gaps() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Steam", "hidden").await;
        insert(&pool, used("Code", at(9, 0), at(9, 10))).await;
        insert(&pool, used("Code", at_on(day(), 9, 10, 1), at(9, 20))).await;
        insert(&pool, used("Steam", at(9, 20), at(9, 30))).await;
        insert(&pool, used("Code", at(9, 30), at(9, 40))).await;

        assert_eq!(
            spans(&bar(&pool, day(), day()).await),
            vec![
                "Code 11-25 09:00 ~ 11-25 09:10",
                "Code 11-25 09:10 ~ 11-25 09:20",
                "Code 11-25 09:30 ~ 11-25 09:40",
            ]
        );
    }

    // 跨午夜的一条记录按午夜切开，两天各得一段，不再合回去。只要其中一天时，只有那天的一段。
    #[tokio::test]
    async fn segments_are_cut_at_midnight() {
        let pool = fresh_test_pool().await;
        let night = at_on(day_off(-1), 23, 30, 0);
        insert(&pool, used("Code", night, at(0, 40))).await;
        insert(&pool, used("Code", at(0, 40), at(1, 0))).await;

        let before = "Code 11-24 23:30 ~ 11-25 00:00";
        let after = "Code 11-25 00:00 ~ 11-25 01:00";
        assert_eq!(
            spans(&bar(&pool, day_off(-1), day()).await),
            vec![before, after]
        );
        assert_eq!(
            spans(&bar(&pool, day_off(-1), day_off(-1)).await),
            vec![before]
        );
        assert_eq!(spans(&bar(&pool, day(), day()).await), vec![after]);
    }

    // 日期范围两头都算；从比到晚时一段也没有。
    #[tokio::test]
    async fn segments_cover_the_selected_days() {
        let pool = fresh_test_pool().await;
        for (process, offset) in [("A", -2), ("B", -1), ("C", 0), ("D", 1)] {
            let start = at_on(day_off(offset), 9, 0, 0);
            insert(&pool, used(process, start, start + Duration::minutes(10))).await;
        }

        assert_eq!(
            spans(&bar(&pool, day_off(-1), day()).await),
            vec!["B 11-24 09:00 ~ 11-24 09:10", "C 11-25 09:00 ~ 11-25 09:10"]
        );
        assert_eq!(bar(&pool, day(), day_off(-1)).await, vec![]);
    }

    // 哪一天、午夜在哪、给出的时间，都按本机当前时区。这条记录是在比本机快 3 小时的时区记的：
    // 本机 22:30 到第二天 00:30，库里写成第二天的 01:30 到 03:30，仍在本机的午夜切开。
    #[tokio::test]
    async fn segments_follow_the_time_zone_of_this_computer() {
        let pool = fresh_test_pool().await;
        let start = at(22, 30);
        let offset = FixedOffset::east_opt(start.offset().local_minus_utc() + 3 * 3600).unwrap();
        let end = (start + Duration::hours(2)).with_timezone(&offset);
        insert(
            &pool,
            Row {
                ended: end.to_rfc3339(),
                ..row_away("Code", start, 3)
            },
        )
        .await;

        let today = bar(&pool, day(), day()).await;

        assert_eq!(spans(&today), vec!["Code 11-25 22:30 ~ 11-26 00:00"]);
        assert_eq!(today[0].started_at, start.to_rfc3339());
        assert_eq!(
            spans(&bar(&pool, day_off(1), day_off(1)).await),
            vec!["Code 11-26 00:00 ~ 11-26 00:30"]
        );
    }

    // 按时刻排，不按写进库的顺序，也不按库里的字符串：09:00 那条是在快 3 小时的时区记的，库里
    // 写成 12:00，仍排在 10:00 那条前面。
    #[tokio::test]
    async fn segments_are_listed_oldest_first() {
        let pool = fresh_test_pool().await;
        insert(&pool, used("Late", at(14, 0), at(14, 10))).await;
        insert(&pool, used("Middle", at(10, 0), at(10, 10))).await;
        insert(&pool, row_away("Early", at(9, 0), 3)).await;

        let apps: Vec<_> = bar(&pool, day(), day())
            .await
            .into_iter()
            .map(|s| s.app_id)
            .collect();
        assert_eq!(apps, vec!["Early", "Middle", "Late"]);
    }

    // 和截图列表用同样的规则：不要忽略的窗口、「不计入统计」和「隐私」的应用和网站，也不要别的
    // 设备的记录。
    #[tokio::test]
    async fn segments_leave_out_what_the_screenshots_leave_out() {
        let pool = fresh_test_pool().await;
        solo(&pool, "Steam", "hidden").await;
        solo(&pool, "1Password", "private").await;
        solo(&pool, "Chrome", "browse").await;
        rule(&pool, "secret.example", "hidden").await;
        rule(&pool, "bank.example", "private").await;
        insert(&pool, used("Code", at(8, 0), at(8, 10))).await;
        insert(
            &pool,
            Row {
                excluded: true,
                ..used("Ignored", at(8, 10), at(8, 20))
            },
        )
        .await;
        insert(&pool, used("Steam", at(8, 20), at(8, 30))).await;
        insert(&pool, used("1Password", at(8, 30), at(8, 40))).await;
        insert(&pool, browsed("Chrome", 0, 10, "secret.example")).await;
        insert(&pool, browsed("Chrome", 10, 20, "bank.example")).await;
        insert(
            &pool,
            Row {
                device: "other-device".into(),
                ..used("Remote", at(9, 20), at(9, 30))
            },
        )
        .await;

        assert_eq!(
            spans(&bar(&pool, day(), day()).await),
            vec!["Code 11-25 08:00 ~ 11-25 08:10"]
        );
    }

    // 长度是 0 的记录和时间写坏的记录跳过，别的照样列出来。
    #[tokio::test]
    async fn segments_skip_empty_and_broken_records() {
        let pool = fresh_test_pool().await;
        insert(&pool, used("Empty", at(8, 0), at(8, 0))).await;
        insert(
            &pool,
            Row {
                started: "not a time".into(),
                ..used("BadStart", at(8, 10), at(8, 20))
            },
        )
        .await;
        insert(
            &pool,
            Row {
                ended: "not a time".into(),
                ..used("BadEnd", at(8, 20), at(8, 30))
            },
        )
        .await;
        insert(&pool, used("Code", at(9, 0), at(9, 10))).await;

        assert_eq!(
            spans(&bar(&pool, day(), day()).await),
            vec!["Code 11-25 09:00 ~ 11-25 09:10"]
        );
    }

    // 发给页面的字段名。
    #[test]
    fn segment_writes_what_the_page_reads() {
        let segment = AppSegment {
            started_at: "2026-11-25T09:00:00+09:00".into(),
            ended_at: "2026-11-25T09:30:00+09:00".into(),
            app_id: "Chrome".into(),
            app_name: "Google Chrome".into(),
            app_process: "chrome.exe".into(),
            category_id: "browse".into(),
        };

        assert_eq!(
            serde_json::to_value(&segment).unwrap(),
            serde_json::json!({
                "startedAt": "2026-11-25T09:00:00+09:00",
                "endedAt": "2026-11-25T09:30:00+09:00",
                "appId": "Chrome",
                "appName": "Google Chrome",
                "appProcess": "chrome.exe",
                "categoryId": "browse"
            })
        );
    }
}
