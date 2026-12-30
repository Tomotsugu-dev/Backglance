//! 单元测试共享 helper：开一个 in-memory SQLite + 跑完所有 schema migrations，
//! 拿到一个可直接用 repo 函数读写的 [`DbPool`]。
//!
//! 进程内所有 test 共享一份 `device::SELF_META`（OnceLock），约定固定 id
//! `"test-self-device"`；fixture 行的 `device_id` 也填它，才匹配 [`device::self_id`] 过滤。

use crate::storage::{migrations, DbPool, SqliteResultExt};

/// 进程内所有单元测试共用的"本机"device_id。第一个测试调 [`fresh_test_pool`] 时
/// 通过 [`crate::device::init_for_tests`] 把它写入 `SELF_META`。
pub const TEST_SELF_ID: &str = "test-self-device";

/// 开一个新鲜的 in-memory SQLite + 跑完所有 schema migrations + 初始化
/// `device::self_id() == TEST_SELF_ID`。每个测试调一次，互不影响（in-memory
/// DB 是每个连接独立的）。
///
/// 库里多一张临时表 `outbox_writes`：每往 `sync_outbox` 写一行就记一行 entity。同一个文件的
/// 新行会替换旧行，数 `sync_outbox` 看不出一次操作写没写，要数这张表。
pub async fn fresh_test_pool() -> DbPool {
    let _ = crate::device::init_for_tests(TEST_SELF_ID);
    let pool = DbPool::open_in_memory()
        .await
        .expect("open in-memory sqlite");
    migrations::run(&pool).await.expect("run migrations");
    pool.0
        .call(|conn| {
            conn.execute_batch(
                "CREATE TEMP TABLE outbox_writes(entity TEXT);
                 CREATE TEMP TRIGGER log_outbox_writes AFTER INSERT ON main.sync_outbox
                 BEGIN INSERT INTO outbox_writes VALUES(NEW.entity); END;",
            )
            .db()
        })
        .await
        .expect("log outbox writes");
    pool
}

pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// 建一个应用组：`members` 这些进程都算进 `id` 这个组，组的分类是 `category`。
pub async fn group(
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
pub async fn solo(pool: &DbPool, process: &str, category: &str) {
    group(pool, process, process, Some(category), &[process]).await;
}

/// 串行化所有会改 `HINDSIGHT_DATA_DIR` 的测试（device.rs 的 env 覆盖组、
/// settings.rs 的损坏 JSON 备份组）。这个 env var 是进程级全局，且
/// `bootstrap::data_root()` / `device::device_file()` 都是每次现读——cargo test
/// 并行跑时读写方分属不同模块，各模块自设 Mutex 锁不住彼此，锁必须放在这里共享。
/// 前一个测试带锁 panic 时锁会中毒；临界区只保护 env var，中毒后继续跑不会
/// 放大问题，直接取回内层 guard 避免连环红。
pub fn lock_data_dir_env() -> std::sync::MutexGuard<'static, ()> {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// RAII：把 `HINDSIGHT_DATA_DIR` 指到唯一临时目录，drop 时恢复原值。
/// 为什么需要：被测代码会读写 `<data_root>`（合并图标写 `icons/` 缓存、清空数据删
/// `icons/`），不隔离就会动到真实用户的数据目录。
/// 构造前必须先持有 [`lock_data_dir_env`]（进程级 env 串行锁）。
pub struct DataDirOverride {
    prev: Option<String>,
}

impl DataDirOverride {
    pub fn unique_temp() -> Self {
        let dir = std::env::temp_dir().join(format!("hindsight-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var("HINDSIGHT_DATA_DIR").ok();
        std::env::set_var("HINDSIGHT_DATA_DIR", &dir);
        Self { prev }
    }
}

impl Drop for DataDirOverride {
    fn drop(&mut self) {
        match self.prev.take() {
            Some(v) => std::env::set_var("HINDSIGHT_DATA_DIR", v),
            None => std::env::remove_var("HINDSIGHT_DATA_DIR"),
        }
    }
}
