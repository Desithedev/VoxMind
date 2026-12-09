import { useEffect, useState } from "react";
import type { LanguageMode, SttMode, VietnameseLocalPipeline } from "../bindings";
import { useSessionStore } from "../stores/sessionStore";
import { useSettingsStore } from "../stores/settingsStore";
import { formatDateTime, formatDurationMs, meterPercent } from "../utils/format";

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
  const setActiveModelTab = useSettingsStore((s) => s.setActiveModelTab);

  const [title, setTitle] = useState("Cuộc họp mới");
  const [preCallBrief, setPreCallBrief] = useState("");
  const [sttMode, setSttMode] = useState<SttMode>(settings?.stt_mode ?? "local");
  const [languageMode, setLanguageMode] = useState<LanguageMode>(
    settings?.language_mode ?? "vietnamese",
  );
  const [viPipeline, setViPipeline] = useState<VietnameseLocalPipeline>(
    settings?.vi_pipeline ?? "mit_moonshine_streaming",
  );
  const [inputDeviceId, setInputDeviceId] = useState<string>(
    settings?.selected_input_device_id ?? "",
  );
  const [outputDeviceId, setOutputDeviceId] = useState<string>(
    settings?.selected_output_device_id ?? "",
  );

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

  const recoveredMeetings = session?.recovered_meetings ?? [];
  const needsLicenseAccept =
    sttMode === "local" &&
    viPipeline === "opt_in_non_commercial_zipformer_moonshine" &&
    !settings?.non_commercial_license_accepted;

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
                <option value="mit_moonshine_streaming">
                  MIT Moonshine Streaming (Thương mại)
                </option>
                <option value="mit_moonshine_plus_whisper_turbo">
                  MIT 2-Pass (Moonshine + Whisper Turbo)
                </option>
                <option value="opt_in_non_commercial_zipformer_moonshine">
                  Opt-In Phi thương mại (Zipformer)
                </option>
              </select>
            </label>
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
