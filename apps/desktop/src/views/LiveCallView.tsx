import { useEffect, useRef, useState } from "react";
import type { CoachingCardKind, LanguageMode } from "../bindings";
import { useIntelligenceStore } from "../stores/intelligenceStore";
import { useSessionStore } from "../stores/sessionStore";
import { useTranscriptStore } from "../stores/transcriptStore";
import {
  formatDurationMs,
  mcpOriginLabel,
  meterPercent,
  sessionStateLabel,
  speakerLabel,
  sttModeBadgeLabel,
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

  const liveMetrics = useIntelligenceStore((s) => s.metrics);
  const cards = useIntelligenceStore((s) => s.cards);
  const pendingProposals = useIntelligenceStore((s) => s.pendingProposals);
  const invocations = useIntelligenceStore((s) => s.invocations);
  const askAiTurnState = useIntelligenceStore((s) => s.askAiTurnState);
  const askingAi = useIntelligenceStore((s) => s.askingAi);
  const resolvingProposalId = useIntelligenceStore((s) => s.resolvingProposalId);
  const aiError = useIntelligenceStore((s) => s.error);
  const askAiNow = useIntelligenceStore((s) => s.askAiNow);
  const approveMcpTool = useIntelligenceStore((s) => s.approveMcpTool);
  const rejectMcpTool = useIntelligenceStore((s) => s.rejectMcpTool);

  const [question, setQuestion] = useState("");
  const transcriptEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    transcriptEndRef.current?.scrollIntoView?.({ behavior: "smooth", block: "end" });
  }, [segments]);

  const metrics = liveMetrics ?? session?.metrics ?? null;
  const isPaused = session?.state === "paused";
  const isFinalizing = session?.state === "finalizing";
  const activeSttLabel = sttModeBadgeLabel(session?.stt_mode, session?.fallback_notice);
  const sttPillClass =
    activeSttLabel === "Cloud WS"
      ? "pill-info"
      : activeSttLabel === "Local (Fallback)"
        ? "pill-warn"
        : "";
  const hasTalkDuration =
    metrics !== null && metrics.you_talk_ms + metrics.them_talk_ms > 0;
  const youTalkRatioPct =
    hasTalkDuration && metrics.you_ratio !== null && Number.isFinite(metrics.you_ratio)
      ? Math.round(metrics.you_ratio * 100)
      : 0;
  const themTalkRatioPct = hasTalkDuration ? Math.max(0, 100 - youTalkRatioPct) : 0;

  const isAwaitingApproval = askAiTurnState?.state === "awaiting_tool_approval";
  const awaitingProposalId =
    askAiTurnState?.state === "awaiting_tool_approval"
      ? askAiTurnState.pending_proposal_id
      : null;

  const invocationById = new Map(invocations.map((inv) => [inv.id, inv]));

  const handleAskAi = async (ev: React.FormEvent) => {
    ev.preventDefault();
    const submitted = question.trim();
    if (!submitted) {
      return;
    }
    const outcome = await askAiNow(submitted);
    if (outcome) {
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
            <div className="meta-line">
              <h2 className="live-title">{session?.active_title ?? "Cuộc họp trực tiếp"}</h2>
              <span className={`pill ${sttPillClass}`} aria-label="Trạng thái động cơ STT">
                {activeSttLabel}
              </span>
            </div>
            {!compactMode && (
              <div className="meta-line">
                <span>Chế độ: {activeSttLabel}</span>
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
            aria-pressed={compactMode}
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

      {metrics &&
        (compactMode ? (
          <section
            className="card compact-metrics-bar"
            aria-label="Chỉ số cuộc họp thu gọn"
          >
            <span className="tabular">
              Bạn {youTalkRatioPct}% / Họ {themTalkRatioPct}%
            </span>
            <span className="tabular">
              WPM: {Math.round(metrics.you_wpm)}/{Math.round(metrics.them_wpm)}
            </span>
            <span className="tabular">Ngắt lời: {metrics.overlap_count}</span>
            {metrics.monologue_alert_active && (
              <span className="pill pill-warn" role="status">
                Cảnh báo độc thoại ({Math.round(metrics.current_monologue_secs)}s)
              </span>
            )}
          </section>
        ) : (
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
              <div className="meta-line">
                <strong className={`tabular ${metrics.monologue_alert_active ? "text-warn" : ""}`}>
                  {Math.round(metrics.current_monologue_secs)}s
                </strong>
                {metrics.monologue_alert_active && (
                  <span className="pill pill-warn" role="status">
                    Cảnh báo độc thoại
                  </span>
                )}
              </div>
            </div>
          </section>
        ))}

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
              <span
                className={`pill ${isAwaitingApproval ? "pill-warn" : ""}`}
                role="status"
              >
                {askAiTurnState.state === "streaming"
                  ? "Đang suy luận..."
                  : askAiTurnState.state === "awaiting_tool_approval"
                    ? "Chờ duyệt công cụ MCP"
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
              disabled={isAwaitingApproval}
              placeholder={
                isAwaitingApproval
                  ? "Đang chờ phê duyệt công cụ MCP để hoàn tất lượt Ask AI..."
                  : "Hỏi AI ngay (ví dụ: Tóm tắt yêu cầu giá của đối tác)..."
              }
            />
            <button
              type="submit"
              className="btn btn-primary"
              disabled={askingAi || isAwaitingApproval}
            >
              {isAwaitingApproval
                ? "Chờ duyệt..."
                : askingAi
                  ? "Đang hỏi..."
                  : "Ask AI"}
            </button>
          </form>

          {isAwaitingApproval && (
            <div className="awaiting-banner" role="status">
              Ask AI đang tạm dừng chờ bạn phê duyệt đề xuất MCP
              {awaitingProposalId ? ` (${awaitingProposalId})` : ""} bên dưới để tiếp tục trả lời.
            </div>
          )}

          {aiError && <div className="inline-alert">{aiError}</div>}

          {pendingProposals.length > 0 && (
            <div className="proposal-stack" aria-label="Hàng đợi phê duyệt MCP">
              {pendingProposals.map((proposal) => {
                const isBusyProposal = resolvingProposalId === proposal.id;
                return (
                  <div key={proposal.id} className="proposal-card">
                    <div className="proposal-head">
                      <div className="meta-line">
                        <span className="pill pill-warn">Cần phê duyệt MCP</span>
                        <span className={`origin-badge origin-${proposal.origin}`}>
                          {mcpOriginLabel(proposal.origin)}
                        </span>
                      </div>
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
                        disabled={isBusyProposal}
                        onClick={() => void approveMcpTool(proposal.id)}
                      >
                        {isBusyProposal ? "Đang xử lý..." : "Chấp thuận"}
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={isBusyProposal}
                        onClick={() => void rejectMcpTool(proposal.id)}
                      >
                        Từ chối
                      </button>
                    </div>
                  </div>
                );
              })}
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
                  {card.source_mcp_invocation_ids.length > 0 && (
                    <div className="provenance-row" aria-label="Nguồn dữ liệu MCP">
                      {card.source_mcp_invocation_ids.map((invId) => {
                        const matched = invocationById.get(invId);
                        const label = matched
                          ? `Nguồn MCP: ${matched.server_id}/${matched.tool_name}`
                          : `Nguồn MCP: ${invId}`;
                        return (
                          <span
                            key={invId}
                            className="provenance-badge"
                            title={matched?.result_summary ?? invId}
                          >
                            {label}
                          </span>
                        );
                      })}
                    </div>
                  )}
                </article>
              ))
            )}
          </div>

          {invocations.length > 0 && (
            <div className="mcp-audit" aria-label="Kết quả công cụ MCP">
              <h4>Kết quả MCP ({invocations.length})</h4>
              <div className="mcp-result-list">
                {[...invocations]
                  .reverse()
                  .slice(0, compactMode ? 2 : 6)
                  .map((inv) => (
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
                        <div className="meta-line">
                          <span
                            className={`pill ${
                              inv.status === "completed"
                                ? "pill-ok"
                                : inv.status === "rejected" || inv.status === "failed"
                                  ? "pill-warn"
                                  : ""
                            }`}
                          >
                            {inv.status}
                          </span>
                          <span className="tabular">{inv.duration_ms}ms</span>
                        </div>
                      </div>
                      {inv.result_summary && (
                        <p className="muted-text">{inv.result_summary}</p>
                      )}
                    </article>
                  ))}
              </div>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
