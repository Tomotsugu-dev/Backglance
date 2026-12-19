//! Storage: the database connection and pool, schema migrations, and a shared DB helper trait.
//!
//! With [`SqliteResultExt`], a `rusqlite::Result<T>` goes into a [`DbResult<T>`] without writing
//! `.map_err(DbError::Rusqlite)` each time.
//!
//! Usage:
//! ```ignore
//! use crate::storage::SqliteResultExt;
//!
//! let mut stmt = conn.prepare("SELECT 1").db()?;
//! conn.execute("INSERT INTO t VALUES(?)", params![v]).db()?;
//! ```
//!
//! It is the same as `.map_err(DbError::Rusqlite)?` and costs nothing at run time: after
//! monomorphization it is the same code. Its only purpose is to keep the noise out of SQL calls.

pub mod connection;
pub mod delete_all;
pub mod downgrade_guard;
pub mod migrations;
pub mod pool;

pub use connection::{Connection, DbError, DbResult};
pub use pool::{db_path, db_path_dir, db_path_for, DbPool};

/// Turns a `rusqlite::Result<T>` into a [`DbResult<T>`] in one step with `.db()?`. See the
/// module docs.
pub trait SqliteResultExt<T> {
    /// rusqlite::Result<T> → DbResult<T>
    fn db(self) -> DbResult<T>;
}

impl<T> SqliteResultExt<T> for rusqlite::Result<T> {
    #[inline]
    fn db(self) -> DbResult<T> {
        self.map_err(DbError::Rusqlite)
    }
}

/// Returns the current timestamp in UTC RFC 3339 format (`+00:00`).
///
/// Use this for persisted `created_at` / `updated_at` columns: cross-device sync
/// compares timestamps lexicographically, so mixed local timezones break ordering.
pub fn utc_now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}
