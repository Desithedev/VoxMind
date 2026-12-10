//! SQLite WAL/FTS5 repository for meetings, transcripts, insights, MCP invocations, summaries, and webhook outbox.

mod artifacts;
mod codec;
mod meetings;
mod models;
mod rows;
mod search;
mod webhooks;

use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::error::StorageError;

#[doc(inline)]
pub use self::models::{
    MeetingDetail, MeetingRecord, MeetingSearchHit, NewMeeting, WebhookDeliveryStatus,
    WebhookEndpoint, WebhookOutboxItem,
};
#[doc(inline)]
pub use self::search::sanitize_fts5_query;

/// Async SQLite repository managing meeting records, FTS5 search, crash recovery, and webhook outbox state.
#[derive(Debug, Clone)]
pub struct MeetingRepository {
    pool: SqlitePool,
}

impl MeetingRepository {
    /// Opens or creates a SQLite database at `db_path`, applies WAL/NORMAL/FK pragmas,
    /// and executes embedded migrations.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`StorageError::InvalidPath`] if `db_path` is empty
    /// - [`StorageError::Io`] if the parent directory cannot be created
    /// - [`StorageError::Database`] if connecting fails
    /// - [`StorageError::Migration`] if embedded SQL migrations fail
    pub async fn connect(db_path: &Path) -> Result<Self, StorageError> {
        if db_path.as_os_str().is_empty() {
            return Err(StorageError::InvalidPath(
                "database path must not be empty".to_owned(),
            ));
        }
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Creates an isolated in-memory SQLite database with migrations applied (intended for tests).
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] or [`StorageError::Migration`] if setup fails.
    pub async fn connect_in_memory() -> Result<Self, StorageError> {
        let options = SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options)
            .await?;

        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Returns a reference to the underlying [`SqlitePool`].
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}
