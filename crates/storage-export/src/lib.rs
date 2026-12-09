//! SQLite WAL/FTS5 persistence, OS credential secret storage, HMAC webhook outbox,
//! and Obsidian/Notion-compatible Markdown export.

#![warn(missing_docs)]

pub mod db;
pub mod error;
pub mod markdown;
pub mod secrets;
pub mod webhook;

#[doc(inline)]
pub use db::{
    sanitize_fts5_query, MeetingDetail, MeetingRecord, MeetingRepository, MeetingSearchHit,
    NewMeeting, WebhookDeliveryStatus, WebhookEndpoint, WebhookOutboxItem,
};
#[doc(inline)]
pub use error::StorageError;
#[doc(inline)]
pub use markdown::{
    export_meeting_markdown, export_meeting_markdown_to_file, render_meeting_markdown,
    sanitize_windows_filename,
};
#[doc(inline)]
pub use secrets::{
    redact_secret, KeyringSecretStore, MemorySecretStore, SecretStore, DEFAULT_KEYRING_SERVICE,
};
#[doc(inline)]
pub use webhook::{
    compute_hmac_signature, validate_webhook_url, DispatchSummary, WebhookDispatcher,
    WebhookPayload, EVENT_MEETING_COMPLETED, HEADER_DELIVERY, HEADER_EVENT, HEADER_SIGNATURE,
    MAX_WEBHOOK_ATTEMPTS, WEBHOOK_BACKOFF_SECS,
};
