import { useState, type ReactNode } from "react";
import { useSessionStore } from "../stores/sessionStore";
import { formatDateTime, formatDurationMs } from "../utils/format";

/** Safely renders FTS5 `[match]` markers as `<mark>` elements without HTML injection. */
function renderHighlightedSnippet(snippet: string): ReactNode[] {
  const parts: ReactNode[] = [];
  let cursor = 0;
  let key = 0;
  while (cursor < snippet.length) {
    const open = snippet.indexOf("[", cursor);
    if (open === -1) {
      parts.push(snippet.slice(cursor));
      break;
    }
    const close = snippet.indexOf("]", open + 1);
    if (close === -1) {
      parts.push(snippet.slice(cursor));
      break;
    }
    if (open > cursor) {
      parts.push(snippet.slice(cursor, open));
    }
    parts.push(<mark key={key++}>{snippet.slice(open + 1, close)}</mark>);
    cursor = close + 1;
  }
  return parts;
}

export function HistoryView() {
  const recentMeetings = useSessionStore((s) => s.recentMeetings);
  const searchQuery = useSessionStore((s) => s.searchQuery);
  const searchHits = useSessionStore((s) => s.searchHits);
  const busy = useSessionStore((s) => s.busy);

  const searchMeetings = useSessionStore((s) => s.searchMeetings);
  const openMeetingDetail = useSessionStore((s) => s.openMeetingDetail);
  const loadRecentMeetings = useSessionStore((s) => s.loadRecentMeetings);

  const [queryInput, setQueryInput] = useState(searchQuery);
  const hasActiveSearch = searchQuery.trim().length > 0;

  const handleSearch = async (ev: React.FormEvent) => {
    ev.preventDefault();
    await searchMeetings(queryInput);
  };

  const handleReset = async () => {
    setQueryInput("");
    await searchMeetings("");
    await loadRecentMeetings();
  };

  return (
    <div className="view-stack">
      <section className="card">
        <div className="section-header">
          <div>
            <h2>Lịch sử &amp; Tìm kiếm cuộc họp (SQLite FTS5)</h2>
            <p className="muted-text">
              Tìm kiếm toàn văn trong tiêu đề, nội dung transcript và bản tóm tắt.
            </p>
          </div>
          <button
            type="button"
            className="btn btn-secondary btn-sm"
            disabled={busy}
            onClick={() => void loadRecentMeetings()}
          >
            Làm mới
          </button>
        </div>

        <form className="search-bar" onSubmit={(ev) => void handleSearch(ev)}>
          <input
            type="search"
            value={queryInput}
            onChange={(ev) => setQueryInput(ev.target.value)}
            placeholder="Nhập từ khóa tìm kiếm (ví dụ: hợp đồng, SLA, tiến độ)..."
          />
          <button type="submit" className="btn btn-primary" disabled={busy}>
            Tìm kiếm
          </button>
          {hasActiveSearch && (
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void handleReset()}
            >
              Xóa bộ lọc
            </button>
          )}
        </form>
      </section>

      {hasActiveSearch ? (
        <section className="card">
          <div className="section-header">
            <h3>Kết quả tìm kiếm cho &ldquo;{searchQuery}&rdquo;</h3>
            <span className="muted-text tabular">{searchHits.length} kết quả</span>
          </div>
          {searchHits.length === 0 ? (
            <p className="empty-state">Không tìm thấy cuộc họp nào khớp từ khóa này.</p>
          ) : (
            <div className="history-list">
              {searchHits.map((hit) => (
                <article key={hit.meeting.id} className="history-row">
                  <div>
                    <div className="meta-line">
                      <strong>{hit.meeting.title}</strong>
                      <span className="pill">{hit.meeting.status}</span>
                    </div>
                    <p className="snippet-text">{renderHighlightedSnippet(hit.snippet)}</p>
                    <div className="meta-line">
                      <span>{formatDateTime(hit.meeting.started_at)}</span>
                      <span className="tabular">
                        {formatDurationMs(hit.meeting.duration_ms)}
                      </span>
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => void openMeetingDetail(hit.meeting.id)}
                  >
                    Mở chi tiết
                  </button>
                </article>
              ))}
            </div>
          )}
        </section>
      ) : (
        <section className="card">
          <div className="section-header">
            <h3>Các cuộc họp đã lưu</h3>
            <span className="muted-text tabular">{recentMeetings.length} cuộc họp</span>
          </div>
          {recentMeetings.length === 0 ? (
            <p className="empty-state">
              Chưa có cuộc họp nào được lưu. Hãy bắt đầu một cuộc gọi ở tab Chuẩn bị.
            </p>
          ) : (
            <div className="history-list">
              {recentMeetings.map((meeting) => (
                <article key={meeting.id} className="history-row">
                  <div>
                    <div className="meta-line">
                      <strong>{meeting.title}</strong>
                      <span className="pill">{meeting.status}</span>
                      <span className="pill">{meeting.language_mode}</span>
                    </div>
                    {meeting.pre_call_brief && (
                      <p className="muted-text">{meeting.pre_call_brief}</p>
                    )}
                    <div className="meta-line">
                      <span>{formatDateTime(meeting.started_at)}</span>
                      <span className="tabular">{formatDurationMs(meeting.duration_ms)}</span>
                      <span>{meeting.stt_mode}</span>
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => void openMeetingDetail(meeting.id)}
                  >
                    Xem tóm tắt
                  </button>
                </article>
              ))}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
