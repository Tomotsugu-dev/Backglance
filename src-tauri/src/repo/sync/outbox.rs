use rand::Rng;
use rusqlite::{params, Connection};

use crate::error::Result;
use crate::storage::{utc_now_rfc3339, DbPool, SqliteResultExt};

/// A row that has failed this many times counts as failed on the Devices page.
/// Push keeps retrying it.
const FAILED_AFTER_ATTEMPTS: i64 = 8;
const RETRY_BASE_SECS: i64 = 5;
const RETRY_MAX_SECS: i64 = 60 * 60;

/// Value written to the outbox `op` column. Push never reads it; a deletion
/// travels as an upsert of a row carrying `deleted_at`.
#[derive(Debug, Clone, Copy)]
pub enum OutboxOp {
    Upsert,
    /// A row to upload again because the encryption settings changed. The
    /// re-upload progress on the Devices page counts only these rows.
    Reupload,
}

impl OutboxOp {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxOp::Upsert => "upsert",
            OutboxOp::Reupload => "reupload",
        }
    }
}

/// Value written to the outbox `entity` column; it decides which cloud file the
/// next push rewrites.
///
/// A new variant also goes into [`Self::ALL`]: [`Self::parse`] only knows the
/// variants listed there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxEntity {
    Activity,
    Category,
    SiteRule,
    Device,
    AppIcon,
    AppGroup,
    AppGroupMember,
    SuperCategory,
    /// One day's screen-memory file of this device. Push drops these rows while
    /// screen-memory sync is off.
    Memory,
}

impl OutboxEntity {
    pub const ALL: [OutboxEntity; 9] = [
        OutboxEntity::Activity,
        OutboxEntity::Category,
        OutboxEntity::SiteRule,
        OutboxEntity::Device,
        OutboxEntity::AppIcon,
        OutboxEntity::AppGroup,
        OutboxEntity::AppGroupMember,
        OutboxEntity::SuperCategory,
        OutboxEntity::Memory,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OutboxEntity::Activity => "activity",
            OutboxEntity::Category => "category",
            OutboxEntity::SiteRule => "site_rule",
            OutboxEntity::Device => "device",
            OutboxEntity::AppIcon => "app_icon",
            OutboxEntity::AppGroup => "app_group",
            OutboxEntity::AppGroupMember => "app_group_member",
            OutboxEntity::SuperCategory => "super_category",
            OutboxEntity::Memory => "memory",
        }
    }

    /// Returns the variant whose [`Self::as_str`] is `s`, or `None` when there
    /// is none.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == s)
    }
}

/// SQL predicate matching `sync_outbox` rows for the same cloud file.
///
/// Bind `?1` to `entity` and `?2` to `payload`. `activity` and `memory` have one cloud file
/// per day. Every other `entity` has one cloud file for the whole table.
const SAME_FILE: &str = "entity = ?1 AND (?1 NOT IN ('activity', 'memory')
    OR CASE WHEN json_valid(payload) THEN json_extract(payload, '$.localDate') END
       = json_extract(?2, '$.localDate'))";

/// Marks the cloud file behind this entity as dirty, so the next push rewrites it.
///
/// Keeps one row per cloud file. Replacing an existing row keeps `attempts` and
/// [`OutboxOp::Reupload`]. It resets `next_retry_at` to now.
///
/// Must run in the same transaction as the business write. If the table write
/// lands and this row does not, the file is never marked dirty, and the change
/// only goes out once some later change to the same file marks it dirty again.
///
/// An activity or memory row's `payload` must carry `localDate`: push uses it to
/// find which day's file to rewrite, and drops the row without it. Push does not
/// read the `payload` of any other entity.
pub fn enqueue(
    conn: &Connection,
    op: OutboxOp,
    entity: OutboxEntity,
    entity_pk: &str,
    payload: &str,
) -> rusqlite::Result<()> {
    let now = utc_now_rfc3339();
    let reupload = OutboxOp::Reupload.as_str();
    // Do not update the old row in place. Push deletes the rows it read by `id` after
    // uploading. A change written during an upload needs a new `id` so push does not delete it.
    conn.execute(
        &format!(
            "INSERT INTO sync_outbox (op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
             SELECT CASE WHEN MAX(op = ?6) THEN ?6 ELSE ?3 END, ?1, ?4, ?2, ?5,
                    COALESCE(MAX(attempts), 0), ?5
             FROM sync_outbox WHERE {SAME_FILE}"
        ),
        params![entity.as_str(), payload, op.as_str(), entity_pk, now, reupload],
    )?;
    conn.execute(
        &format!("DELETE FROM sync_outbox WHERE id <> ?3 AND {SAME_FILE}"),
        params![entity.as_str(), payload, conn.last_insert_rowid()],
    )?;
    Ok(())
}

