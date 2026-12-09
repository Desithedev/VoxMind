-- Initial SQLite schema for Rust Live Meeting Agent (Phase 2)
-- 7 core tables + FTS5 full-text search virtual table + synchronization triggers

CREATE TABLE IF NOT EXISTS meetings (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    stt_mode TEXT NOT NULL,
    language_mode TEXT NOT NULL,
    audio_path TEXT,
    pre_call_brief TEXT NOT NULL DEFAULT '',
    metrics_json TEXT
);

CREATE INDEX IF NOT EXISTS idx_meetings_started_at
    ON meetings(started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_meetings_status
    ON meetings(status);

CREATE TABLE IF NOT EXISTS transcript_segments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    segment_id INTEGER NOT NULL,
    channel TEXT NOT NULL,
    text TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    language TEXT NOT NULL DEFAULT '',
    engine TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_transcript_segments_meeting_time
    ON transcript_segments(meeting_id, start_ms, segment_id, id);

CREATE TABLE IF NOT EXISTS live_insights (
    id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    triggered_by_segment_id INTEGER,
    source_mcp_invocation_ids_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_live_insights_meeting_created
    ON live_insights(meeting_id, created_at, id);

CREATE TABLE IF NOT EXISTS mcp_invocations (
    id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    origin TEXT NOT NULL,
    parent_ask_id TEXT,
    server_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    arguments_json TEXT NOT NULL,
    status TEXT NOT NULL,
    result_summary TEXT,
    raw_result_json TEXT,
    duration_ms INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mcp_invocations_meeting_created
    ON mcp_invocations(meeting_id, created_at, id);

CREATE TABLE IF NOT EXISTS meeting_summaries (
    meeting_id TEXT PRIMARY KEY NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    narrative_overview TEXT NOT NULL,
    key_points_json TEXT NOT NULL,
    action_items_json TEXT NOT NULL,
    model_used TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS webhook_endpoints (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    url TEXT NOT NULL,
    secret_ref TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    auto_send_on_complete INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS webhook_outbox (
    id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    endpoint_id TEXT NOT NULL REFERENCES webhook_endpoints(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    next_retry_at INTEGER NOT NULL,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_webhook_outbox_due
    ON webhook_outbox(status, next_retry_at);

CREATE INDEX IF NOT EXISTS idx_webhook_outbox_meeting
    ON webhook_outbox(meeting_id, created_at, id);

CREATE VIRTUAL TABLE IF NOT EXISTS meetings_fts USING fts5(
    meeting_id UNINDEXED,
    title,
    transcript_text,
    summary_overview,
    tokenize = 'unicode61'
);

CREATE TRIGGER IF NOT EXISTS trg_meetings_fts_insert
AFTER INSERT ON meetings
BEGIN
    INSERT INTO meetings_fts(meeting_id, title, transcript_text, summary_overview)
    VALUES (NEW.id, NEW.title, '', '');
END;

CREATE TRIGGER IF NOT EXISTS trg_meetings_fts_update_title
AFTER UPDATE OF title ON meetings
BEGIN
    UPDATE meetings_fts
    SET title = NEW.title
    WHERE meeting_id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_meetings_fts_delete
AFTER DELETE ON meetings
BEGIN
    DELETE FROM meetings_fts
    WHERE meeting_id = OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_transcript_segments_fts_insert
AFTER INSERT ON transcript_segments
BEGIN
    UPDATE meetings_fts
    SET transcript_text = CASE
        WHEN transcript_text = '' THEN NEW.text
        ELSE transcript_text || ' ' || NEW.text
    END
    WHERE meeting_id = NEW.meeting_id;
END;

CREATE TRIGGER IF NOT EXISTS trg_meeting_summaries_fts_insert
AFTER INSERT ON meeting_summaries
BEGIN
    UPDATE meetings_fts
    SET summary_overview = NEW.narrative_overview
    WHERE meeting_id = NEW.meeting_id;
END;

CREATE TRIGGER IF NOT EXISTS trg_meeting_summaries_fts_update
AFTER UPDATE OF narrative_overview ON meeting_summaries
BEGIN
    UPDATE meetings_fts
    SET summary_overview = NEW.narrative_overview
    WHERE meeting_id = NEW.meeting_id;
END;
