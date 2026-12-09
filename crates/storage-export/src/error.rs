//! Error types for SQLite persistence, secret management, webhooks, and Markdown export.

use thiserror::Error;

/// Errors returned by [`crate::MeetingRepository`], [`crate::SecretStore`],
/// [`crate::WebhookDispatcher`], and Markdown export functions.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Underlying SQLite database query or connection failure.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    /// SQLite schema migration failure.
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    /// Secret backend read/write failure (raw secret values are never included).
    #[error("secret store error: {0}")]
    SecretStore(String),

    /// Invalid, empty, reserved, or path-traversal filesystem path.
    #[error("invalid path: {0}")]
    InvalidPath(String),

    /// Invalid or unsupported webhook URL.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// HTTP webhook transport or server error (secret values redacted).
    #[error("HTTP error: {0}")]
    Http(String),

    /// Requested meeting, endpoint, or outbox item was not found.
    #[error("record not found: {0}")]
    NotFound(String),

    /// JSON serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}
