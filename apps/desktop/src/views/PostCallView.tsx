import { useEffect, useState } from "react";
import type { ActionItem, KeyPointItem, SpeakerChannel, SummaryDocument } from "../bindings";
import { useSessionStore } from "../stores/sessionStore";
import { formatDateTime, formatDurationMs, mcpOriginLabel, speakerLabel } from "../utils/format";

function emptySummary(): SummaryDocument {
  return {
    narrative_overview: "",
    key_points: [],
    action_items: [],
  };
}

export function PostCallView() {
  const detail = useSessionStore((s) => s.activeMeetingDetail);
  const lastExportResult = useSessionStore((s) => s.lastExportResult);
  const busy = useSessionStore((s) => s.busy);

  const setRoute = useSessionStore((s) => s.setRoute);
  const updateMeetingSummary = useSessionStore((s) => s.updateMeetingSummary);
  const regenerateSummary = useSessionStore((s) => s.regenerateSummary);
  const exportMarkdown = useSessionStore((s) => s.exportMarkdown);
  const retryWebhook = useSessionStore((s) => s.retryWebhook);
  const dispatchPendingWebhooks = useSessionStore((s) => s.dispatchPendingWebhooks);

  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<SummaryDocument>(emptySummary);

  useEffect(() => {
    setDraft(detail?.summary ? structuredClone(detail.summary) : emptySummary());
    setEditing(false);
  }, [detail?.meeting.id, detail?.summary_updated_at]);

  if (!detail) {
    return (
      <section className="card">
        <h2>Chưa chọn cuộc họp</h2>
        <p className="muted-text">
          Hãy kết thúc một cuộc họp trực tiếp hoặc chọn từ Lịch sử để xem và chỉnh sửa tóm tắt.
        </p>
        <div className="form-actions">
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setRoute("history")}
          >
            Mở Lịch sử cuộc họp
          </button>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => setRoute("pre_call")}
          >
            Về Chuẩn bị cuộc họp
          </button>
        </div>
      </section>
    );
  }

  const {
    meeting,
    transcript,
    live_insights: liveInsights,
    mcp_invocations: mcpInvocations,
    outbox_items: outboxItems,
  } = detail;
  const metrics = meeting.metrics;
  const invocationById = new Map(mcpInvocations.map((inv) => [inv.id, inv]));

  const handleSaveSummary = async () => {
    const saved = await updateMeetingSummary(meeting.id, draft);
    if (saved) {
      setEditing(false);
    }
  };

  const updateKeyPoint = (idx: number, patch: Partial<KeyPointItem>) => {
    setDraft((prev) => ({
      ...prev,
      key_points: prev.key_points.map((kp, i) => (i === idx ? { ...kp, ...patch } : kp)),
    }));
  };

  const updateActionItem = (idx: number, patch: Partial<ActionItem>) => {
    setDraft((prev) => ({
      ...prev,
      action_items: prev.action_items.map((ai, i) => (i === idx ? { ...ai, ...patch } : ai)),
    }));
  };

  return (
    <div className="view-stack">
      <header className="card post-header">
        <div>
          <span className="pill">{meeting.status}</span>
          <h2>{meeting.title}</h2>
          <div className="meta-line">
            <span>Bắt đầu: {formatDateTime(meeting.started_at)}</span>
            <span className="tabular">Thời lượng: {formatDurationMs(meeting.duration_ms)}</span>
            {detail.summary_model_used && <span>Model: {detail.summary_model_used}</span>}
          </div>
          {metrics && (
            <div className="meta-line">
              <span className="tabular">
                Tỉ lệ Bạn:{" "}
                {metrics.you_ratio !== null ? `${Math.round(metrics.you_ratio * 100)}%` : "--"}
              </span>
              <span className="tabular">
                WPM: Bạn {Math.round(metrics.you_wpm)} / Họ {Math.round(metrics.them_wpm)}
              </span>
              <span className="tabular">Nói chồng: {metrics.overlap_count}</span>
            </div>
          )}
        </div>

        <div className="post-actions">
          <button
            type="button"
            className="btn btn-secondary"
            disabled={busy}
            onClick={() => void regenerateSummary(meeting.id)}
          >
            Tạo lại bằng AI
          </button>
          <button
            type="button"
            className="btn btn-primary"
            disabled={busy}
            onClick={() => void exportMarkdown(meeting.id, null)}
          >
            Xuất Markdown (.md)
          </button>
        </div>
      </header>

      {lastExportResult && (
        <div className="card success-banner">
          <strong>Đã xuất file Markdown thành công:</strong>{" "}
          <code>{lastExportResult.path}</code>
        </div>
      )}

      <section className="card">
        <div className="section-header">
          <div>
            <h3>Tóm tắt cuộc họp 3 phần</h3>
            <p className="muted-text">
              Tổng quan, Các điểm chính có dấu thời gian, và Danh sách hành động.
            </p>
          </div>
          <div className="post-actions">
            {editing ? (
              <>
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={busy}
                  onClick={() => void handleSaveSummary()}
                >
                  Lưu thay đổi
                </button>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  onClick={() => {
                    setDraft(detail.summary ? structuredClone(detail.summary) : emptySummary());
                    setEditing(false);
                  }}
                >
                  Hủy
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => setEditing(true)}
              >
                Chỉnh sửa
              </button>
            )}
          </div>
        </div>

        <div className="summary-section">
          <h4>1. Tổng quan (Narrative Overview)</h4>
          {editing ? (
            <textarea
              rows={4}
              value={draft.narrative_overview}
              onChange={(ev) =>
                setDraft((prev) => ({ ...prev, narrative_overview: ev.target.value }))
              }
            />
          ) : (
            <p>{detail.summary?.narrative_overview || "Chưa có tóm tắt tổng quan."}</p>
          )}
        </div>

        <div className="summary-section">
          <div className="section-header">
            <h4>2. Các điểm chính (Key Points)</h4>
            {editing && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() =>
                  setDraft((prev) => ({
                    ...prev,
                    key_points: [...prev.key_points, { timestamp_ms: 0, text: "" }],
                  }))
                }
              >
                + Thêm điểm
              </button>
            )}
          </div>
          {editing ? (
            <div className="edit-rows">
              {draft.key_points.map((kp, idx) => (
                <div key={idx} className="edit-row">
                  <input
                    type="number"
                    className="input-ts"
                    value={kp.timestamp_ms}
                    onChange={(ev) =>
                      updateKeyPoint(idx, { timestamp_ms: Number(ev.target.value) || 0 })
                    }
                    aria-label="Timestamp ms"
                  />
                  <input
                    type="text"
                    value={kp.text}
                    onChange={(ev) => updateKeyPoint(idx, { text: ev.target.value })}
                    placeholder="Nội dung điểm chính..."
                  />
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        key_points: prev.key_points.filter((_, i) => i !== idx),
                      }))
                    }
                  >
                    Xóa
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <ul className="keypoint-list">
              {(detail.summary?.key_points ?? []).map((kp, idx) => (
                <li key={idx}>
                  <span className="tabular pill">{formatDurationMs(kp.timestamp_ms)}</span>
                  <span>{kp.text}</span>
                </li>
              ))}
              {(detail.summary?.key_points.length ?? 0) === 0 && (
                <li className="muted-text">Chưa có điểm chính nào.</li>
              )}
            </ul>
          )}
        </div>

        <div className="summary-section">
          <div className="section-header">
            <h4>3. Hành động tiếp theo (Action Items)</h4>
            {editing && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() =>
                  setDraft((prev) => ({
                    ...prev,
                    action_items: [
                      ...prev.action_items,
                      { owner: "you", description: "", due_date: null, priority: "medium" },
                    ],
                  }))
                }
              >
                + Thêm việc
              </button>
            )}
          </div>
          {editing ? (
            <div className="edit-rows">
              {draft.action_items.map((ai, idx) => (
                <div key={idx} className="edit-row action-edit-row">
                  <select
                    value={ai.owner}
                    onChange={(ev) =>
                      updateActionItem(idx, { owner: ev.target.value as SpeakerChannel })
                    }
                  >
                    <option value="you">Bạn</option>
                    <option value="them">Họ</option>
                  </select>
                  <input
                    type="text"
                    value={ai.description}
                    onChange={(ev) => updateActionItem(idx, { description: ev.target.value })}
                    placeholder="Việc cần làm..."
                  />
                  <input
                    type="text"
                    value={ai.due_date ?? ""}
                    onChange={(ev) =>
                      updateActionItem(idx, { due_date: ev.target.value.trim() || null })
                    }
                    placeholder="YYYY-MM-DD"
                  />
                  <select
                    value={ai.priority}
                    onChange={(ev) => updateActionItem(idx, { priority: ev.target.value })}
                  >
                    <option value="high">Cao</option>
                    <option value="medium">Trung bình</option>
                    <option value="low">Thấp</option>
                  </select>
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        action_items: prev.action_items.filter((_, i) => i !== idx),
                      }))
                    }
                  >
                    Xóa
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <div className="action-list">
              {(detail.summary?.action_items ?? []).map((ai, idx) => (
                <div key={idx} className="action-item-row">
                  <span className={`speaker-tag tag-${ai.owner}`}>
                    {speakerLabel(ai.owner)}
                  </span>
                  <span className="action-desc">{ai.description}</span>
                  <span className="pill">{ai.priority}</span>
                  {ai.due_date && <span className="tabular muted-text">{ai.due_date}</span>}
                </div>
              ))}
              {(detail.summary?.action_items.length ?? 0) === 0 && (
                <p className="muted-text">Chưa có hành động nào được ghi nhận.</p>
              )}
            </div>
          )}
        </div>
      </section>

      {(liveInsights.length > 0 || mcpInvocations.length > 0) && (
        <div className="grid-two-wide">
          <section className="card">
            <h3>Live Coaching &amp; Ask AI ({liveInsights.length})</h3>
            {liveInsights.length === 0 ? (
              <p className="muted-text">Không có thẻ gợi ý nào được lưu trong phiên này.</p>
            ) : (
              <div className="cards-scroll">
                {liveInsights.map((card) => (
                  <article key={card.id} className={`coach-card kind-${card.kind}`}>
                    <div className="coach-head">
                      <strong>{card.title}</strong>
                      <span className="tabular timestamp">
                        {formatDurationMs(card.created_at_ms)}
                      </span>
                    </div>
                    <p>{card.content}</p>
                    {card.source_mcp_invocation_ids.length > 0 && (
                      <div className="provenance-row">
                        {card.source_mcp_invocation_ids.map((invId) => {
                          const matched = invocationById.get(invId);
                          return (
                            <span key={invId} className="provenance-badge">
                              {matched
                                ? `Nguồn MCP: ${matched.server_id}/${matched.tool_name}`
                                : `Nguồn MCP: ${invId}`}
                            </span>
                          );
                        })}
                      </div>
                    )}
                  </article>
                ))}
              </div>
            )}
          </section>

          <section className="card">
            <h3>Tra cứu MCP trong cuộc họp ({mcpInvocations.length})</h3>
            {mcpInvocations.length === 0 ? (
              <p className="muted-text">Không có lệnh gọi MCP nào trong phiên này.</p>
            ) : (
              <div className="mcp-result-list">
                {mcpInvocations.map((inv) => (
                  <article key={inv.id} className="mcp-result-card">
                    <div className="proposal-head">
                      <div className="meta-line">
                        <strong>
                          {inv.server_id}/{inv.tool_name}
                        </strong>
                        <span className={`origin-badge origin-${inv.origin}`}>
                          {mcpOriginLabel(inv.origin)}
                        </span>
                      </div>
                      <span className="pill">{inv.status}</span>
                    </div>
                    {inv.result_summary && <p className="muted-text">{inv.result_summary}</p>}
                  </article>
                ))}
              </div>
            )}
          </section>
        </div>
      )}

      <div className="grid-two-wide">
        <section className="card">
          <div className="section-header">
            <h3>Hàng đợi Webhook ({outboxItems.length})</h3>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              disabled={busy}
              onClick={() => void dispatchPendingWebhooks()}
            >
              Đẩy hàng đợi ngay
            </button>
          </div>
          {outboxItems.length === 0 ? (
            <p className="muted-text">Không có lệnh gửi webhook nào cho cuộc họp này.</p>
          ) : (
            <div className="outbox-list">
              {outboxItems.map((item) => (
                <div key={item.id} className="outbox-row">
                  <div>
                    <div className="meta-line">
                      <strong>{item.endpoint_id}</strong>
                      <span
                        className={`pill ${
                          item.status === "delivered"
                            ? "pill-ok"
                            : item.status === "failed"
                              ? "pill-warn"
                              : ""
                        }`}
                      >
                        {item.status}
                      </span>
                      <span className="tabular">Lần thử: {item.attempt_count}</span>
                    </div>
                    {item.last_error && <p className="error-note">{item.last_error}</p>}
                  </div>
                  {item.status !== "delivered" && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={busy}
                      onClick={() => void retryWebhook(item.id)}
                    >
                      Thử lại
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>

        <section className="card">
          <div className="section-header">
            <h3>Transcript đã lưu ({transcript.length} đoạn)</h3>
          </div>
          <div className="transcript-scroll post-transcript">
            {transcript.map((seg) => (
              <div key={`${seg.session_id}-${seg.segment_id}`} className="segment-row">
                <div className="segment-meta">
                  <span className={`speaker-tag tag-${seg.channel}`}>
                    {speakerLabel(seg.channel)}
                  </span>
                  <span className="tabular timestamp">{formatDurationMs(seg.start_ms)}</span>
                </div>
                <p className="segment-text">{seg.text}</p>
              </div>
            ))}
          </div>
        </section>
      </div>
    </div>
  );
}