/// Writes one `entity` row for each day, so the next push uploads this device's file for that
/// day again. `entity` must be one of the two kinds kept by day: activity or screen memory.
pub fn enqueue_days(
    conn: &Connection,
    entity: OutboxEntity,
    days: &[String],
) -> rusqlite::Result<()> {
    for day in days {
        let payload = serde_json::json!({ "localDate": day }).to_string();
        enqueue(conn, OutboxOp::Upsert, entity, day, &payload)?;
    }
    Ok(())
}

/// Used on a backend switch: makes the next push upload all of this device's
/// data to the new backend (ADR-0011 §2). One row for each day with activity on
/// this device, and one for each whole-table file.
///
/// Days are picked the same way push builds day files: by the `device_id`
/// column only.
pub fn enqueue_every_file(conn: &Connection, self_id: &str) -> rusqlite::Result<()> {
    let mut stmt =
        conn.prepare("SELECT DISTINCT local_date FROM activities WHERE device_id = ?1")?;
    let days = stmt
        .query_map([self_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    enqueue_days(conn, OutboxEntity::Activity, &days)?;
    for entity in [
        OutboxEntity::Category,
        OutboxEntity::SiteRule,
        OutboxEntity::Device,
        OutboxEntity::AppIcon,
        OutboxEntity::AppGroup,
        OutboxEntity::AppGroupMember,
        OutboxEntity::SuperCategory,
    ] {
        enqueue(conn, OutboxOp::Upsert, entity, "*", "{}")?;
    }
    Ok(())
}

/// Clears `sync_outbox` and enqueues all of this device's files via
/// [`enqueue_every_file`].
///
/// Clearing first makes repeated calls idempotent so rows do not accumulate if
/// recovery retries across rounds (ADR-0027). Files tracked by push
/// fingerprints (AI summaries, chat, screen memory, and the version file) do
/// not use `sync_outbox`; callers must clear their push fingerprints
/// separately.
pub fn requeue_every_file(conn: &Connection, self_id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM sync_outbox", [])?;
    enqueue_every_file(conn, self_id)
}

/// Marks every row now in the outbox as [`OutboxOp::Reupload`] and returns the
/// number of rows.
pub fn mark_all_as_reupload(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE sync_outbox SET op = ?1",
        [OutboxOp::Reupload.as_str()],
    )
}

/// A due row from `sync_outbox` with only the columns push needs.
#[derive(Debug, Clone)]
pub struct OutboxRow {
    /// Primary key in `sync_outbox`, used to delete or bump retry after push.
    pub id: i64,
    /// Entity name (parsed as [`OutboxEntity`]; unknown rows are dropped).
    pub entity: String,
    /// JSON metadata—never uploaded directly; only `localDate` is read for day files.
    pub payload: String,
}

/// Reads up to `limit` outbox rows whose retry time has passed, oldest first. If `without_memory`
/// is true, it leaves out the screen memory rows.
pub async fn read_due(pool: &DbPool, limit: usize, without_memory: bool) -> Result<Vec<OutboxRow>> {
    let limit = limit as i64;
    let now_rfc = utc_now_rfc3339();
    let memory = OutboxEntity::Memory.as_str();
    let rows = pool
        .0
        .call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, entity, payload
                     FROM sync_outbox
                     WHERE next_retry_at <= ?1 AND NOT (?3 AND entity = ?4)
                     ORDER BY id ASC
                     LIMIT ?2",
                )
                .db()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![now_rfc, limit, without_memory, memory],
                    |r| {
                        Ok(OutboxRow {
                            id: r.get(0)?,
                            entity: r.get(1)?,
                            payload: r.get(2)?,
                        })
                    },
                )
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;
            Ok(rows)
        })
        .await?;
    Ok(rows)
}

