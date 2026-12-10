import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { App } from "../App";
import {
  events,
  type AskAiTurnResponseDto,
  type BootstrapStateDto,
  type McpInvocationRecord,
  type McpProposalResolutionDto,
  type McpServerDto,
  type McpServerTestResultDto,
  type MeetingMetrics,
  type ModelStatusDto,
  type SaveAppSettingsInput,
  type SetMcpToolPolicyInput,
  type UpsertMcpServerInput,
} from "../bindings";
import { useIntelligenceStore } from "../stores/intelligenceStore";
import { useSessionStore } from "../stores/sessionStore";
import { useSettingsStore } from "../stores/settingsStore";
import { useTranscriptStore } from "../stores/transcriptStore";

const zeroMetrics: MeetingMetrics = {
  you_talk_ms: 0,
  them_talk_ms: 0,
  you_ratio: null,
  you_wpm: 0,
  them_wpm: 0,
  overlap_count: 0,
  monologue_alert_active: false,
  current_monologue_secs: 0,
};

function makeDefaultMcpServer(): McpServerDto {
  return {
    id: "crm",
    name: "Acme CRM",
    enabled: true,
    default_tool_policy: null,
    tool_policies: {},
    transport: {
      type: "streamable_http",
      url: "https://crm.mcp.example.com/v1",
      auth_secret_ref: "mcp_crm_bearer",
      has_auth_token: true,
    },
    has_auth_token: true,
    state: "connected",
    restart_count: 0,
    last_error: null,
    tools: [
      {
        server_id: "crm",
        tool_name: "lookup_account",
        description: "Lookup customer contract tier",
        input_schema_json: "{}",
        read_only_hint: true,
        effective_policy: "auto_read_only",
      },
      {
        server_id: "crm",
        tool_name: "create_crm_note",
        description: "Write follow-up note to CRM",
        input_schema_json: "{}",
        read_only_hint: false,
        effective_policy: "require_approval",
      },
    ],
  };
}

function makeBootstrap(mcpServers: McpServerDto[] = []): BootstrapStateDto {
  return {
    session: {
      state: "idle",
      active_meeting_id: null,
      active_title: null,
      stt_mode: "local",
      language_mode: "vietnamese",
      compact_mode: false,
      fallback_notice: null,
      recovered_meetings: [],
      metrics: zeroMetrics,
    },
    settings: {
      stt_mode: "local",
      cloud_stt_provider: "deepgram_nova",
      language_mode: "vietnamese",
      vi_pipeline: "mit_moonshine_streaming",
      non_commercial_license_accepted: false,
      selected_input_device_id: null,
      selected_output_device_id: null,
      aec_enabled: true,
      headphone_mode: false,
      noise_suppression: true,
      agc_enabled: true,
      record_audio_wav: false,
      models_dir: "C:/call-agent/models",
      export_dir: "C:/call-agent/exports",
      fast_llm: {
        id: "fast",
        name: "Fast",
        provider: "open_ai_compatible",
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini",
        secret_ref: "llm_fast_api_key",
        temperature: 0.2,
        max_tokens: 512,
        has_api_key: true,
      },
      strong_llm: {
        id: "strong",
        name: "Strong",
        provider: "anthropic_native",
        base_url: "https://api.anthropic.com",
        model: "claude-sonnet-4-5",
        secret_ref: "llm_strong_api_key",
        temperature: 0.2,
        max_tokens: 2048,
        has_api_key: false,
      },
      cloud_stt_secret_ref: "cloud_stt_api_key",
      cloud_stt_endpoint_override: null,
      has_cloud_stt_api_key: false,
    },
    audio_devices: { inputs: [], outputs: [] },
    models: [
      {
        id: "moonshine-tiny-vi",
        display_name: "Moonshine Tiny Vietnamese (MIT)",
        license: "mit",
        is_non_commercial: false,
        description: "MIT commercial-safe default",
        approx_size_bytes: 120_000_000,
        source_repo: "usefulsensors/moonshine",
        installed: true,
        missing_files: [],
        installed_bytes: 68_000_000,
        verified_sha256: false,
        file_hashes: {},
      },
      {
        id: "zipformer-vi-30m",
        display_name: "Zipformer Vietnamese 30M (Opt-In)",
        license: "cc_by_nc_nd40",
        is_non_commercial: true,
        description: "Non-commercial opt-in ASR",
        approx_size_bytes: 180_000_000,
        source_repo: "hynt/Zipformer-30M-RNNT-6000h",
        installed: false,
        missing_files: ["encoder.onnx"],
        installed_bytes: 0,
        verified_sha256: false,
        file_hashes: {},
      },
    ],
    webhooks: [],
    mcp_servers: mcpServers,
    recent_meetings: [],
  };
}

