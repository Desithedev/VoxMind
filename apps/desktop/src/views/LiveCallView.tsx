import { useEffect, useRef, useState } from "react";
import type { CoachingCardKind, LanguageMode } from "../bindings";
import { useIntelligenceStore } from "../stores/intelligenceStore";
import { useSessionStore } from "../stores/sessionStore";
import { useTranscriptStore } from "../stores/transcriptStore";
import {
  formatDurationMs,
  meterPercent,
  sessionStateLabel,
  speakerLabel,
} from "../utils/format";

function cardKindLabel(kind: CoachingCardKind): string {
  switch (kind) {
    case "suggested_reply":
      return "Gợi ý trả lời";
    case "coaching_warning":
      return "Lưu ý coaching";
    case "follow_up_question":
      return "Câu hỏi gợi mở";
    case "manual_answer":
      return "Trợ lý Ask AI";
  }
}

export function LiveCallView() {
  const session = useSessionStore((s) => s.session);
  const audioMeters = useSessionStore((s) => s.audioMeters);
  const compactMode = useSessionStore((s) => s.compactMode);
  const busy = useSessionStore((s) => s.busy);

  const pauseMeeting = useSessionStore((s) => s.pauseMeeting);
  const resumeMeeting = useSessionStore((s) => s.resumeMeeting);
  const stopMeeting = useSessionStore((s) => s.stopMeeting);
  const switchLanguage = useSessionStore((s) => s.switchLanguage);
  const setCompactMode = useSessionStore((s) => s.setCompactMode);

  const segments = useTranscriptStore((s) => s.segments);

  const cards = useIntelligenceStore((s) => s.cards);
  const pendingProposals = useIntelligenceStore((s) => s.pendingProposals);
  const invocations = useIntelligenceStore((s) => s.invocations);
  const askAiTurnState = useIntelligenceStore((s) => s.askAiTurnState);
  const askingAi = useIntelligenceStore((s) => s.askingAi);
  const aiError = useIntelligenceStore((s) => s.error);
  const askAiNow = useIntelligenceStore((s) => s.askAiNow);
  const approveMcpTool = useIntelligenceStore((s) => s.approveMcpTool);
  const rejectMcpTool = useIntelligenceStore((s) => s.rejectMcpTool);

  const [question, setQuestion] = useState("");
  const transcriptEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    transcriptEndRef.current?.scrollIntoView?.({ behavior: "smooth", block: "end" });
  }, [segments]);

  const metrics = session?.metrics;
  const isPaused = session?.state === "paused";
  const isFinalizing = session?.state === "finalizing";
  const youTalkRatioPct =
    metrics?.you_ratio !== null && metrics?.you_ratio !== undefined
      ? Math.round(metrics.you_ratio * 100)
      : 50;
  const themTalkRatioPct = 100 - youTalkRatioPct;

  const handleAskAi = async (ev: React.FormEvent) => {
    ev.preventDefault();
    const submitted = question.trim();
    if (!submitted) {
      return;
    }
    const card = await askAiNow(submitted);
    if (card) {
      setQuestion("");
    }
  };

  return (
    <div className={`live-shell ${compactMode ? "live-compact" : ""}`}>
      <header className="card live-toolbar">
        <div className="live-title-group">
          <span className={`pill ${isPaused ? "pill-warn" : "pill-live"}`}>
            {sessionStateLabel(session?.state)}
          </span>
          <div>
            <h2 className="live-title">{session?.active_title ?? "Cuộc họp trực tiếp"}</h2>
            {!compactMode && (
              <div className="meta-line">
                <span>Chế độ: {session?.stt_mode === "cloud_ws" ? "Cloud WS" : "Local"}</span>
                <span>Bạn: {meterPercent(audioMeters.you)}%</span>
                <span>Họ: {meterPercent(audioMeters.them)}%</span>
              </div>
            )}
          </div>
        </div>

        <div className="live-controls">
          {!compactMode && (
            <div className="segmented" role="group" aria-label="Chuyển ngôn ngữ nhanh">
              {(["vietnamese", "english", "bilingual"] as LanguageMode[]).map((lang) => (
                <button
                  key={lang}
                  type="button"
                  className={`seg-btn ${session?.language_mode === lang ? "active" : ""}`}
                  disabled={busy || isFinalizing}
                  onClick={() => void switchLanguage(lang)}
                >
                  {lang === "vietnamese" ? "VI" : lang === "english" ? "EN" : "VI+EN"}
                </button>
              ))}
            </div>
          )}

          <button
            type="button"
            className="btn btn-secondary btn-sm"
            onClick={() => void setCompactMode(!compactMode)}
          >
            {compactMode ? "Mở rộng" : "Thu gọn nổi"}
          </button>

          {isPaused ? (
            <button
              type="button"
              className="btn btn-primary btn-sm"
              disabled={busy || isFinalizing}
              onClick={() => void resumeMeeting()}
            >
              Tiếp tục
            </button>
          ) : (
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              disabled={busy || isFinalizing}
              onClick={() => void pauseMeeting()}
            >
              Tạm dừng
            </button>
          )}

          <button
            type="button"
            className="btn btn-danger btn-sm"
            disabled={busy || isFinalizing}
            onClick={() => void stopMeeting()}
          >
            {isFinalizing ? "Đang tổng kết..." : "Kết thúc"}
          </button>
        </div>
      </header>

      {!compactMode && metrics && (
        <section className="card metrics-strip" aria-label="Chỉ số cuộc họp thời gian thực">
          <div className="metric-box ratio-box">
            <div className="metric-label">
              <span>Tỉ lệ nói</span>
              <span className="tabular">
                Bạn {youTalkRatioPct}% / Họ {themTalkRatioPct}%
              </span>
            </div>
            <div className="ratio-bar">
              <div className="ratio-you" style={{ width: `${youTalkRatioPct}%` }} />
              <div className="ratio-them" style={{ width: `${themTalkRatioPct}%` }} />
            </div>
          </div>
          <div className="metric-box">
            <span className="metric-label">Tốc độ nói (WPM)</span>
            <strong className="tabular">
              Bạn {Math.round(metrics.you_wpm)} / Họ {Math.round(metrics.them_wpm)}
            </strong>
          </div>
          <div className="metric-box">
            <span className="metric-label">Nói chồng / ngắt lời</span>
            <strong className="tabular">{metrics.overlap_count} lần</strong>
          </div>
          <div className="metric-box">
            <span className="metric-label">Thời lượng nói liên tục</span>
            <strong className={`tabular ${metrics.monologue_alert_active ? "text-warn" : ""}`}>
              {Math.round(metrics.current_monologue_secs)}s
              {metrics.monologue_alert_active ? " (Nên nhường lời)" : ""}
            </strong>
          </div>
        </section>
      )}

      <div className={compactMode ? "compact-stack" : "live-columns"}>
        <section className="card transcript-pane" aria-label="Transcript 2 kênh">
          <div className="section-header">
            <h3>Transcript thời gian thực</h3>
            <span className="muted-text tabular">{segments.length} đoạn</span>
          </div>

          <div className="transcript-scroll">
            {segments.length === 0 ? (
              <p className="empty-state">
                Đang lắng nghe 2 kênh âm thanh... Lời nói sẽ hiển thị ngay tại đây.
              </p>
            ) : (
              segments.map((seg) => (
                <article
                  key={`${seg.session_id}-${seg.segment_id}`}
                  className={`segment-row ${seg.channel === "you" ? "seg-you" : "seg-them"} ${
                    seg.is_final ? "seg-final" : "seg-interim"
                  }`}
                >
                  <div className="segment-meta">
                    <span className={`speaker-tag tag-${seg.channel}`}>
                      {speakerLabel(seg.channel)}
                    </span>
                    <span className="tabular timestamp">{formatDurationMs(seg.start_ms)}</span>
                    <span className="segment-status">
                      {seg.is_final ? seg.engine : "Đang nhận diện..."}
                    </span>
                  </div>
                  <p className="segment-text">{seg.text}</p>
                </article>
              ))
            )}
            <div ref={transcriptEndRef} />
          </div>
        </section>

        <section className="card ai-pane" aria-label="Trợ lý AI và Công cụ MCP">
          <div className="section-header">
            <h3>Trợ lý AI &amp; MCP</h3>
            {askAiTurnState && (
              <span className="pill">
                {askAiTurnState.state === "streaming"
                  ? "Đang suy luận..."
                  : askAiTurnState.state === "awaiting_tool_approval"
                    ? "Chờ duyệt công cụ"
                    : askAiTurnState.state === "completed"
                      ? "Đã trả lời"
                      : "Lỗi Ask AI"}
              </span>
            )}
          </div>

          <form className="ask-bar" onSubmit={(ev) => void handleAskAi(ev)}>
            <input
              type="text"
              value={question}
              onChange={(ev) => setQuestion(ev.target.value)}
              placeholder="Hỏi AI ngay (ví dụ: Tóm tắt yêu cầu giá của đối tác)..."
            />
            <button type="submit" className="btn btn-primary" disabled={askingAi}>
              {askingAi ? "Đang hỏi..." : "Ask AI"}
            </button>
          </form>

          {aiError && <div className="inline-alert">{aiError}</div>}

          {pendingProposals.length > 0 && (
            <div className="proposal-stack">
              {pendingProposals.map((proposal) => (
                <div key={proposal.id} className="proposal-card">
                  <div className="proposal-head">
                    <span className="pill pill-warn">Cần phê duyệt MCP</span>
                    <strong>
                      {proposal.server_id} / {proposal.tool_name}
                    </strong>
                  </div>
                  <p>{proposal.reason}</p>
                  <pre className="code-snippet">{proposal.arguments_json}</pre>
                  <div className="proposal-actions">
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      onClick={() => void approveMcpTool(proposal.id)}
                    >
                      Chấp thuận
                    </button>
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => void rejectMcpTool(proposal.id)}
                    >
                      Từ chối
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}

          <div className="cards-scroll">
            {cards.length === 0 ? (
              <p className="empty-state">
                Thẻ gợi ý coaching và câu trả lời Ask AI sẽ xuất hiện tại đây.
              </p>
            ) : (
              [...cards].reverse().map((card) => (
                <article key={card.id} className={`coach-card kind-${card.kind}`}>
                  <div className="coach-head">
                    <span className="pill">{cardKindLabel(card.kind)}</span>
                    <span className="tabular timestamp">
                      {formatDurationMs(card.created_at_ms)}
                    </span>
                  </div>
                  <h4>{card.title}</h4>
                  <p>{card.content}</p>
                </article>
              ))
            )}
          </div>

          {!compactMode && invocations.length > 0 && (
            <div className="mcp-audit">
              <h4>Nhật ký công cụ MCP ({invocations.length})</h4>
              <ul>
                {invocations.slice(-4).map((inv) => (
                  <li key={inv.id}>
                    <span>
                      {inv.server_id}/{inv.tool_name}
                    </span>
                    <span className="pill">{inv.status}</span>
                    {inv.result_summary && (
                      <span className="muted-text">{inv.result_summary}</span>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
