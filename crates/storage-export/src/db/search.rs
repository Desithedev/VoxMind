//! Sanitized SQLite FTS5 full-text search across meeting titles, transcripts, and summaries.

use crate::error::StorageError;

use super::models::MeetingSearchHit;
use super::rows::SearchHitRow;
use super::MeetingRepository;

impl MeetingRepository {
    /// Executes sanitized FTS5 full-text search across meeting titles, transcripts, and summaries.
    ///
    /// Empty queries or queries consisting solely of operators/punctuation return `Ok(Vec::new())`.
    /// All FTS5 operators (`"`, `*`, `NEAR`, `OR`, `AND`, `NOT`, `-`, `:`, `^`) are neutralized
    /// by quoting individual alphanumeric-bearing tokens.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if SQLite query execution or row decoding fails.
    pub async fn search_meetings_fts(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MeetingSearchHit>, StorageError> {
        let Some(sanitized) = sanitize_fts5_query(query) else {
            return Ok(Vec::new());
        };

        let rows: Vec<SearchHitRow> = sqlx::query_as(
            "SELECT
                m.id,
                m.title,
                m.started_at,
                m.ended_at,
                m.duration_ms,
                m.status,
                m.stt_mode,
                m.language_mode,
                m.audio_path,
                m.pre_call_brief,
                m.metrics_json,
                snippet(meetings_fts, -1, '[', ']', '...', 16) AS snippet,
                bm25(meetings_fts, 0.0, 2.0, 1.0, 1.5) AS rank
             FROM meetings_fts
             JOIN meetings m ON m.id = meetings_fts.meeting_id
             WHERE meetings_fts MATCH ?
             ORDER BY rank ASC, m.started_at DESC
             LIMIT ?",
        )
        .bind(sanitized)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(SearchHitRow::into_hit).collect()
    }
}

/// Sanitizes an arbitrary user search string into a safe SQLite FTS5 `MATCH` expression.
///
/// Splits whitespace-delimited tokens, discards tokens without alphanumeric characters
/// (such as lone `*`, `-`, `"`, or `()`), escapes internal `"` as `""`, and wraps each
/// token in double quotes so FTS5 treats operators like `NEAR`, `OR`, `AND`, `NOT`, `*`,
/// and `-` as literal search terms.
#[must_use]
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let cleaned = raw.replace('\0', " ");
    let mut quoted_tokens = Vec::new();
    for token in cleaned.split_whitespace() {
        if !token.chars().any(char::is_alphanumeric) {
            continue;
        }
        let escaped = token.replace('"', "\"\"");
        let mut wrapped = String::with_capacity(escaped.len() + 2);
        wrapped.push('"');
        wrapped.push_str(&escaped);
        wrapped.push('"');
        quoted_tokens.push(wrapped);
    }

    if quoted_tokens.is_empty() {
        None
    } else {
        Some(quoted_tokens.join(" "))
    }
}
