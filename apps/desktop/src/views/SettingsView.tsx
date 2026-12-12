import { useEffect, useState } from "react";
import type {
  AppSettingsDto,
  CloudSttProviderKind,
  LanguageMode,
  LlmProviderKindDto,
  McpServerDto,
  SttMode,
  ToolPolicyDto,
  VietnameseLocalPipeline,
} from "../bindings";
import { useSessionStore } from "../stores/sessionStore";
import { useSettingsStore } from "../stores/settingsStore";
import {
  formatBytes,
  mcpServerStateLabel,
  shortSha256,
  toolPolicyLabel,
} from "../utils/format";

function parseArgsText(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function parseEnvText(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) {
      continue;
    }
    const eq = trimmed.indexOf("=");
    if (eq > 0) {
      const key = trimmed.slice(0, eq).trim();
      const val = trimmed.slice(eq + 1).trim();
      if (key) {
        out[key] = val;
      }
    }
  }
  return out;
}

export function SettingsView() {
  const audioDevices = useSessionStore((s) => s.audioDevices);

  const settings = useSettingsStore((s) => s.settings);
  const models = useSettingsStore((s) => s.models);
  const webhooks = useSettingsStore((s) => s.webhooks);
  const mcpServers = useSettingsStore((s) => s.mcpServers);
  const mcpTestResults = useSettingsStore((s) => s.mcpTestResults);
  const testingMcpServerId = useSettingsStore((s) => s.testingMcpServerId);
  const downloadProgress = useSettingsStore((s) => s.downloadProgress);
  const activeModelTab = useSettingsStore((s) => s.activeModelTab);
  const downloadingModelId = useSettingsStore((s) => s.downloadingModelId);
  const verifyingModelId = useSettingsStore((s) => s.verifyingModelId);
  const deletingModelId = useSettingsStore((s) => s.deletingModelId);
  const saving = useSettingsStore((s) => s.saving);
  const error = useSettingsStore((s) => s.error);

  const saveSettings = useSettingsStore((s) => s.saveSettings);
  const setActiveModelTab = useSettingsStore((s) => s.setActiveModelTab);
  const acceptNonCommercialLicense = useSettingsStore((s) => s.acceptNonCommercialLicense);
  const downloadModel = useSettingsStore((s) => s.downloadModel);
  const verifyModel = useSettingsStore((s) => s.verifyModel);
  const deleteModel = useSettingsStore((s) => s.deleteModel);
  const cancelModelDownload = useSettingsStore((s) => s.cancelModelDownload);
  const upsertWebhook = useSettingsStore((s) => s.upsertWebhook);
  const deleteWebhook = useSettingsStore((s) => s.deleteWebhook);
  const upsertMcpServer = useSettingsStore((s) => s.upsertMcpServer);
  const deleteMcpServer = useSettingsStore((s) => s.deleteMcpServer);
  const testMcpServer = useSettingsStore((s) => s.testMcpServer);
  const setMcpToolPolicy = useSettingsStore((s) => s.setMcpToolPolicy);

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

  // MCP server editor state (Bearer token is write-only and never echoed back from backend).
  const [editingMcpId, setEditingMcpId] = useState<string | null>(null);
  const [editingMcpHasToken, setEditingMcpHasToken] = useState(false);
  const [mcpId, setMcpId] = useState("");
  const [mcpName, setMcpName] = useState("");
  const [mcpEnabled, setMcpEnabled] = useState(true);
  const [mcpTransportKind, setMcpTransportKind] = useState<"stdio" | "streamable_http">("stdio");
  const [mcpDefaultPolicy, setMcpDefaultPolicy] = useState<"" | ToolPolicyDto>("");
  const [mcpCommand, setMcpCommand] = useState("");
  const [mcpArgsText, setMcpArgsText] = useState("");
  const [mcpEnvText, setMcpEnvText] = useState("");
  const [mcpUrl, setMcpUrl] = useState("");
  const [mcpSecretRef, setMcpSecretRef] = useState("");
  const [mcpBearerToken, setMcpBearerToken] = useState("");
  const [clearMcpBearer, setClearMcpBearer] = useState(false);
  const [editingMcpToolPolicies, setEditingMcpToolPolicies] = useState<
    Record<string, ToolPolicyDto>
  >({});

  const resetMcpForm = () => {
    setEditingMcpId(null);
    setEditingMcpHasToken(false);
    setMcpId("");
    setMcpName("");
    setMcpEnabled(true);
    setMcpTransportKind("stdio");
    setMcpDefaultPolicy("");
    setMcpCommand("");
    setMcpArgsText("");
    setMcpEnvText("");
    setMcpUrl("");
    setMcpSecretRef("");
    setMcpBearerToken("");
    setClearMcpBearer(false);
    setEditingMcpToolPolicies({});
  };

  const handleEditMcpServer = (server: McpServerDto) => {
    setEditingMcpId(server.id);
    setEditingMcpHasToken(server.has_auth_token);
    setMcpId(server.id);
    setMcpName(server.name);
    setMcpEnabled(server.enabled);
    setMcpDefaultPolicy(server.default_tool_policy ?? "");
    const policyMap: Record<string, ToolPolicyDto> = {};
    for (const [k, v] of Object.entries(server.tool_policies)) {
      if (v) {
        policyMap[k] = v;
      }
    }
    setEditingMcpToolPolicies(policyMap);
    setMcpBearerToken("");
    setClearMcpBearer(false);
    if (server.transport.type === "stdio") {
      setMcpTransportKind("stdio");
      setMcpCommand(server.transport.command);
      setMcpArgsText(server.transport.args.join("\n"));
      setMcpEnvText(
        Object.entries(server.transport.env)
          .filter((entry): entry is [string, string] => typeof entry[1] === "string")
          .map(([k, v]) => `${k}=${v}`)
          .join("\n"),
      );
      setMcpUrl("");
      setMcpSecretRef("");
    } else {
      setMcpTransportKind("streamable_http");
      setMcpUrl(server.transport.url);
      setMcpSecretRef(server.transport.auth_secret_ref ?? "");
      setMcpCommand("");
      setMcpArgsText("");
      setMcpEnvText("");
    }
  };

  const handleSaveMcpServer = async (ev: React.FormEvent) => {
    ev.preventDefault();
    setSavedNotice(null);
    const derivedId =
      mcpId.trim() ||
      mcpName
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9_-]+/g, "-")
        .replace(/^-+|-+$/g, "");
    if (!derivedId) {
      return;
    }
    const transport =
      mcpTransportKind === "stdio"
        ? {
            type: "stdio" as const,
            command: mcpCommand.trim(),
            args: parseArgsText(mcpArgsText),
            env: parseEnvText(mcpEnvText),
          }
        : {
            type: "streamable_http" as const,
            url: mcpUrl.trim(),
            auth_secret_ref: mcpSecretRef.trim() || null,
          };

    const result = await upsertMcpServer({
      id: derivedId,
      name: mcpName.trim() || derivedId,
      enabled: mcpEnabled,
      default_tool_policy: mcpDefaultPolicy || null,
      tool_policies: editingMcpToolPolicies,
      transport,
      auth_token:
        mcpTransportKind === "streamable_http"
          ? clearMcpBearer
            ? ""
            : mcpBearerToken.trim() || null
          : null,
    });
    if (result) {
      resetMcpForm();
      setSavedNotice(
        "Đã lưu máy chủ MCP vào mcp_servers.json (Bearer token được bảo vệ trong OS Credential Manager).",
      );
    }
  };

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

          <label className="field">
            <span>Cloud STT Endpoint Override (tùy chọn, dùng wss:// hoặc ws://localhost)</span>
            <input
              type="text"
              aria-label="Cloud STT Endpoint Override"
              value={draft.cloud_stt_endpoint_override ?? ""}
              onChange={(ev) =>
                setDraft({
                  ...draft,
                  cloud_stt_endpoint_override: ev.target.value.trim() ? ev.target.value : null,
                })
              }
              placeholder="Để trống để dùng endpoint mặc định của nhà cung cấp (Deepgram / Speechmatics / OpenAI)"
            />
          </label>

          <div className="notice-banner">
            <strong>Tự động dự phòng 5s (Auto-Fallback):</strong> Khi Cloud WebSocket STT mất kết
            nối liên tục quá 5 giây, hệ thống tự đệm âm thanh và chuyển sang Local STT liền mạch mà
            không gián đoạn ghi âm hay trùng mã phân đoạn transcript.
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
            const isDownloading = downloadingModelId === model.id;
            const isVerifying = verifyingModelId === model.id;
            const isDeleting = deletingModelId === model.id;
            const showProgress = isDownloading || Boolean(progress && !progress.completed && !progress.error);
            const overallPct =
              progress && progress.overall_total_bytes && progress.overall_total_bytes > 0
                ? Math.min(
                    100,
                    Math.round(
                      (progress.overall_downloaded_bytes / progress.overall_total_bytes) * 100,
                    ),
                  )
                : progress && progress.total_bytes && progress.total_bytes > 0
                  ? Math.min(
                      100,
                      Math.round((progress.downloaded_bytes / progress.total_bytes) * 100),
                    )
                  : null;
            const downloadBlocked =
              model.is_non_commercial && !(settings?.non_commercial_license_accepted ?? false);
            const hashEntries = Object.entries(model.file_hashes ?? {}).filter(
              (entry): entry is [string, string] => typeof entry[1] === "string",
            );

            return (
              <article key={model.id} className="subcard model-card">
                <div className="section-header">
                  <strong>{model.display_name}</strong>
                  <span className={`pill ${model.installed ? "pill-ok" : "pill-warn"}`}>
                    {model.installed
                      ? model.verified_sha256
                        ? "Đã xác thực SHA-256"
                        : "Sẵn sàng"
                      : "Chưa cài đặt"}
                  </span>
                </div>
                <p className="muted-text">{model.description}</p>
                <div className="meta-line">
                  <span className="pill">{model.license}</span>
                  <span className="tabular">
                    {model.installed && model.installed_bytes > 0
                      ? `Trên đĩa: ${formatBytes(model.installed_bytes)}`
                      : `Ước tính: ${formatBytes(model.approx_size_bytes)}`}
                  </span>
                  <span>{model.source_repo}</span>
                </div>

                {!model.installed && model.missing_files.length > 0 && (
                  <p className="missing-files-note">
                    Thiếu tệp ({model.missing_files.length}): {model.missing_files.join(", ")}
                  </p>
                )}

                {showProgress && (
                  <div className="model-progress" aria-label={`Tiến độ tải ${model.id}`}>
                    <div className="meta-line">
                      <span>
                        {progress && progress.file_count > 0
                          ? `Tệp ${progress.file_index}/${progress.file_count}: ${progress.file_name}`
                          : "Đang chuẩn bị tải..."}
                      </span>
                      {progress && (
                        <span className="tabular">
                          {formatBytes(progress.overall_downloaded_bytes)}
                          {progress.overall_total_bytes
                            ? ` / ${formatBytes(progress.overall_total_bytes)}`
                            : ""}
                        </span>
                      )}
                    </div>
                    <div className="meter-track">
                      <div
                        className="meter-fill meter-you"
                        style={{ width: `${overallPct ?? 35}%` }}
                      />
                    </div>
                  </div>
                )}

                {progress?.error && <p className="error-note">{progress.error}</p>}

                {hashEntries.length > 0 && (
                  <details className="hash-details">
                    <summary>
                      SHA-256 ({hashEntries.length} tệp
                      {model.verified_sha256 ? " - Hợp lệ" : ""})
                    </summary>
                    <ul className="hash-list">
                      {hashEntries.map(([file, digest]) => (
                        <li key={file} className="hash-row">
                          <span>{file}</span>
                          <code title={digest}>{shortSha256(digest)}</code>
                        </li>
                      ))}
                    </ul>
                  </details>
                )}

                <div className="form-actions">
                  {isDownloading ? (
                    <>
                      <button type="button" className="btn btn-secondary btn-sm" disabled>
                        Đang tải...
                      </button>
                      <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        aria-label={`Hủy tải ${model.id}`}
                        onClick={() => void cancelModelDownload(model.id)}
                      >
                        Hủy tải
                      </button>
                    </>
                  ) : !model.installed ? (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      disabled={downloadBlocked || isDeleting}
                      onClick={() => void downloadModel(model.id)}
                    >
                      {downloadBlocked ? "Cần xác nhận giấy phép" : "Tải & xác thực SHA256"}
                    </button>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        aria-label={`Xác thực SHA-256 ${model.id}`}
                        disabled={isVerifying || isDeleting}
                        onClick={() => void verifyModel(model.id)}
                      >
                        {isVerifying ? "Đang xác thực..." : "Xác thực SHA-256"}
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        aria-label={`Xóa mô hình ${model.id}`}
                        disabled={isDeleting || isVerifying}
                        onClick={() => void deleteModel(model.id)}
                      >
                        {isDeleting ? "Đang xóa..." : "Xóa mô hình"}
                      </button>
                    </>
                  )}
                </div>
              </article>
            );
          })}
        </div>
      </section>

      <section className="card" aria-label="Cấu hình Máy chủ MCP">
        <div className="section-header">
          <div>
            <h3>Máy chủ MCP (stdio &amp; Streamable HTTP)</h3>
            <p className="muted-text">
              Kết nối công cụ nội bộ (CRM, Notion, GitHub, Obsidian) qua SDK chính thức rmcp.
              Bearer token chỉ lưu trong OS Credential Manager và mặc định an toàn RequireApproval.
            </p>
          </div>
        </div>

        {mcpServers.length > 0 && (
          <div className="outbox-list">
            {mcpServers.map((srv) => {
              const testResult = mcpTestResults[srv.id];
              const toolNames = new Set(srv.tools.map((t) => t.tool_name));
              const extraPolicyEntries = Object.entries(srv.tool_policies).filter(
                ([name, pol]) => !toolNames.has(name) && Boolean(pol),
              );

              return (
                <article key={srv.id} className="subcard mcp-server-card">
                  <div className="section-header">
                    <div>
                      <div className="meta-line">
                        <strong>{srv.name}</strong>
                        <span className="pill">{srv.id}</span>
                        <span className="pill">
                          {srv.transport.type === "stdio" ? "stdio" : "Streamable HTTP"}
                        </span>
                        <span
                          className={`pill ${
                            srv.state === "connected"
                              ? "pill-ok"
                              : srv.state === "failed" || srv.state === "crashed"
                                ? "pill-warn"
                                : ""
                          }`}
                        >
                          {mcpServerStateLabel(srv.state)}
                        </span>
                        {!srv.enabled && <span className="pill pill-warn">Đang tắt</span>}
                        {srv.transport.type === "streamable_http" && (
                          <span className="pill">
                            {srv.has_auth_token
                              ? "Bearer Token trong Keyring"
                              : "Không dùng Bearer Token"}
                          </span>
                        )}
                      </div>
                      <div className="muted-text">
                        {srv.transport.type === "stdio"
                          ? `${srv.transport.command} ${srv.transport.args.join(" ")}`.trim()
                          : srv.transport.url}
                      </div>
                    </div>

                    <div className="post-actions">
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={testingMcpServerId === srv.id || !srv.enabled}
                        onClick={() => void testMcpServer(srv.id)}
                      >
                        {testingMcpServerId === srv.id ? "Đang kiểm tra..." : "Kiểm tra kết nối"}
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        onClick={() => handleEditMcpServer(srv)}
                      >
                        Sửa
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary btn-sm"
                        disabled={saving}
                        onClick={() => void deleteMcpServer(srv.id)}
                      >
                        Xóa
                      </button>
                    </div>
                  </div>

                  {testResult && (
                    <div
                      className={testResult.ok ? "notice-banner" : "inline-alert"}
                      role="status"
                    >
                      {testResult.ok
                        ? `Kết nối thành công: phát hiện ${testResult.tool_count} công cụ.`
                        : `Kiểm tra thất bại: ${testResult.error ?? "Không thể kết nối"}`}
                    </div>
                  )}
                  {!testResult && srv.last_error && (
                    <p className="error-note">Lỗi gần nhất: {srv.last_error}</p>
                  )}

                  {(srv.tools.length > 0 || extraPolicyEntries.length > 0) && (
                    <div className="mcp-tool-list" aria-label={`Công cụ của ${srv.name}`}>
                      {srv.tools.map((tool) => (
                        <div key={tool.tool_name} className="mcp-tool-row">
                          <div>
                            <div className="meta-line">
                              <strong>{tool.tool_name}</strong>
                              <span className="pill">
                                {tool.read_only_hint === true
                                  ? "readOnlyHint: true"
                                  : tool.read_only_hint === false
                                    ? "mutating"
                                    : "readOnlyHint: unknown"}
                              </span>
                            </div>
                            {tool.description && (
                              <div className="muted-text">{tool.description}</div>
                            )}
                          </div>
                          <select
                            aria-label={`Chính sách cho ${srv.id}/${tool.tool_name}`}
                            value={tool.effective_policy}
                            disabled={saving}
                            onChange={(ev) =>
                              void setMcpToolPolicy({
                                server_id: srv.id,
                                tool_name: tool.tool_name,
                                policy: ev.target.value as ToolPolicyDto,
                              })
                            }
                          >
                            <option value="auto_read_only">
                              {toolPolicyLabel("auto_read_only")}
                            </option>
                            <option value="require_approval">
                              {toolPolicyLabel("require_approval")}
                            </option>
                            <option value="disabled">{toolPolicyLabel("disabled")}</option>
                          </select>
                        </div>
                      ))}

                      {extraPolicyEntries.map(([toolName, policy]) => (
                        <div key={toolName} className="mcp-tool-row">
                          <strong>{toolName}</strong>
                          <select
                            aria-label={`Chính sách cho ${srv.id}/${toolName}`}
                            value={policy ?? "require_approval"}
                            disabled={saving}
                            onChange={(ev) =>
                              void setMcpToolPolicy({
                                server_id: srv.id,
                                tool_name: toolName,
                                policy: ev.target.value as ToolPolicyDto,
                              })
                            }
                          >
                            <option value="auto_read_only">
                              {toolPolicyLabel("auto_read_only")}
                            </option>
                            <option value="require_approval">
                              {toolPolicyLabel("require_approval")}
                            </option>
                            <option value="disabled">{toolPolicyLabel("disabled")}</option>
                          </select>
                        </div>
                      ))}
                    </div>
                  )}
                </article>
              );
            })}
          </div>
        )}

        <form className="webhook-form" onSubmit={(ev) => void handleSaveMcpServer(ev)}>
          <div className="section-header">
            <h4>{editingMcpId ? `Chỉnh sửa máy chủ MCP: ${editingMcpId}` : "Thêm máy chủ MCP mới"}</h4>
            {editingMcpId && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={resetMcpForm}
              >
                Hủy sửa
              </button>
            )}
          </div>

          <div className="grid-three">
            <label className="field">
              <span>Server ID</span>
              <input
                type="text"
                aria-label="MCP Server ID"
                value={mcpId}
                disabled={Boolean(editingMcpId)}
                onChange={(ev) => setMcpId(ev.target.value)}
                placeholder="crm"
              />
            </label>
            <label className="field">
              <span>Tên hiển thị</span>
              <input
                type="text"
                aria-label="MCP Server Name"
                required
                value={mcpName}
                onChange={(ev) => setMcpName(ev.target.value)}
                placeholder="CRM Nội bộ"
              />
            </label>
            <label className="field">
              <span>Loại kết nối (Transport)</span>
              <select
                aria-label="MCP Transport Type"
                value={mcpTransportKind}
                onChange={(ev) =>
                  setMcpTransportKind(ev.target.value as "stdio" | "streamable_http")
                }
              >
                <option value="stdio">Local stdio (tiến trình con)</option>
                <option value="streamable_http">Remote Streamable HTTP</option>
              </select>
            </label>
          </div>

          {mcpTransportKind === "stdio" ? (
            <div className="grid-three">
              <label className="field">
                <span>Lệnh thực thi (Command)</span>
                <input
                  type="text"
                  aria-label="MCP Stdio Command"
                  required
                  value={mcpCommand}
                  onChange={(ev) => setMcpCommand(ev.target.value)}
                  placeholder="npx"
                />
              </label>
              <label className="field">
                <span>Tham số (mỗi dòng 1 đối số)</span>
                <textarea
                  rows={2}
                  aria-label="MCP Stdio Args"
                  value={mcpArgsText}
                  onChange={(ev) => setMcpArgsText(ev.target.value)}
                  placeholder={"-y\n@modelcontextprotocol/server-memory"}
                />
              </label>
              <label className="field">
                <span>Biến môi trường (KEY=VALUE)</span>
                <textarea
                  rows={2}
                  aria-label="MCP Stdio Env"
                  value={mcpEnvText}
                  onChange={(ev) => setMcpEnvText(ev.target.value)}
                  placeholder="WORKSPACE_DIR=C:/docs"
                />
              </label>
            </div>
          ) : (
            <div className="grid-three">
              <label className="field">
                <span>Endpoint URL (HTTP/HTTPS)</span>
                <input
                  type="url"
                  aria-label="MCP HTTP URL"
                  required
                  value={mcpUrl}
                  onChange={(ev) => setMcpUrl(ev.target.value)}
                  placeholder="https://mcp.example.com/v1"
                />
              </label>
              <label className="field">
                <span>Keyring Secret Ref (tùy chọn)</span>
                <input
                  type="text"
                  aria-label="MCP Secret Ref"
                  value={mcpSecretRef}
                  onChange={(ev) => setMcpSecretRef(ev.target.value)}
                  placeholder="mcp-server-crm-bearer"
                />
              </label>
              <div className="field">
                <span>Bearer Token (Write-only, lưu vào Keyring)</span>
                <div className="secret-row">
                  <input
                    type="password"
                    autoComplete="off"
                    aria-label="MCP Bearer Token"
                    value={mcpBearerToken}
                    onChange={(ev) => {
                      setMcpBearerToken(ev.target.value);
                      setClearMcpBearer(false);
                    }}
                    placeholder="Nhập Bearer token (không bao giờ hiển thị lại)"
                  />
                  {editingMcpHasToken && (
                    <button
                      type="button"
                      className="btn btn-secondary btn-sm"
                      onClick={() => {
                        setClearMcpBearer(!clearMcpBearer);
                        setMcpBearerToken("");
                      }}
                    >
                      {clearMcpBearer ? "Hủy xóa" : "Xóa token"}
                    </button>
                  )}
                </div>
              </div>
            </div>
          )}

          <div className="grid-two-wide">
            <label className="field">
              <span>Chính sách công cụ mặc định</span>
              <select
                aria-label="MCP Default Tool Policy"
                value={mcpDefaultPolicy}
                onChange={(ev) =>
                  setMcpDefaultPolicy(ev.target.value as "" | ToolPolicyDto)
                }
              >
                <option value="">Theo readOnlyHint (Mặc định an toàn RequireApproval)</option>
                <option value="require_approval">{toolPolicyLabel("require_approval")}</option>
                <option value="auto_read_only">{toolPolicyLabel("auto_read_only")}</option>
                <option value="disabled">{toolPolicyLabel("disabled")}</option>
              </select>
            </label>

            <div className="webhook-actions">
              <label className="check-item">
                <input
                  type="checkbox"
                  checked={mcpEnabled}
                  onChange={(ev) => setMcpEnabled(ev.target.checked)}
                />
                <span>Kích hoạt máy chủ MCP này</span>
              </label>
              <button type="submit" className="btn btn-primary" disabled={saving}>
                {editingMcpId ? "Cập nhật MCP Server" : "Thêm MCP Server"}
              </button>
            </div>
          </div>
        </form>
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