pub async fn delete(pool: &DbPool, ids: &[i64]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let ids = ids.to_vec();
    pool.0
        .call(move |conn| {
            let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!("DELETE FROM sync_outbox WHERE id IN ({placeholders})");
            let params: Vec<&dyn rusqlite::ToSql> =
                ids.iter().map(|i| i as &dyn rusqlite::ToSql).collect();
            conn.execute(&sql, params.as_slice()).db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

pub async fn bump_retry(pool: &DbPool, ids: &[i64], err: &str) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let ids = ids.to_vec();
    let err = err.to_string();
    pool.0
        .call(move |conn| {
            for id in &ids {
                let attempts: i64 = conn
                    .query_row("SELECT attempts FROM sync_outbox WHERE id = ?", [id], |r| {
                        r.get(0)
                    })
                    .unwrap_or(0);
                let next_attempt = attempts + 1;
                let backoff = (RETRY_BASE_SECS << next_attempt.min(12) as u32).min(RETRY_MAX_SECS);
                let jitter: i64 = rand::thread_rng().gen_range(0..30);
                let delay = backoff + jitter;
                let next_at = (chrono::Utc::now() + chrono::Duration::seconds(delay)).to_rfc3339();
                conn.execute(
                    "UPDATE sync_outbox
                     SET attempts = attempts + 1, last_error = ?, next_retry_at = ?
                     WHERE id = ?",
                    rusqlite::params![err, next_at, id],
                )
                .db()?;
            }
            Ok(())
        })
        .await?;
    Ok(())
}

/// Resets the failure count of every row that has failed and makes it due now,
/// so the next round uploads it.
pub async fn retry_now(pool: &DbPool) -> Result<()> {
    let now = utc_now_rfc3339();
    pool.0
        .call(move |conn| {
            conn.execute(
                "UPDATE sync_outbox SET attempts = 0, next_retry_at = ?1 WHERE attempts > 0",
                [now],
            )
            .db()?;
            Ok(())
        })
        .await?;
    Ok(())
}

pub async fn count_pending(pool: &DbPool) -> Result<u64> {
    let n = pool
        .0
        .call(|conn| {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sync_outbox WHERE attempts < ?",
                    [FAILED_AFTER_ATTEMPTS],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            Ok(n)
        })
        .await?;
    Ok(n.max(0) as u64)
}

pub async fn count_dead_letter(pool: &DbPool) -> Result<u64> {
    let n = pool
        .0
        .call(|conn| {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sync_outbox WHERE attempts >= ?",
                    [FAILED_AFTER_ATTEMPTS],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            Ok(n)
        })
        .await?;
    Ok(n.max(0) as u64)
}

/// Returns how many [`OutboxOp::Reupload`] rows are not uploaded yet, including
/// rows that have failed.
pub async fn count_reupload(pool: &DbPool) -> Result<u64> {
    let n: i64 = pool
        .0
        .call(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE op = ?1",
                [OutboxOp::Reupload.as_str()],
                |r| r.get(0),
            )
            .db()
        })
        .await?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::test_util::fresh_test_pool;

    /// 每个变体写进 outbox 的文本都能读回同一个变体。读不回的行，push 会当成认不出的丢掉。
    #[test]
    fn parse_reads_back_every_entity() {
        for entity in OutboxEntity::ALL {
            assert_eq!(OutboxEntity::parse(entity.as_str()), Some(entity));
        }
        assert_eq!(OutboxEntity::parse("no_such_entity"), None);
    }

    async fn mark(pool: &DbPool, entity: OutboxEntity, pk: &'static str, payload: &'static str) {
        pool.0
            .call(move |conn| enqueue(conn, OutboxOp::Upsert, entity, pk, payload).db())
            .await
            .unwrap();
    }

    const MAY_15: &str = r#"{"localDate":"2026-05-15"}"#;
    const MAY_16: &str = r#"{"localDate":"2026-05-16"}"#;

    /// 一个云端文件只有一行：同一天的活动、同一张整表再改，新行替换旧行。
    /// 不同的天、活动和屏幕记忆是不同的文件，各留各的。「待发送」数的就是文件。
    #[tokio::test]
    async fn each_file_has_one_row() {
        let pool = fresh_test_pool().await;
        for (entity, pk, payload) in [
            (OutboxEntity::Activity, "1", MAY_15),
            (OutboxEntity::Activity, "2", MAY_15),
            (OutboxEntity::Memory, "2026-05-15", MAY_15),
            (OutboxEntity::Activity, "3", MAY_16),
            (OutboxEntity::Category, "code", "{}"),
            (OutboxEntity::SiteRule, "a.example", "{}"),
            (OutboxEntity::Activity, "4", MAY_15),
            (OutboxEntity::Category, "game", "{}"),
        ] {
            mark(&pool, entity, pk, payload).await;
        }

        let rows: Vec<String> = pool
            .0
            .call(|conn| {
                conn.prepare("SELECT entity || ' ' || entity_pk FROM sync_outbox ORDER BY id")
                    .db()?
                    .query_map([], |r| r.get(0))
                    .db()?
                    .collect::<rusqlite::Result<_>>()
                    .db()
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            [
                "memory 2026-05-15",
                "activity 3",
                "site_rule a.example",
                "activity 4",
                "category game",
            ]
        );
        assert_eq!(count_pending(&pool).await.unwrap(), 5);
    }

    /// 传不上去的文件又有新改动：失败次数接着算，设备页照样显示「失败」；马上到期，不用等退避。
    #[tokio::test]
    async fn a_new_change_keeps_the_failure_count_and_is_due_now() {
        let pool = fresh_test_pool().await;
        mark(&pool, OutboxEntity::Activity, "1", MAY_15).await;
        let id = read_due(&pool, 100, false).await.unwrap()[0].id;
        for _ in 0..FAILED_AFTER_ATTEMPTS {
            bump_retry(&pool, &[id], "x").await.unwrap();
        }
        assert!(read_due(&pool, 100, false).await.unwrap().is_empty());

        mark(&pool, OutboxEntity::Activity, "2", MAY_15).await;

        assert_eq!(count_dead_letter(&pool).await.unwrap(), 1);
        assert_eq!(count_pending(&pool).await.unwrap(), 0);
        let due = read_due(&pool, 100, false).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_ne!(due[0].id, id, "新改动要有新的 id");
    }

    /// 重传还没轮到的文件又有新改动：它还算在重传进度里，进度不会提前走完。
    #[tokio::test]
    async fn a_new_change_does_not_finish_a_reupload_early() {
        let pool = fresh_test_pool().await;
        mark(&pool, OutboxEntity::Activity, "1", MAY_15).await;
        let total = pool
            .0
            .call(|conn| mark_all_as_reupload(conn).db())
            .await
            .unwrap();
        assert_eq!(total, 1);

        mark(&pool, OutboxEntity::Activity, "2", MAY_15).await;
        mark(&pool, OutboxEntity::Activity, "3", MAY_16).await;

        assert_eq!(count_reupload(&pool).await.unwrap(), 1);
        assert_eq!(count_pending(&pool).await.unwrap(), 2);
    }

    /// 库里有一行坏数据，不能让后面的活动都写不进去。
    #[tokio::test]
    async fn an_unreadable_row_does_not_block_new_ones() {
        let pool = fresh_test_pool().await;
        pool.0
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                     VALUES('upsert', 'activity', 'bad', 'not json', '', 0, '')",
                )
                .db()
            })
            .await
            .unwrap();

        mark(&pool, OutboxEntity::Activity, "1", MAY_15).await;

        assert_eq!(read_due(&pool, 100, false).await.unwrap().len(), 2);
    }

    /// 失败多少次都接着重试：从第 8 次起设备页把这行算进「失败」，到点了 `read_due`
    /// 照样选中它；再失败下去，等待封顶在一小时。
    ///
    /// 次数写死 8：谁改了这条线，这条测试就红。
    #[tokio::test]
    async fn a_row_counted_as_failed_is_still_retried() {
        let pool = fresh_test_pool().await;
        // 入一条 outbox（attempts=0，next_retry_at=epoch 让它立刻 due）
        let id = pool
            .0
            .call(|conn| {
                conn.execute(
                    "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                     VALUES('upsert', 'activity', 'pk-1', '{\"localDate\":\"2026-05-15\"}',
                            '1970-01-01T00:00:00+00:00', 0,
                            '1970-01-01T00:00:00+00:00')",
                    [],
                )
                .db()?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();

        // 失败 7 次：还算待发送
        for _ in 0..7 {
            bump_retry(&pool, &[id], "test error").await.unwrap();
        }
        assert_eq!(count_dead_letter(&pool).await.unwrap(), 0);
        assert_eq!(count_pending(&pool).await.unwrap(), 1);

        // 第 8 次：算进失败
        bump_retry(&pool, &[id], "test error").await.unwrap();
        assert_eq!(count_dead_letter(&pool).await.unwrap(), 1);
        assert_eq!(count_pending(&pool).await.unwrap(), 0);

        // 没到点不选；到点了照样选中
        assert!(read_due(&pool, 100, false).await.unwrap().is_empty());
        pool.0
            .call(move |conn| {
                conn.execute(
                    "UPDATE sync_outbox SET next_retry_at = '1970-01-01T00:00:00+00:00'
                     WHERE id = ?1",
                    [id],
                )
                .db()?;
                Ok(())
            })
            .await
            .unwrap();
        let due = read_due(&pool, 100, false).await.unwrap();
        assert_eq!(due.iter().map(|r| r.id).collect::<Vec<_>>(), vec![id]);

        // 再失败 4 次，一共 12 次：下一次重试在一小时后，外加不到 30 秒的抖动
        for _ in 0..4 {
            bump_retry(&pool, &[id], "test error").await.unwrap();
        }
        let next_retry_at: String = pool
            .0
            .call(move |conn| {
                conn.query_row(
                    "SELECT next_retry_at FROM sync_outbox WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .db()
            })
            .await
            .unwrap();
        let wait = chrono::DateTime::parse_from_rfc3339(&next_retry_at).unwrap()
            - chrono::Utc::now().fixed_offset();
        assert!((3590..=3630).contains(&wait.num_seconds()), "{wait}");
    }

    /// `bump_retry` 第 N 次调用后 attempts 单调递增。
    #[tokio::test]
    async fn bump_retry_increments_attempts_monotonically() {
        let pool = fresh_test_pool().await;
        let id = pool
            .0
            .call(|conn| {
                conn.execute(
                    "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                     VALUES('upsert', 'activity', 'pk-2', '{\"localDate\":\"2026-05-15\"}',
                            '1970-01-01T00:00:00+00:00', 0,
                            '1970-01-01T00:00:00+00:00')",
                    [],
                )
                .db()?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();

        let read_attempts = || async {
            pool.0
                .call(move |conn| {
                    let n: i64 = conn
                        .query_row(
                            "SELECT attempts FROM sync_outbox WHERE id = ?1",
                            [id],
                            |r| r.get(0),
                        )
                        .db()?;
                    Ok(n)
                })
                .await
                .unwrap()
        };

        for expected in 1..=5 {
            bump_retry(&pool, &[id], "x").await.unwrap();
            assert_eq!(read_attempts().await, expected);
        }
    }

    /// 点「重试」：失败过的行次数清零、马上到期，还在退避里的也一样；没失败过的行不动。
    #[tokio::test]
    async fn retry_now_resets_failed_rows_and_makes_them_due() {
        let pool = fresh_test_pool().await;
        let insert = |pk: &'static str| {
            let pool = pool.clone();
            async move {
                pool.0
                    .call(move |conn| {
                        conn.execute(
                            "INSERT INTO sync_outbox(op, entity, entity_pk, payload, created_at, attempts, next_retry_at)
                             VALUES('upsert', 'activity', ?1, '{\"localDate\":\"2026-05-15\"}',
                                    '1970-01-01T00:00:00+00:00', 0,
                                    '1970-01-01T00:00:00+00:00')",
                            [pk],
                        )
                        .db()?;
                        Ok(conn.last_insert_rowid())
                    })
                    .await
                    .unwrap()
            }
        };
        let counted = insert("counted").await;
        let backing_off = insert("backing-off").await;
        let fresh = insert("fresh").await;
        for _ in 0..FAILED_AFTER_ATTEMPTS {
            bump_retry(&pool, &[counted], "x").await.unwrap();
        }
        bump_retry(&pool, &[backing_off], "x").await.unwrap();
        assert_eq!(read_due(&pool, 100, false).await.unwrap().len(), 1);

        retry_now(&pool).await.unwrap();

        let mut due: Vec<i64> = read_due(&pool, 100, false)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        due.sort();
        assert_eq!(due, vec![counted, backing_off, fresh]);
        assert_eq!(count_dead_letter(&pool).await.unwrap(), 0);
        let attempts: Vec<i64> = pool
            .0
            .call(|conn| {
                let mut stmt = conn
                    .prepare("SELECT attempts FROM sync_outbox ORDER BY id")
                    .db()?;
                let rows = stmt
                    .query_map([], |r| r.get(0))
                    .db()?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .db()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(attempts, vec![0, 0, 0]);
    }
}