beforeEach(() => {
  mockWindows("main");
  useTranscriptStore.getState().resetTranscript();
  useIntelligenceStore.getState().resetIntelligence();
  useSessionStore.setState({ compactMode: false, activeRoute: "pre_call", error: null });
});

afterEach(() => {
  cleanup();
  clearMocks();
});

describe("<App /> UI integration", () => {
  it("boots PreCallView, separates MIT vs Opt-In model tabs in SettingsView, and renders live partial->final transcript updates", async () => {
    mockIPC(
      (cmd, payload) => {
        if (cmd === "bootstrap_state") {
          return makeBootstrap();
        }
        if (cmd === "start_meeting") {
          const req = (payload as { request: { title: string } }).request;
          return {
            state: "recording",
            active_meeting_id: "live-ui-1",
            active_title: req.title,
            stt_mode: "local",
            language_mode: "vietnamese",
            compact_mode: false,
            fallback_notice: null,
            recovered_meetings: [],
            metrics: zeroMetrics,
          };
        }
        return null;
      },
      { shouldMockEvents: true },
    );

    render(<App />);

    await screen.findByText("Chuẩn bị cuộc họp");

    // Navigate to Settings and verify MIT vs Opt-In model tabs.
    fireEvent.click(screen.getByRole("tab", { name: "Cài đặt" }));
    await screen.findByText("Moonshine Tiny Vietnamese (MIT)");
    expect(screen.queryByText("Zipformer Vietnamese 30M (Opt-In)")).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: "Opt-In Phi thương mại" }));
    await screen.findByText("Zipformer Vietnamese 30M (Opt-In)");

    // Return to Pre-call and start live call.
    fireEvent.click(screen.getByRole("tab", { name: "Chuẩn bị" }));
    fireEvent.click(screen.getByRole("button", { name: /Bắt đầu ghi/i }));
    await screen.findByText("Transcript thời gian thực");

    await events.transcriptStreamEvent.emit({
      segment: {
        session_id: "live-ui-1",
        segment_id: 1,
        channel: "you",
        text: "Dang kiem tra am thanh",
        is_final: false,
        start_ms: 200,
        end_ms: 800,
        language: "vi",
        engine: "moonshine-streaming-vi",
      },
    });
    await screen.findByText("Dang kiem tra am thanh");

    await events.transcriptStreamEvent.emit({
      segment: {
        session_id: "live-ui-1",
        segment_id: 1,
        channel: "you",
        text: "Đã kiểm tra âm thanh ổn định.",
        is_final: true,
        start_ms: 200,
        end_ms: 1500,
        language: "vi",
        engine: "whisper-turbo",
      },
    });

    await waitFor(() => {
      expect(screen.getByText("Đã kiểm tra âm thanh ổn định.")).toBeTruthy();
      expect(screen.queryByText("Dang kiem tra am thanh")).toBeNull();
    });
  });

  it("renders Live Metrics monologue warning, MCP provenance badges, Ask AI AwaitingToolApproval flow, Pre-Call MCP pull, Compact toggle, and MCP server/policy Settings", async () => {
    let mcpServers: McpServerDto[] = [makeDefaultMcpServer()];
    const compactCalls: boolean[] = [];
    const policyUpdates: SetMcpToolPolicyInput[] = [];
    const rawBearer = "mcp-ui-secret-bearer-should-never-echo";

    mockIPC(
      (cmd, payload) => {
        switch (cmd) {
          case "bootstrap_state":
            return makeBootstrap(mcpServers);
          case "run_pre_call_mcp_tool":
            return {
              id: "precall-1",
              origin: "pre_call",
              parent_ask_id: null,
              server_id: "crm",
              tool_name: "lookup_account",
              arguments_json: "{\"account\":\"Acme\"}",
              status: "completed",
              result_summary: "Acme dang dung goi Enterprise 50 ghe.",
              raw_result_json: "{}",
              duration_ms: 22,
              created_at_ms: 100,
            } satisfies McpInvocationRecord;
          case "start_meeting": {
            const req = (payload as { request: { title: string } }).request;
            return {
              state: "recording",
              active_meeting_id: "live-p3-ui",
              active_title: req.title,
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: false,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            };
          }
          case "ask_ai_now":
            return {
              ask_id: "ask-ui-1",
              state: {
                state: "awaiting_tool_approval",
                ask_id: "ask-ui-1",
                pending_proposal_id: "prop-ui-1",
              },
              card: null,
              pending_proposal: {
                id: "prop-ui-1",
                origin: "ask_ai",
                parent_ask_id: "ask-ui-1",
                server_id: "crm",
                tool_name: "create_crm_note",
                arguments_json: "{\"note\":\"Gia han Q4\"}",
                reason: "Ask AI can luu ghi chu CRM",
                created_at_ms: 3500,
              },
              mcp_records: [],
            } satisfies AskAiTurnResponseDto;
          case "approve_mcp_tool":
            return {
              record: {
                id: "prop-ui-1",
                origin: "ask_ai",
                parent_ask_id: "ask-ui-1",
                server_id: "crm",
                tool_name: "create_crm_note",
                arguments_json: "{\"note\":\"Gia han Q4\"}",
                status: "completed",
                result_summary: "Da luu ghi chu CRM Q4.",
                raw_result_json: "{}",
                duration_ms: 31,
                created_at_ms: 3600,
              },
              resumed_ask_ai: {
                ask_id: "ask-ui-1",
                state: { state: "completed" },
                card: {
                  id: "card-ask-ui-1",
                  kind: "manual_answer",
                  title: "Luu ghi chu CRM",
                  content: "Ghi chu CRM Q4 da duoc luu an toan.",
                  source_mcp_invocation_ids: ["prop-ui-1"],
                  created_at_ms: 3650,
                  triggered_by_segment_id: null,
                },
                pending_proposal: null,
                mcp_records: [],
              },
            } satisfies McpProposalResolutionDto;
          case "set_compact_mode": {
            const compact = (payload as { compact: boolean }).compact;
            compactCalls.push(compact);
            return {
              state: "recording",
              active_meeting_id: "live-p3-ui",
              active_title: "Cuộc họp mới",
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: compact,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: useIntelligenceStore.getState().metrics ?? zeroMetrics,
            };
          }
          case "upsert_mcp_server": {
            const input = (payload as { input: UpsertMcpServerInput }).input;
            const hasToken = Boolean(input.auth_token && input.auth_token.trim().length > 0);
            const created: McpServerDto = {
              id: input.id,
              name: input.name,
              enabled: input.enabled,
              default_tool_policy: input.default_tool_policy,
              tool_policies: input.tool_policies,
              transport:
                input.transport.type === "stdio"
                  ? input.transport
                  : {
                      type: "streamable_http",
                      url: input.transport.url,
                      auth_secret_ref: input.transport.auth_secret_ref ?? `mcp-${input.id}`,
                      has_auth_token: hasToken,
                    },
              has_auth_token: hasToken,
              state: "disconnected",
              restart_count: 0,
              last_error: null,
              tools: [],
            };
            mcpServers = [...mcpServers.filter((s) => s.id !== created.id), created];
            return mcpServers;
          }
          case "test_mcp_server": {
            const serverId = (payload as { serverId: string }).serverId;
            return {
              server_id: serverId,
              ok: true,
              state: "connected",
              tool_count: 2,
              tools: mcpServers.find((s) => s.id === serverId)?.tools ?? [],
              error: null,
            } satisfies McpServerTestResultDto;
          }
          case "list_mcp_servers":
            return mcpServers;
          case "set_mcp_tool_policy": {
            const input = (payload as { input: SetMcpToolPolicyInput }).input;
            policyUpdates.push(input);
            mcpServers = mcpServers.map((s) =>
              s.id === input.server_id
                ? {
                    ...s,
                    tool_policies: { ...s.tool_policies, [input.tool_name]: input.policy },
                    tools: s.tools.map((t) =>
                      t.tool_name === input.tool_name
                        ? { ...t, effective_policy: input.policy }
                        : t,
                    ),
                  }
                : s,
            );
            return mcpServers.find((s) => s.id === input.server_id);
          }
          default:
            return null;
        }
      },
      { shouldMockEvents: true },
    );

    render(<App />);
    await screen.findByText("Kéo ngữ cảnh từ MCP (Pre-Call)");

    // 1. Pre-Call MCP query pulls context directly into pre_call_brief textarea.
    fireEvent.click(screen.getByRole("button", { name: "Chạy MCP & nạp vào Brief" }));
    await waitFor(() => {
      const briefTextarea = screen.getByPlaceholderText(
        /Mục tiêu chính/i,
      ) as HTMLTextAreaElement;
      expect(briefTextarea.value).toContain("Acme dang dung goi Enterprise 50 ghe.");
    });

    // 2. SettingsView MCP server CRUD, Test Connection, and per-tool policy selector (zero raw token echo).
    fireEvent.click(screen.getByRole("tab", { name: "Cài đặt" }));
    await screen.findByText("Máy chủ MCP (stdio & Streamable HTTP)");

    fireEvent.click(screen.getByRole("button", { name: "Kiểm tra kết nối" }));
    await screen.findByText(/Kết nối thành công: phát hiện 2 công cụ/i);

    const policySelect = screen.getByLabelText("Chính sách cho crm/create_crm_note");
    fireEvent.change(policySelect, { target: { value: "disabled" } });
    await waitFor(() => {
      expect(policyUpdates).toContainEqual({
        server_id: "crm",
        tool_name: "create_crm_note",
        policy: "disabled",
      });
    });

    fireEvent.change(screen.getByLabelText("MCP Server ID"), { target: { value: "notion" } });
    fireEvent.change(screen.getByLabelText("MCP Server Name"), {
      target: { value: "Notion Docs" },
    });
    fireEvent.change(screen.getByLabelText("MCP Transport Type"), {
      target: { value: "streamable_http" },
    });
    fireEvent.change(screen.getByLabelText("MCP HTTP URL"), {
      target: { value: "https://notion.mcp.example.com/v1" },
    });
    fireEvent.change(screen.getByLabelText("MCP Bearer Token"), {
      target: { value: rawBearer },
    });
    fireEvent.click(screen.getByRole("button", { name: "Thêm MCP Server" }));
    await screen.findByText("Notion Docs");
    expect(JSON.stringify(useSettingsStore.getState())).not.toContain(rawBearer);
    expect(document.body.textContent ?? "").not.toContain(rawBearer);

    // 3. Start Live Call -> test Live Metrics bar (talk ratio, WPM, overlap, monologue badge).
    fireEvent.click(screen.getByRole("tab", { name: "Chuẩn bị" }));
    fireEvent.click(screen.getByRole("button", { name: /Bắt đầu ghi/i }));
    await screen.findByText("Transcript thời gian thực");

    await events.metricsEvent.emit({
      metrics: {
        you_talk_ms: 92_000,
        them_talk_ms: 38_000,
        you_ratio: 0.71,
        you_wpm: 142,
        them_wpm: 110,
        overlap_count: 3,
        monologue_alert_active: true,
        current_monologue_secs: 92,
      },
    });
    await screen.findByText("Bạn 71% / Họ 29%");
    await screen.findByText("Bạn 142 / Họ 110");
    await screen.findByText("3 lần");
    await screen.findByText("Cảnh báo độc thoại");

    // 4. Live Coaching card with MCP provenance badge.
    await events.mcpResultEvent.emit({
      record: {
        id: "mcp-auto-1",
        origin: "auto_live",
        parent_ask_id: null,
        server_id: "crm",
        tool_name: "lookup_account",
        arguments_json: "{\"account\":\"Acme\"}",
        status: "completed",
        result_summary: "Enterprise tier verified",
        raw_result_json: "{}",
        duration_ms: 19,
        created_at_ms: 1200,
      },
    });
    await events.coachingCardEvent.emit({
      card: {
        id: "coach-1",
        kind: "suggested_reply",
        title: "Nhắc quyền lợi Enterprise",
        content: "Acme đang dùng gói Enterprise 50 ghế nên đủ điều kiện chiết khấu.",
        source_mcp_invocation_ids: ["mcp-auto-1"],
        created_at_ms: 1300,
        triggered_by_segment_id: 1,
      },
    });
    await screen.findByText("Nguồn MCP: crm/lookup_account");

    // 5. Ask AI -> AwaitingToolApproval banner + Origin badge + 1-click Approve resumes answer.
    const askInput = screen.getByPlaceholderText(/Hỏi AI ngay/i);
    fireEvent.change(askInput, { target: { value: "Lưu ghi chú CRM Q4 giúp tôi" } });
    fireEvent.click(screen.getByRole("button", { name: "Ask AI" }));

    await screen.findByText(/Ask AI đang tạm dừng chờ bạn phê duyệt đề xuất MCP/i);
    await screen.findByText("Hỏi AI (Ask AI)");

    fireEvent.click(screen.getByRole("button", { name: "Chấp thuận" }));
    await screen.findByText("Ghi chu CRM Q4 da duoc luu an toan.");
    await screen.findByText("Nguồn MCP: crm/create_crm_note");

    // 6. Compact Always-on-Top mode toggle invokes set_compact_mode and hides top nav chrome.
    fireEvent.click(screen.getByRole("button", { name: "Thu gọn nổi" }));
    await waitFor(() => {
      expect(compactCalls).toEqual([true]);
      expect(screen.getByRole("button", { name: "Mở rộng" })).toBeTruthy();
      expect(screen.queryByRole("navigation", { name: "Điều hướng chính" })).toBeNull();
    });
  });

  it("renders PreCall readiness, Cloud->Local Auto-Fallback live badge, and Model Manager verify/delete/cancel/license-gate controls", async () => {
    const boot = makeBootstrap();
    boot.models = [
      {
        id: "silero-vad",
        display_name: "Silero VAD v4/v5 ONNX",
        license: "mit",
        is_non_commercial: false,
        description: "16 kHz VAD",
        approx_size_bytes: 2_300_000,
        source_repo: "k2-fsa/sherpa-onnx",
        installed: true,
        missing_files: [],
        installed_bytes: 2_300_000,
        verified_sha256: false,
        file_hashes: {},
      },
      {
        id: "moonshine-streaming-tiny-vi",
        display_name: "Moonshine Streaming Tiny Vietnamese",
        license: "mit",
        is_non_commercial: false,
        description: "MIT Vietnamese streaming ASR",
        approx_size_bytes: 68_000_000,
        source_repo: "moonshine-ai/moonshine-streaming-tiny-vi",
        installed: false,
        missing_files: ["encoder_model.onnx", "decoder_model_merged.onnx", "tokens.txt"],
        installed_bytes: 0,
        verified_sha256: false,
        file_hashes: {},
      },
      {
        id: "zipformer-30m-rnnt-streaming-6000h",
        display_name: "Zipformer 30M RNNT Streaming Vietnamese (6000h)",
        license: "cc_by_nc_nd40",
        is_non_commercial: true,
        description: "Opt-in non-commercial Vietnamese ASR",
        approx_size_bytes: 120_000_000,
        source_repo: "hynt/Zipformer-30M-RNNT-6000h",
        installed: false,
        missing_files: ["encoder.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"],
        installed_bytes: 0,
        verified_sha256: false,
        file_hashes: {},
      },
    ];

    let savedEndpoint: string | null = null;
    const cancelledIds: string[] = [];
    let rejectPendingDownload: ((err: unknown) => void) | null = null;

    mockIPC(
      (cmd, payload) => {
        switch (cmd) {
          case "bootstrap_state":
            return boot;
          case "save_settings": {
            const input = (payload as { input: SaveAppSettingsInput }).input;
            savedEndpoint = input.settings.cloud_stt_endpoint_override ?? null;
            boot.settings = {
              ...input.settings,
              has_cloud_stt_api_key:
                input.cloud_stt_api_key !== null
                  ? input.cloud_stt_api_key.trim().length > 0
                  : input.settings.has_cloud_stt_api_key,
            };
            return boot.settings;
          }
          case "verify_model": {
            const modelId = (payload as { modelId: string }).modelId;
            const current = boot.models.find((m) => m.id === modelId) as ModelStatusDto;
            const verified: ModelStatusDto = {
              ...current,
              installed: true,
              verified_sha256: true,
              file_hashes: { "silero_vad.onnx": "1234567890abcdef1234567890abcdef" },
            };
            boot.models = boot.models.map((m) => (m.id === modelId ? verified : m));
            return verified;
          }
          case "delete_model": {
            const modelId = (payload as { modelId: string }).modelId;
            const current = boot.models.find((m) => m.id === modelId) as ModelStatusDto;
            const removed: ModelStatusDto = {
              ...current,
              installed: false,
              installed_bytes: 0,
              verified_sha256: false,
              missing_files: ["silero_vad.onnx"],
              file_hashes: {},
            };
            boot.models = boot.models.map((m) => (m.id === modelId ? removed : m));
            return removed;
          }
          case "download_model": {
            return new Promise((_resolve, reject) => {
              rejectPendingDownload = reject;
            });
          }
          case "cancel_model_download": {
            const modelId = (payload as { modelId: string }).modelId;
            cancelledIds.push(modelId);
            rejectPendingDownload?.({ kind: "stt", message: `download cancelled for ${modelId}` });
            return true;
          }
          case "start_meeting": {
            const req = (payload as { request: { title: string } }).request;
            return {
              state: "recording",
              active_meeting_id: "live-cloud-p4",
              active_title: req.title,
              stt_mode: "cloud_ws",
              language_mode: "vietnamese",
              compact_mode: false,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            };
          }
          case "set_compact_mode": {
            const compact = (payload as { compact: boolean }).compact;
            const cur = useSessionStore.getState().session;
            return {
              ...(cur ?? boot.session),
              compact_mode: compact,
            };
          }
          default:
            return null;
        }
      },
      { shouldMockEvents: true },
    );

    render(<App />);

    // 1. PreCallView detects missing Local model & Cloud WS readiness.
    await screen.findByText("Thiếu mô hình Local");
    expect(screen.getByText(/Moonshine Streaming Tiny Vietnamese/i)).toBeTruthy();

    const sttSelect = screen.getByLabelText("Chế độ STT");
    fireEvent.change(sttSelect, { target: { value: "cloud_ws" } });
    await screen.findByText("Thiếu Cloud STT API Key");
    await screen.findByText("Auto-Fallback Local chưa đủ mô hình");

    // Jump to Settings via quick button.
    fireEvent.click(screen.getByRole("button", { name: "Cấu hình Cloud STT" }));
    await screen.findByText(/Tự động dự phòng 5s/i);

    // 2. Cloud STT endpoint override saves cleanly.
    const endpointInput = screen.getByLabelText("Cloud STT Endpoint Override");
    fireEvent.change(endpointInput, { target: { value: "wss://proxy.example.com/v1/listen" } });
    fireEvent.click(screen.getByRole("button", { name: "Lưu cài đặt" }));
    await waitFor(() => {
      expect(savedEndpoint).toBe("wss://proxy.example.com/v1/listen");
    });

    // 3. Model Manager: Verify SHA-256 -> displays hash summary -> Delete removes model.
    fireEvent.click(screen.getByRole("button", { name: "Xác thực SHA-256 silero-vad" }));
    await screen.findByText("Đã xác thực SHA-256");
    await screen.findByText(/SHA-256 \(1 tệp - Hợp lệ\)/i);

    fireEvent.click(screen.getByRole("button", { name: "Xóa mô hình silero-vad" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Xóa mô hình silero-vad" })).toBeNull();
    });

    // 4. Multi-file download progress & Cancel Download button.
    const downloadBtns = screen.getAllByRole("button", { name: "Tải & xác thực SHA256" });
    fireEvent.click(downloadBtns[1]); // moonshine-streaming-tiny-vi
    await events.modelDownloadProgressEvent.emit({
      model_id: "moonshine-streaming-tiny-vi",
      file_name: "decoder_model_merged.onnx",
      file_index: 2,
      file_count: 3,
      downloaded_bytes: 12_000_000,
      total_bytes: 24_000_000,
      overall_downloaded_bytes: 36_000_000,
      overall_total_bytes: 68_000_000,
      completed: false,
      error: null,
    });
    await screen.findByText(/Tệp 2\/3: decoder_model_merged\.onnx/i);
    fireEvent.click(screen.getByRole("button", { name: "Hủy tải moonshine-streaming-tiny-vi" }));
    await waitFor(() => {
      expect(cancelledIds).toEqual(["moonshine-streaming-tiny-vi"]);
    });

    // 5. Non-commercial license checkbox gate unlocks opt-in download.
    fireEvent.click(screen.getByRole("tab", { name: "Opt-In Phi thương mại" }));
    const blockedBtn = await screen.findByRole("button", { name: "Cần xác nhận giấy phép" });
    expect((blockedBtn as HTMLButtonElement).disabled).toBe(true);

    fireEvent.click(screen.getByLabelText("Tôi hiểu và chấp nhận điều khoản phi thương mại"));
    await waitFor(() => {
      const unlockedBtn = screen.getByRole("button", { name: "Tải & xác thực SHA256" });
      expect((unlockedBtn as HTMLButtonElement).disabled).toBe(false);
    });

    // 6. Start Cloud WS call -> live auto-fallback event switches badge to Local (Fallback) in standard and compact views.
    fireEvent.click(screen.getByRole("tab", { name: "Chuẩn bị" }));
    fireEvent.click(screen.getByRole("button", { name: /Bắt đầu ghi/i }));
    await screen.findByText("Chế độ: Cloud WS");

    await events.sessionStateEvent.emit({
      state: "recording",
      meeting_id: "live-cloud-p4",
      stt_mode: "local",
      fallback_notice:
        "Kết nối Cloud STT bị gián đoạn; đã tự động chuyển sang Local STT mà không gián đoạn ghi âm.",
      error_message: null,
    });
    await screen.findByText("Chế độ: Local (Fallback)");
    await screen.findByText(/đã tự động chuyển sang Local STT/i);

    fireEvent.click(screen.getByRole("button", { name: "Thu gọn nổi" }));
    await waitFor(() => {
      expect(screen.getByLabelText("Trạng thái động cơ STT").textContent).toBe("Local (Fallback)");
    });
  });
});
