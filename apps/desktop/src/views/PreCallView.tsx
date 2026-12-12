import { useEffect, useState } from "react";
import type { LanguageMode, SttMode, VietnameseLocalPipeline } from "../bindings";
import { useIntelligenceStore } from "../stores/intelligenceStore";
import { useSessionStore } from "../stores/sessionStore";
import { useSettingsStore } from "../stores/settingsStore";
import {
  formatDateTime,
  formatDurationMs,
  meterPercent,
  requiredModelIdsForConfig,
} from "../utils/format";

export function PreCallView() {
  const session = useSessionStore((s) => s.session);
  const audioDevices = useSessionStore((s) => s.audioDevices);
  const audioMeters = useSessionStore((s) => s.audioMeters);
  const previewActive = useSessionStore((s) => s.previewActive);
  const recentMeetings = useSessionStore((s) => s.recentMeetings);
  const busy = useSessionStore((s) => s.busy);

  const startMeeting = useSessionStore((s) => s.startMeeting);
  const refreshAudioDevices = useSessionStore((s) => s.refreshAudioDevices);
  const startAudioPreview = useSessionStore((s) => s.startAudioPreview);
  const stopAudioPreview = useSessionStore((s) => s.stopAudioPreview);
  const finalizeRecoveredMeeting = useSessionStore((s) => s.finalizeRecoveredMeeting);
  const dismissRecovery = useSessionStore((s) => s.dismissRecovery);
  const openMeetingDetail = useSessionStore((s) => s.openMeetingDetail);
  const setRoute = useSessionStore((s) => s.setRoute);

  const settings = useSettingsStore((s) => s.settings);
  const models = useSettingsStore((s) => s.models);
  const mcpServers = useSettingsStore((s) => s.mcpServers);
  const testingMcpServerId = useSettingsStore((s) => s.testingMcpServerId);
  const setActiveModelTab = useSettingsStore((s) => s.setActiveModelTab);
  const testMcpServer = useSettingsStore((s) => s.testMcpServer);

  const invocations = useIntelligenceStore((s) => s.invocations);
  const runningPreCallMcp = useIntelligenceStore((s) => s.runningPreCallMcp);
  const mcpError = useIntelligenceStore((s) => s.error);
  const runPreCallMcpTool = useIntelligenceStore((s) => s.runPreCallMcpTool);

  const [title, setTitle] = useState("Cuộc họp mới");
  const [preCallBrief, setPreCallBrief] = useState("");
  const [selectedMcpServerId, setSelectedMcpServerId] = useState("");
  const [selectedMcpToolName, setSelectedMcpToolName] = useState("");
  const [mcpArgsJson, setMcpArgsJson] = useState("{}");
  const [sttMode, setSttMode] = useState<SttMode>(settings?.stt_mode ?? "local");
  const [languageMode, setLanguageMode] = useState<LanguageMode>(
    settings?.language_mode ?? "vietnamese",
  );
  const [viPipeline, setViPipeline] = useState<VietnameseLocalPipeline>(
    settings?.vi_pipeline ?? "moonshine_base_vi",
  );
  const [inputDeviceId, setInputDeviceId] = useState<string>(
    settings?.selected_input_device_id ?? "",
  );
  const [outputDeviceId, setOutputDeviceId] = useState<string>(
    settings?.selected_output_device_id ?? "",
  );

  const enabledMcpServers = mcpServers.filter((srv) => srv.enabled);
  const activeMcpServer =
    enabledMcpServers.find((srv) => srv.id === selectedMcpServerId) ?? enabledMcpServers[0] ?? null;
  const availableMcpTools = (activeMcpServer?.tools ?? []).filter(
    (tool) => tool.effective_policy !== "disabled",
  );
  const preCallInvocations = invocations.filter((inv) => inv.origin === "pre_call");

  useEffect(() => {
    if (!settings) {
      return;
    }
    setSttMode(settings.stt_mode);
    setLanguageMode(settings.language_mode);
    setViPipeline(settings.vi_pipeline);
    setInputDeviceId(settings.selected_input_device_id ?? "");
    setOutputDeviceId(settings.selected_output_device_id ?? "");
  }, [settings]);

  useEffect(() => {
    if (!activeMcpServer) {
      return;
    }
    if (selectedMcpServerId !== activeMcpServer.id) {
      setSelectedMcpServerId(activeMcpServer.id);
    }
    if (
      availableMcpTools.length > 0 &&
      !availableMcpTools.some((t) => t.tool_name === selectedMcpToolName)
    ) {
      setSelectedMcpToolName(availableMcpTools[0].tool_name);
    }
  }, [activeMcpServer, availableMcpTools, selectedMcpServerId, selectedMcpToolName]);

  const handleRunPreCallMcp = async () => {
    if (!activeMcpServer) {
      return;
    }
    const toolName = selectedMcpToolName.trim();
    if (!toolName) {
      return;
    }
    const record = await runPreCallMcpTool({
      server_id: activeMcpServer.id,
      tool_name: toolName,
      arguments_json: mcpArgsJson.trim() || "{}",
    });
    if (record?.result_summary) {
      const snippet = `[MCP ${record.server_id}/${record.tool_name}]: ${record.result_summary}`;
      setPreCallBrief((prev) => (prev.trim() ? `${prev.trim()}\n\n${snippet}` : snippet));
    }
  };

  const recoveredMeetings = session?.recovered_meetings ?? [];
  const needsLicenseAccept =
    sttMode === "local" &&
    (viPipeline === "zipformer_vi_streaming" ||
      viPipeline === "opt_in_non_commercial_zipformer_moonshine") &&
    !settings?.non_commercial_license_accepted;

  const requiredLocalIds = requiredModelIdsForConfig(languageMode, viPipeline);
  const modelById = new Map(models.map((m) => [m.id, m]));
  const missingLocalModels = requiredLocalIds
    .filter((id) => !modelById.get(id)?.installed)
    .map((id) => ({
      id,
      name: modelById.get(id)?.display_name ?? id,
      isNonCommercial:
        modelById.get(id)?.is_non_commercial ?? id === "zipformer-30m-rnnt-streaming-6000h",
    }));
  const localModelsReady = missingLocalModels.length === 0;
  const hasCloudApiKey = Boolean(settings?.has_cloud_stt_api_key);
  const openModelManager = () => {
    const needsNonCommercialTab =
      missingLocalModels.some((m) => m.isNonCommercial) ||
      viPipeline === "zipformer_vi_streaming" ||
      viPipeline === "opt_in_non_commercial_zipformer_moonshine";
    setActiveModelTab(needsNonCommercialTab ? "non_commercial" : "mit");
    setRoute("settings");
  };

  const youLevel = meterPercent(audioMeters.you);
  const themLevel = meterPercent(audioMeters.them);

  const handleTogglePreview = async () => {
    if (previewActive) {
      await stopAudioPreview();
    } else {
      await startAudioPreview(inputDeviceId || null, outputDeviceId || null);
    }
  };

  const handleStartCall = async (ev: React.FormEvent) => {
    ev.preventDefault();
    await startMeeting({
      title: title.trim() || "Cuộc họp mới",
      pre_call_brief: preCallBrief.trim(),
      stt_mode: sttMode,
      language_mode: languageMode,
      vi_pipeline: viPipeline,
      non_commercial_license_accepted: null,
      input_device_id: inputDeviceId || null,
      output_device_id: outputDeviceId || null,
    });
  };

  return (
    <div className="view-stack">
      {recoveredMeetings.length > 0 && (
        <section className="card recovery-banner" aria-label="Phiên chưa hoàn tất">
          <div className="recovery-header">
            <div>
              <span className="pill pill-warn">Khôi phục sau sự cố</span>
              <h2>Phát hiện {recoveredMeetings.length} cuộc họp chưa được kết thúc đúng cách</h2>
              <p className="muted-text">
                Bản ghi transcript trước khi tắt đột ngột vẫn được lưu an toàn trong SQLite.
              </p>
            </div>
            <button
              type="button"
              className="btn btn-secondary"
              disabled={busy}
              onClick={() => void dismissRecovery()}
            >
              Bỏ qua tất cả
            </button>
          </div>
          <div className="recovery-list">
            {recoveredMeetings.map((item) => (
              <div key={item.id} className="recovery-item">
                <div>
                  <strong>{item.title}</strong>
                  <div className="meta-line">
                    <span>{formatDateTime(item.started_at)}</span>
                    <span>Thời lượng: {formatDurationMs(item.duration_ms)}</span>
                  </div>
                </div>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={busy}
                  onClick={() => void finalizeRecoveredMeeting(item.id)}
                >
                  Hoàn tất &amp; tạo tóm tắt
                </button>
              </div>
            ))}
          </div>
        </section>
      )}

      <div className="grid-two-wide">
        <form className="card form-card" onSubmit={(ev) => void handleStartCall(ev)}>
          <div className="section-header">
            <div>
              <h2>Chuẩn bị cuộc họp</h2>
              <p className="muted-text">
                Cung cấp ngữ cảnh trước cuộc gọi để AI coaching sát thực tế và đúng mục tiêu.
              </p>
            </div>
          </div>

          <label className="field">
            <span>Tiêu đề cuộc họp</span>
            <input
              type="text"
              value={title}
              onChange={(ev) => setTitle(ev.target.value)}
              placeholder="Ví dụ: Đánh giá hợp đồng Q4 với Acme"
            />
          </label>

          <label className="field">
            <span>Bối cảnh &amp; Mục tiêu (Pre-call Brief)</span>
            <textarea
              rows={4}
              value={preCallBrief}
              onChange={(ev) => setPreCallBrief(ev.target.value)}
              placeholder="Mục tiêu chính, đối tác tham gia, các điểm cần chốt hoặc cảnh giác..."
            />
          </label>

          <div className="precall-mcp-panel" aria-label="Tra cứu MCP trước cuộc họp">
            <div className="section-header">
              <div>
                <h3>Kéo ngữ cảnh từ MCP (Pre-Call)</h3>
                <p className="muted-text">
                  Truy vấn nhanh CRM, Notion hoặc GitHub qua MCP để nạp trực tiếp vào Pre-call Brief.
                </p>
              </div>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => setRoute("settings")}
              >
                Cấu hình MCP
              </button>
            </div>

            {enabledMcpServers.length === 0 ? (
              <p className="muted-text">
                Chưa có máy chủ MCP nào được bật. Thêm máy chủ MCP trong Cài đặt để kéo dữ liệu trước
                cuộc gọi.
              </p>
            ) : (
              <>
                <div className="grid-three">
                  <label className="field">
                    <span>Máy chủ MCP</span>
                    <select
                      aria-label="Máy chủ MCP Pre-Call"
                      value={activeMcpServer?.id ?? ""}
                      onChange={(ev) => {
                        setSelectedMcpServerId(ev.target.value);
                        setSelectedMcpToolName("");
                      }}
                    >
                      {enabledMcpServers.map((srv) => (
                        <option key={srv.id} value={srv.id}>
                          {srv.name} ({srv.id})
                        </option>
                      ))}
                    </select>
                  </label>

                  <label className="field">
                    <span>Công cụ MCP</span>
                    {availableMcpTools.length > 0 ? (
                      <select
                        aria-label="Công cụ MCP Pre-Call"
                        value={selectedMcpToolName}
                        onChange={(ev) => setSelectedMcpToolName(ev.target.value)}
                      >
                        {availableMcpTools.map((tool) => (
                          <option key={tool.tool_name} value={tool.tool_name}>
                            {tool.tool_name}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <input
                        type="text"
                        aria-label="Tên công cụ MCP Pre-Call"
                        value={selectedMcpToolName}
                        onChange={(ev) => setSelectedMcpToolName(ev.target.value)}
                        placeholder="Ví dụ: lookup_account"
                      />
                    )}
                  </label>

                  <label className="field">
                    <span>Tham số JSON</span>
                    <input
                      type="text"
                      aria-label="Tham số JSON MCP Pre-Call"
                      value={mcpArgsJson}
                      onChange={(ev) => setMcpArgsJson(ev.target.value)}
                      placeholder='{"query":"Acme"}'
                    />
                  </label>
                </div>

                {mcpError && <div className="inline-alert">{mcpError}</div>}

                <div className="form-actions">
                  {activeMcpServer && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={testingMcpServerId === activeMcpServer.id}
                      onClick={() => void testMcpServer(activeMcpServer.id)}
                    >
                      {testingMcpServerId === activeMcpServer.id
                        ? "Đang tải công cụ..."
                        : "Tải danh sách công cụ"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={runningPreCallMcp || !activeMcpServer || !selectedMcpToolName.trim()}
                    onClick={() => void handleRunPreCallMcp()}
                  >
                    {runningPreCallMcp ? "Đang truy vấn MCP..." : "Chạy MCP & nạp vào Brief"}
                  </button>
                </div>

                {preCallInvocations.length > 0 && (
                  <div className="mcp-result-list">
                    {preCallInvocations.slice(-3).map((inv) => (
                      <div key={inv.id} className="mcp-result-card">
                        <div className="meta-line">
                          <strong>
                            {inv.server_id}/{inv.tool_name}
                          </strong>
                          <span className="pill pill-ok">{inv.status}</span>
                        </div>
                        {inv.result_summary && <span>{inv.result_summary}</span>}
                      </div>
                    ))}
                  </div>
                )}
              </>
            )}
          </div>

          <div className="grid-three">
            <label className="field">
              <span>Chế độ STT</span>
              <select
                value={sttMode}
                onChange={(ev) => setSttMode(ev.target.value as SttMode)}
              >
                <option value="local">Local trên máy (Offline)</option>
                <option value="cloud_ws">Cloud WebSocket</option>
              </select>
            </label>

            <label className="field">
              <span>Ngôn ngữ nói</span>
              <select
                value={languageMode}
                onChange={(ev) => setLanguageMode(ev.target.value as LanguageMode)}
              >
                <option value="vietnamese">Tiếng Việt</option>
                <option value="english">English</option>
                <option value="bilingual">Song ngữ (VI + EN)</option>
              </select>
            </label>

            <label className="field">
              <span>Pipeline Tiếng Việt (Local)</span>
              <select
                value={viPipeline}
                disabled={sttMode !== "local"}
                onChange={(ev) => setViPipeline(ev.target.value as VietnameseLocalPipeline)}
              >
                <option value="moonshine_base_vi">
                  Mặc định: Moonshine Base (Vietnamese)
                </option>
                <option value="zipformer_vi_streaming">
                  Streaming realtime: Zipformer Vietnamese (6000h)
                </option>
                <option value="opt_in_non_commercial_zipformer_moonshine">
                  2-Pass Tiếng Việt: Zipformer + Moonshine Base
                </option>
                <option value="mit_moonshine_streaming">
                  MIT: Whisper Small (Tiếng Việt)
                </option>
                <option value="mit_moonshine_plus_whisper_turbo">
                  MIT 2-Pass: Whisper Small + Whisper Turbo
                </option>
              </select>
            </label>
          </div>

          <div
            className={`readiness-box ${
              sttMode === "cloud_ws"
                ? hasCloudApiKey
                  ? "readiness-ok"
                  : "readiness-warn"
                : localModelsReady
                  ? "readiness-ok"
                  : "readiness-warn"
            }`}
            aria-label="Trạng thái sẵn sàng STT"
          >
            {sttMode === "local" ? (
              <>
                <div className="readiness-details">
                  <div className="meta-line">
                    <span className={`pill ${localModelsReady ? "pill-ok" : "pill-warn"}`}>
                      {localModelsReady ? "Local STT sẵn sàng" : "Thiếu mô hình Local"}
                    </span>
                    <span>Yêu cầu: {requiredLocalIds.join(", ")}</span>
                  </div>
                  {!localModelsReady && (
                    <span>
                      Chưa cài đặt: {missingLocalModels.map((m) => m.name).join(", ")}.
                    </span>
                  )}
                </div>
                {!localModelsReady && (
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={openModelManager}
                  >
                    Mở Quản lý mô hình
                  </button>
                )}
              </>
            ) : (
              <>
                <div className="readiness-details">
                  <div className="meta-line">
                    <span className={`pill ${hasCloudApiKey ? "pill-ok" : "pill-warn"}`}>
                      {hasCloudApiKey ? "Cloud WS sẵn sàng" : "Thiếu Cloud STT API Key"}
                    </span>
                    <span className={`pill ${localModelsReady ? "pill-ok" : "pill-warn"}`}>
                      {localModelsReady
                        ? "Auto-Fallback Local sẵn sàng"
                        : "Auto-Fallback Local chưa đủ mô hình"}
                    </span>
                  </div>
                  <span>
                    {hasCloudApiKey
                      ? "Tự động chuyển sang Local STT nếu kết nối Cloud WebSocket gián đoạn quá 5 giây."
                      : "Cần lưu Cloud STT API Key trong Cài đặt trước khi khởi chạy chế độ Cloud WS."}
                  </span>
                </div>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  onClick={openModelManager}
                >
                  {hasCloudApiKey ? "Quản lý mô hình dự phòng" : "Cấu hình Cloud STT"}
                </button>
              </>
            )}
          </div>

          {needsLicenseAccept && (
            <div className="inline-alert">
              <span>
                Pipeline Zipformer yêu cầu xác nhận điều khoản phi thương mại trước khi khởi chạy.
              </span>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => {
                  setActiveModelTab("non_commercial");
                  setRoute("settings");
                }}
              >
                Mở Cài đặt mô hình
              </button>
            </div>
          )}

          <div className="form-actions">
            <button
              type="submit"
              className="btn btn-primary btn-lg"
              disabled={busy || needsLicenseAccept}
            >
              {busy ? "Đang khởi tạo..." : "Bắt đầu ghi & Trợ lý trực tiếp"}
            </button>
          </div>
        </form>

        <section className="card device-card">
          <div className="section-header">
            <div>
              <h2>Âm thanh 2 kênh (Bạn &amp; Họ)</h2>
              <p className="muted-text">
                Tách riêng micro của bạn và âm thanh hệ thống của đối phương để chống nhiễu chéo.
              </p>
            </div>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => void refreshAudioDevices()}
            >
              Làm mới
            </button>
          </div>

          <label className="field">
            <span>Micro của bạn (Kênh Bạn)</span>
            <select
              value={inputDeviceId}
              onChange={(ev) => setInputDeviceId(ev.target.value)}
            >
              <option value="">Mặc định hệ thống (OS Default Mic)</option>
              {audioDevices.inputs.map((dev) => (
                <option key={dev.id} value={dev.id}>
                  {dev.name} ({dev.sample_rate}Hz)
                  {dev.is_default ? " [Mặc định]" : ""}
                </option>
              ))}
            </select>
          </label>

          <label className="field">
            <span>Loa / Tai nghe nhận loopback (Kênh Họ)</span>
            <select
              value={outputDeviceId}
              onChange={(ev) => setOutputDeviceId(ev.target.value)}
            >
              <option value="">Mặc định hệ thống (OS Default Loopback)</option>
              {audioDevices.outputs.map((dev) => (
                <option key={dev.id} value={dev.id}>
                  {dev.name} ({dev.sample_rate}Hz)
                  {dev.is_default ? " [Mặc định]" : ""}
                </option>
              ))}
            </select>
          </label>

          <div className="meter-group">
            <div className="meter-row">
              <div className="meter-label">
                <span className="channel-dot channel-you" />
                <span>Bạn (Mic)</span>
                <span className="tabular">{youLevel}%</span>
              </div>
              <div className="meter-track">
                <div className="meter-fill meter-you" style={{ width: `${youLevel}%` }} />
              </div>
            </div>

            <div className="meter-row">
              <div className="meter-label">
                <span className="channel-dot channel-them" />
                <span>Họ (Loopback)</span>
                <span className="tabular">{themLevel}%</span>
              </div>
              <div className="meter-track">
                <div className="meter-fill meter-them" style={{ width: `${themLevel}%` }} />
              </div>
            </div>
          </div>

          <div className="device-footer">
            <button
              type="button"
              className={`btn ${previewActive ? "btn-danger" : "btn-secondary"}`}
              onClick={() => void handleTogglePreview()}
            >
              {previewActive ? "Dừng kiểm tra âm thanh" : "Kiểm tra tín hiệu âm thanh"}
            </button>
            <span className="muted-text">
              {settings?.headphone_mode
                ? "Chế độ tai nghe: đang bật"
                : settings?.aec_enabled
                  ? "Khử vang AEC: đang bật"
                  : "AEC: tắt"}
            </span>
          </div>
        </section>
      </div>

      {recentMeetings.length > 0 && (
        <section className="card">
          <div className="section-header">
            <h3>Cuộc họp gần đây</h3>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={() => setRoute("history")}
            >
              Xem tất cả lịch sử
            </button>
          </div>
          <div className="recent-grid">
            {recentMeetings.slice(0, 4).map((meeting) => (
              <button
                key={meeting.id}
                type="button"
                className="recent-item"
                onClick={() => void openMeetingDetail(meeting.id)}
              >
                <div className="recent-title">{meeting.title}</div>
                <div className="meta-line">
                  <span>{formatDateTime(meeting.started_at)}</span>
                  <span className="tabular">{formatDurationMs(meeting.duration_ms)}</span>
                </div>
              </button>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
