import { useEffect, useState } from "react";
import type {
  AppSettingsDto,
  CloudSttProviderKind,
  LanguageMode,
  LlmProviderKindDto,
  SttMode,
  VietnameseLocalPipeline,
} from "../bindings";
import { useSessionStore } from "../stores/sessionStore";
import { useSettingsStore } from "../stores/settingsStore";
import { formatBytes } from "../utils/format";

export function SettingsView() {
  const audioDevices = useSessionStore((s) => s.audioDevices);

  const settings = useSettingsStore((s) => s.settings);
  const models = useSettingsStore((s) => s.models);
  const webhooks = useSettingsStore((s) => s.webhooks);
  const downloadProgress = useSettingsStore((s) => s.downloadProgress);
  const activeModelTab = useSettingsStore((s) => s.activeModelTab);
  const downloadingModelId = useSettingsStore((s) => s.downloadingModelId);
  const saving = useSettingsStore((s) => s.saving);
  const error = useSettingsStore((s) => s.error);

  const saveSettings = useSettingsStore((s) => s.saveSettings);
  const setActiveModelTab = useSettingsStore((s) => s.setActiveModelTab);
  const acceptNonCommercialLicense = useSettingsStore((s) => s.acceptNonCommercialLicense);
  const downloadModel = useSettingsStore((s) => s.downloadModel);
  const upsertWebhook = useSettingsStore((s) => s.upsertWebhook);
  const deleteWebhook = useSettingsStore((s) => s.deleteWebhook);

  const [draft, setDraft] = useState<AppSettingsDto | null>(settings);
  // Transient write-only API key inputs kept locally and cleared right after IPC save.
  const [fastApiKey, setFastApiKey] = useState("");
  const [strongApiKey, setStrongApiKey] = useState("");
  const [cloudSttApiKey, setCloudSttApiKey] = useState("");
  const [clearFastKey, setClearFastKey] = useState(false);
  const [clearStrongKey, setClearStrongKey] = useState(false);
  const [clearCloudKey, setClearCloudKey] = useState(false);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);

  const [whName, setWhName] = useState("");
  const [whPlatform, setWhPlatform] = useState("n8n");
  const [whUrl, setWhUrl] = useState("");
  const [whSecret, setWhSecret] = useState("");
  const [whAutoSend, setWhAutoSend] = useState(true);

  useEffect(() => {
    if (settings) {
      setDraft(structuredClone(settings));
    }
  }, [settings]);

  if (!draft) {
    return (
      <section className="card">
        <p className="muted-text">Đang tải cài đặt ứng dụng...</p>
      </section>
    );
  }

  const filteredModels = models.filter((m) =>
    activeModelTab === "mit" ? !m.is_non_commercial : m.is_non_commercial,
  );

  const handleSaveSettings = async (ev: React.FormEvent) => {
    ev.preventDefault();
    setSavedNotice(null);
    const saved = await saveSettings({
      settings: draft,
      fast_llm_api_key: clearFastKey ? "" : fastApiKey.trim() || null,
      strong_llm_api_key: clearStrongKey ? "" : strongApiKey.trim() || null,
      cloud_stt_api_key: clearCloudKey ? "" : cloudSttApiKey.trim() || null,
    });
    if (saved) {
      setFastApiKey("");
      setStrongApiKey("");
      setCloudSttApiKey("");
      setClearFastKey(false);
      setClearStrongKey(false);
      setClearCloudKey(false);
      setSavedNotice("Đã lưu cài đặt (khóa bí mật được lưu trong OS Credential Manager).");
    }
  };

  const handleAddWebhook = async (ev: React.FormEvent) => {
    ev.preventDefault();
    const trimmedUrl = whUrl.trim();
    if (!trimmedUrl) {
      return;
    }
    const slug = (whName.trim() || whPlatform).toLowerCase().replace(/[^a-z0-9]+/g, "_");
    const id = `wh_${slug}_${Date.now()}`;
    const result = await upsertWebhook({
      id,
      name: whName.trim() || whPlatform.toUpperCase(),
      platform: whPlatform,
      url: trimmedUrl,
      secret_ref: `webhook_${id}`,
      enabled: true,
      auto_send_on_complete: whAutoSend,
      secret: whSecret.trim() || null,
    });
    if (result) {
      setWhName("");
      setWhUrl("");
      setWhSecret("");
    }
  };

  return (
    <div className="view-stack">
      {error && <div className="inline-alert">{error}</div>}
      {savedNotice && <div className="card success-banner">{savedNotice}</div>}

      <form className="view-stack" onSubmit={(ev) => void handleSaveSettings(ev)}>
        <section className="card">
          <div className="section-header">
            <div>
              <h2>Âm thanh, DSP &amp; Thư mục dữ liệu</h2>
              <p className="muted-text">
                Khử vang AEC cho loa ngoài hoặc bật Chế độ tai nghe để tối ưu chất lượng mic.
              </p>
            </div>
            <button type="submit" className="btn btn-primary" disabled={saving}>
              {saving ? "Đang lưu..." : "Lưu cài đặt"}
            </button>
          </div>

          <div className="checkbox-grid">
            <label className="check-item">
              <input
                type="checkbox"
                checked={draft.aec_enabled}
                onChange={(ev) =>
                  setDraft({ ...draft, aec_enabled: ev.target.checked })
                }
              />
              <span>Khử vang thích ứng (AEC)</span>
            </label>
            <label className="check-item">
              <input
                type="checkbox"
                checked={draft.headphone_mode}
                onChange={(ev) =>
                  setDraft({ ...draft, headphone_mode: ev.target.checked })
                }
              />
              <span>Chế độ tai nghe (Headphone Mode)</span>
            </label>
            <label className="check-item">
              <input
                type="checkbox"
                checked={draft.noise_suppression}
                onChange={(ev) =>
                  setDraft({ ...draft, noise_suppression: ev.target.checked })
                }
              />
              <span>Lọc nhiễu nền (NS)</span>
            </label>
            <label className="check-item">
              <input
                type="checkbox"
                checked={draft.agc_enabled}
                onChange={(ev) =>
                  setDraft({ ...draft, agc_enabled: ev.target.checked })
                }
              />
              <span>Cân bằng âm lượng (AGC)</span>
            </label>
            <label className="check-item">
              <input
                type="checkbox"
                checked={draft.record_audio_wav}
                onChange={(ev) =>
                  setDraft({ ...draft, record_audio_wav: ev.target.checked })
                }
              />
              <span>Ghi file WAV stereo 48kHz (L=Bạn, R=Họ)</span>
            </label>
          </div>

          <div className="grid-two-wide">
            <label className="field">
              <span>Micro mặc định</span>
              <select
                value={draft.selected_input_device_id ?? ""}
                onChange={(ev) =>
                  setDraft({
                    ...draft,
                    selected_input_device_id: ev.target.value || null,
                  })
                }
              >
                <option value="">Mặc định hệ thống</option>
                {audioDevices.inputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    {d.name}
                  </option>
                ))}
              </select>
            </label>

            <label className="field">
              <span>Loa loopback mặc định</span>
              <select
                value={draft.selected_output_device_id ?? ""}
                onChange={(ev) =>
                  setDraft({
                    ...draft,
                    selected_output_device_id: ev.target.value || null,
                  })
                }
              >
                <option value="">Mặc định hệ thống</option>
                {audioDevices.outputs.map((d) => (
                  <option key={d.id} value={d.id}>
                    {d.name}
                  </option>
                ))}
              </select>
            </label>

            <label className="field">
              <span>Thư mục mô hình Local STT</span>
              <input
                type="text"
                value={draft.models_dir}
                onChange={(ev) => setDraft({ ...draft, models_dir: ev.target.value })}
              />
            </label>

            <label className="field">
              <span>Thư mục xuất Markdown mặc định</span>
              <input
                type="text"
                value={draft.export_dir}
                onChange={(ev) => setDraft({ ...draft, export_dir: ev.target.value })}
              />
            </label>
          </div>
        </section>

        <section className="card">
          <h3>Cấu hình STT &amp; Hybrid LLM (Fast + Strong)</h3>
          <div className="grid-three">
            <label className="field">
              <span>STT mặc định</span>
              <select
                value={draft.stt_mode}
                onChange={(ev) =>
                  setDraft({ ...draft, stt_mode: ev.target.value as SttMode })
                }
              >
                <option value="local">Local (Offline)</option>
                <option value="cloud_ws">Cloud WebSocket</option>
              </select>
            </label>

            <label className="field">
              <span>Nhà cung cấp Cloud STT</span>
              <select
                value={draft.cloud_stt_provider}
                onChange={(ev) =>
                  setDraft({
                    ...draft,
                    cloud_stt_provider: ev.target.value as CloudSttProviderKind,
                  })
                }
              >
                <option value="deepgram_nova">Deepgram Nova</option>
                <option value="speechmatics">Speechmatics</option>
                <option value="open_ai_realtime">OpenAI Realtime</option>
              </select>
            </label>

            <label className="field">
              <span>Pipeline Tiếng Việt</span>
              <select
                value={draft.vi_pipeline}
                onChange={(ev) =>
                  setDraft({
                    ...draft,
                    vi_pipeline: ev.target.value as VietnameseLocalPipeline,
                  })
                }
              >
                <option value="mit_moonshine_streaming">MIT Moonshine Streaming</option>
                <option value="mit_moonshine_plus_whisper_turbo">
                  MIT Moonshine + Whisper Turbo
                </option>
                <option value="opt_in_non_commercial_zipformer_moonshine">
                  Opt-In Zipformer + Moonshine
                </option>
              </select>
            </label>
          </div>

          <div className="grid-two-wide">
            <label className="field">
              <span>Ngôn ngữ mặc định</span>
              <select
                value={draft.language_mode}
                onChange={(ev) =>
                  setDraft({
                    ...draft,
                    language_mode: ev.target.value as LanguageMode,
                  })
                }
              >
                <option value="vietnamese">Tiếng Việt</option>
                <option value="english">English</option>
                <option value="bilingual">Song ngữ</option>
              </select>
            </label>

            <div className="field">
              <span>
                Cloud STT API Key{" "}
                <strong className="pill">
                  {draft.has_cloud_stt_api_key ? "Đã lưu trong Keyring" : "Chưa có"}
                </strong>
              </span>
              <div className="secret-row">
                <input
                  type="password"
                  autoComplete="off"
                  value={cloudSttApiKey}
                  onChange={(ev) => {
                    setCloudSttApiKey(ev.target.value);
                    setClearCloudKey(false);
                  }}
                  placeholder="Nhập khóa mới để cập nhật (không hiển thị lại)"
                />
                {draft.has_cloud_stt_api_key && (
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    onClick={() => {
                      setClearCloudKey(!clearCloudKey);
                      setCloudSttApiKey("");
                    }}
                  >
                    {clearCloudKey ? "Hủy xóa" : "Xóa khóa"}
                  </button>
                )}
              </div>
            </div>
          </div>

          <div className="grid-two-wide">
            <div className="subcard">
              <div className="section-header">
                <h4>Fast LLM (Live Coaching &amp; Ask AI)</h4>
                <span className="pill">
                  {draft.fast_llm.has_api_key ? "Có API Key" : "Chưa có Key"}
                </span>
              </div>
              <label className="field">
                <span>Dialect</span>
                <select
                  value={draft.fast_llm.provider}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      fast_llm: {
                        ...draft.fast_llm,
                        provider: ev.target.value as LlmProviderKindDto,
                      },
                    })
                  }
                >
                  <option value="open_ai_compatible">OpenAI-compatible / Ollama / Groq</option>
                  <option value="anthropic_native">Anthropic Native</option>
                </select>
              </label>
              <label className="field">
                <span>Base URL</span>
                <input
                  type="text"
                  value={draft.fast_llm.base_url}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      fast_llm: { ...draft.fast_llm, base_url: ev.target.value },
                    })
                  }
                />
              </label>
              <label className="field">
                <span>Model</span>
                <input
                  type="text"
                  value={draft.fast_llm.model}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      fast_llm: { ...draft.fast_llm, model: ev.target.value },
                    })
                  }
                />
              </label>
              <div className="field">
                <span>Fast LLM API Key (OS Keyring)</span>
                <div className="secret-row">
                  <input
                    type="password"
                    autoComplete="off"
                    value={fastApiKey}
                    onChange={(ev) => {
                      setFastApiKey(ev.target.value);
                      setClearFastKey(false);
                    }}
                    placeholder="Để trống nếu giữ nguyên khóa hiện tại"
                  />
                  {draft.fast_llm.has_api_key && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => {
                        setClearFastKey(!clearFastKey);
                        setFastApiKey("");
                      }}
                    >
                      {clearFastKey ? "Hủy xóa" : "Xóa"}
                    </button>
                  )}
                </div>
              </div>
            </div>

            <div className="subcard">
              <div className="section-header">
                <h4>Strong LLM (Tóm tắt 3 phần sau cuộc gọi)</h4>
                <span className="pill">
                  {draft.strong_llm.has_api_key ? "Có API Key" : "Chưa có Key"}
                </span>
              </div>
              <label className="field">
                <span>Dialect</span>
                <select
                  value={draft.strong_llm.provider}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      strong_llm: {
                        ...draft.strong_llm,
                        provider: ev.target.value as LlmProviderKindDto,
                      },
                    })
                  }
                >
                  <option value="anthropic_native">Anthropic Native</option>
                  <option value="open_ai_compatible">OpenAI-compatible / Local</option>
                </select>
              </label>
              <label className="field">
                <span>Base URL</span>
                <input
                  type="text"
                  value={draft.strong_llm.base_url}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      strong_llm: { ...draft.strong_llm, base_url: ev.target.value },
                    })
                  }
                />
              </label>
              <label className="field">
                <span>Model</span>
                <input
                  type="text"
                  value={draft.strong_llm.model}
                  onChange={(ev) =>
                    setDraft({
                      ...draft,
                      strong_llm: { ...draft.strong_llm, model: ev.target.value },
                    })
                  }
                />
              </label>
              <div className="field">
                <span>Strong LLM API Key (OS Keyring)</span>
                <div className="secret-row">
                  <input
                    type="password"
                    autoComplete="off"
                    value={strongApiKey}
                    onChange={(ev) => {
                      setStrongApiKey(ev.target.value);
                      setClearStrongKey(false);
                    }}
                    placeholder="Để trống nếu giữ nguyên khóa hiện tại"
                  />
                  {draft.strong_llm.has_api_key && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => {
                        setClearStrongKey(!clearStrongKey);
                        setStrongApiKey("");
                      }}
                    >
                      {clearStrongKey ? "Hủy xóa" : "Xóa"}
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>
        </section>
      </form>

      <section className="card">
        <div className="section-header">
          <div>
            <h3>Quản lý Mô hình Local STT</h3>
            <p className="muted-text">
              Phân tách rõ mô hình mặc định MIT thương mại và mô hình Opt-In phi thương mại.
            </p>
          </div>
          <div className="segmented" role="tablist" aria-label="Phân loại giấy phép mô hình">
            <button
              type="button"
              role="tab"
              aria-selected={activeModelTab === "mit"}
              className={`seg-btn ${activeModelTab === "mit" ? "active" : ""}`}
              onClick={() => setActiveModelTab("mit")}
            >
              MIT Thương mại (Mặc định)
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeModelTab === "non_commercial"}
              className={`seg-btn ${activeModelTab === "non_commercial" ? "active" : ""}`}
              onClick={() => setActiveModelTab("non_commercial")}
            >
              Opt-In Phi thương mại
            </button>
          </div>
        </div>

        {activeModelTab === "non_commercial" && (
          <div className="license-gate">
            <div>
              <strong>Cảnh báo giấy phép phi thương mại (CC-BY-NC-ND-4.0 / Moonshine Community)</strong>
              <p className="muted-text">
                Các mô hình trong tab này chỉ được phép tải và sử dụng cho mục đích nghiên cứu,
                cá nhân hoặc tổ chức đáp ứng giới hạn phi thương mại của tác giả gốc.
              </p>
            </div>
            <label className="check-item">
              <input
                type="checkbox"
                checked={settings?.non_commercial_license_accepted ?? false}
                disabled={saving}
                onChange={(ev) => void acceptNonCommercialLicense(ev.target.checked)}
              />
              <span>Tôi hiểu và chấp nhận điều khoản phi thương mại</span>
            </label>
          </div>
        )}

        <div className="model-grid">
          {filteredModels.map((model) => {
            const progress = downloadProgress[model.id];
            const pct =
              progress && progress.total_bytes
                ? Math.min(
                    100,
                    Math.round((progress.downloaded_bytes / progress.total_bytes) * 100),
                  )
                : null;
            const downloadBlocked =
              model.is_non_commercial && !(settings?.non_commercial_license_accepted ?? false);

            return (
              <article key={model.id} className="subcard model-card">
                <div className="section-header">
                  <strong>{model.display_name}</strong>
                  <span className={`pill ${model.installed ? "pill-ok" : "pill-warn"}`}>
                    {model.installed ? "Sẵn sàng" : "Chưa cài đặt"}
                  </span>
                </div>
                <p className="muted-text">{model.description}</p>
                <div className="meta-line">
                  <span className="pill">{model.license}</span>
                  <span className="tabular">{formatBytes(model.approx_size_bytes)}</span>
                  <span>{model.source_repo}</span>
                </div>
                {progress && !progress.completed && (
                  <div className="meter-track">
                    <div className="meter-fill meter-you" style={{ width: `${pct ?? 40}%` }} />
                  </div>
                )}
                {progress?.error && <p className="error-note">{progress.error}</p>}
                <div className="form-actions">
                  <button
                    type="button"
                    className="btn btn-secondary btn-sm"
                    disabled={
                      downloadBlocked || downloadingModelId === model.id || model.installed
                    }
                    onClick={() => void downloadModel(model.id)}
                  >
                    {model.installed
                      ? "Đã xác thực"
                      : downloadingModelId === model.id
                        ? "Đang tải..."
                        : downloadBlocked
                          ? "Cần xác nhận giấy phép"
                          : "Tải & xác thực SHA256"}
                  </button>
                </div>
              </article>
            );
          })}
        </div>
      </section>

      <section className="card">
        <h3>Webhook Endpoints (n8n / Zapier / CRM)</h3>
        <p className="muted-text">
          Mọi payload gửi đi được ký HMAC-SHA256. Bí mật chữ ký chỉ lưu trong OS Keyring.
        </p>

        {webhooks.length > 0 && (
          <div className="outbox-list">
            {webhooks.map((wh) => (
              <div key={wh.id} className="outbox-row">
                <div>
                  <div className="meta-line">
                    <strong>{wh.name}</strong>
                    <span className="pill">{wh.platform}</span>
                    <span className="pill">
                      {wh.has_secret ? "HMAC đã bật" : "Không có HMAC"}
                    </span>
                    {wh.auto_send_on_complete && <span className="pill">Tự động gửi</span>}
                  </div>
                  <div className="muted-text">{wh.url}</div>
                </div>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={saving}
                  onClick={() => void deleteWebhook(wh.id)}
                >
                  Xóa
                </button>
              </div>
            ))}
          </div>
        )}

        <form className="webhook-form" onSubmit={(ev) => void handleAddWebhook(ev)}>
          <div className="grid-three">
            <label className="field">
              <span>Tên Webhook</span>
              <input
                type="text"
                value={whName}
                onChange={(ev) => setWhName(ev.target.value)}
                placeholder="n8n CRM Sync"
              />
            </label>
            <label className="field">
              <span>Nền tảng</span>
              <select
                value={whPlatform}
                onChange={(ev) => setWhPlatform(ev.target.value)}
              >
                <option value="n8n">n8n</option>
                <option value="zapier">Zapier</option>
                <option value="crm">CRM</option>
                <option value="custom">Custom HTTP</option>
              </select>
            </label>
            <label className="field">
              <span>Endpoint URL (HTTPS)</span>
              <input
                type="url"
                required
                value={whUrl}
                onChange={(ev) => setWhUrl(ev.target.value)}
                placeholder="https://hooks.example.com/meeting-finished"
              />
            </label>
          </div>
          <div className="grid-two-wide">
            <label className="field">
              <span>HMAC Signing Secret (Write-only, lưu vào Keyring)</span>
              <input
                type="password"
                autoComplete="off"
                value={whSecret}
                onChange={(ev) => setWhSecret(ev.target.value)}
                placeholder="Tùy chọn để ký X-CallAgent-Signature"
              />
            </label>
            <div className="webhook-actions">
              <label className="check-item">
                <input
                  type="checkbox"
                  checked={whAutoSend}
                  onChange={(ev) => setWhAutoSend(ev.target.checked)}
                />
                <span>Tự động gửi khi kết thúc cuộc họp</span>
              </label>
              <button type="submit" className="btn btn-primary" disabled={saving}>
                Thêm Webhook
              </button>
            </div>
          </div>
        </form>
      </section>
    </div>
  );
}
