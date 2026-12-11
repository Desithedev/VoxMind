import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import {
  events,
  type AppSettingsDto,
  type AskAiTurnResponseDto,
  type BootstrapStateDto,
  type CoachingCard,
  type McpInvocationRecord,
  type McpProposalResolutionDto,
  type McpServerDto,
  type McpServerTestResultDto,
  type MeetingDetailDto,
  type MeetingMetrics,
  type ModelStatusDto,
  type SaveAppSettingsInput,
  type SessionSnapshotDto,
  type SetMcpToolPolicyInput,
  type StartMeetingRequest,
  type UpsertMcpServerInput,
  type UpsertWebhookInput,
  type WebhookEndpointDto,
} from "../bindings";
import { useSessionStore } from "../stores/sessionStore";
import { useTranscriptStore } from "../stores/transcriptStore";
import { useIntelligenceStore } from "../stores/intelligenceStore";
import { useSettingsStore } from "../stores/settingsStore";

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

function makeDefaultSettings(overrides?: Partial<AppSettingsDto>): AppSettingsDto {
  return {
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
      name: "Fast Live Coach",
      provider: "open_ai_compatible",
      base_url: "https://api.openai.com/v1",
      model: "gpt-4o-mini",
      secret_ref: "llm_fast_api_key",
      temperature: 0.2,
      max_tokens: 512,
      has_api_key: false,
    },
    strong_llm: {
      id: "strong",
      name: "Strong Post-Call Summarizer",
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
    ...overrides,
  };
}

function makeModels(): ModelStatusDto[] {
  return [
    {
      id: "silero-vad",
      display_name: "Silero VAD v5",
      license: "mit",
      is_non_commercial: false,
      description: "MIT voice activity detector",
      approx_size_bytes: 2_000_000,
      source_repo: "snakers4/silero-vad",
      installed: true,
      missing_files: [],
      installed_bytes: 2_048_000,
      verified_sha256: false,
      file_hashes: {},
    },
    {
      id: "moonshine-tiny-vi",
      display_name: "Moonshine Tiny Vietnamese (MIT)",
      license: "mit",
      is_non_commercial: false,
      description: "MIT commercial-safe default Vietnamese ASR",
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
      description: "Non-commercial opt-in Vietnamese ASR",
      approx_size_bytes: 180_000_000,
      source_repo: "hynt/Zipformer-30M-RNNT-6000h",
      installed: false,
      missing_files: ["encoder.onnx"],
      installed_bytes: 0,
      verified_sha256: false,
      file_hashes: {},
    },
  ];
}

function makeMeetingDetail(
  id: string,
  status: "completed" | "recovered" = "completed",
): MeetingDetailDto {
  return {
    meeting: {
      id,
      title: "Trao doi hop dong Q4",
      started_at: 1_765_200_000_000,
      ended_at: 1_765_200_300_000,
      duration_ms: 300_000,
      status,
      stt_mode: "local",
      language_mode: "vietnamese",
      audio_path: null,
      pre_call_brief: "Chot SLA va ngan sach",
      metrics: { ...zeroMetrics, you_talk_ms: 45_000, them_talk_ms: 55_000, you_ratio: 0.45 },
    },
    transcript: [
      {
        session_id: id,
        segment_id: 1,
        channel: "them",
        text: "Chung ta can xem lai moc ban giao tuan sau.",
        is_final: true,
        start_ms: 1000,
        end_ms: 3800,
        language: "vi",
        engine: "moonshine-streaming-vi",
      },
    ],
    live_insights: [],
    mcp_invocations: [],
    summary: {
      narrative_overview: "Hai ben da thong nhat moc ban giao SLA Q4.",
      key_points: [{ timestamp_ms: 1000, text: "Thong nhat moc ban giao tuan sau" }],
      action_items: [
        {
          owner: "you",
          description: "Gui ban phu luc SLA trong thu Sau",
          due_date: "2026-12-11",
          priority: "high",
        },
      ],
    },
    summary_model_used: "claude-sonnet-4-5",
    summary_updated_at: 1_765_200_305_000,
    outbox_items: [],
  };
}

let unlistenFns: Array<() => void> = [];

beforeEach(() => {
  mockWindows("main");
  useTranscriptStore.getState().resetTranscript();
  useIntelligenceStore.getState().resetIntelligence();
});

afterEach(() => {
  for (const unlisten of unlistenFns) {
    unlisten();
  }
  unlistenFns = [];
  clearMocks();
});

describe("useTranscriptStore", () => {
  it("replaces partial hypothesis in-place with finalized segment of same segment_id across You/Them channels", async () => {
    mockIPC(() => null, { shouldMockEvents: true });
    unlistenFns.push(await useTranscriptStore.getState().bindEventListeners());

    await events.transcriptStreamEvent.emit({
      segment: {
        session_id: "m-1",
        segment_id: 10,
        channel: "you",
        text: "Xin chao anh",
        is_final: false,
        start_ms: 500,
        end_ms: 1200,
        language: "vi",
        engine: "moonshine-streaming-vi",
      },
    });
    await events.transcriptStreamEvent.emit({
      segment: {
        session_id: "m-1",
        segment_id: 10,
        channel: "you",
        text: "Xin chao anh Minh, hom nay minh trao doi nhe.",
        is_final: true,
        start_ms: 500,
        end_ms: 2100,
        language: "vi",
        engine: "whisper-turbo",
      },
    });
    await events.transcriptStreamEvent.emit({
      segment: {
        session_id: "m-1",
        segment_id: 11,
        channel: "them",
        text: "Vang, toi nghe ro.",
        is_final: true,
        start_ms: 2200,
        end_ms: 3100,
        language: "vi",
        engine: "whisper-turbo",
      },
    });
    // Out-of-order late partial for an already finalized segment must NOT downgrade it.
    useTranscriptStore.getState().upsertSegment({
      session_id: "m-1",
      segment_id: 10,
      channel: "you",
      text: "stale partial",
      is_final: false,
      start_ms: 500,
      end_ms: 1000,
      language: "vi",
      engine: "moonshine-streaming-vi",
    });

    const segments = useTranscriptStore.getState().segments;
    expect(segments).toHaveLength(2);
    expect(segments[0]).toMatchObject({
      segment_id: 10,
      channel: "you",
      is_final: true,
      text: "Xin chao anh Minh, hom nay minh trao doi nhe.",
      engine: "whisper-turbo",
    });
    expect(segments[1]).toMatchObject({
      segment_id: 11,
      channel: "them",
      is_final: true,
    });
  });
});

describe("useSessionStore", () => {
  it("transitions routes across recovered banner, pre-call, live-call (recording/paused), and post-call", async () => {
    const capturedCommands: string[] = [];
    let currentSettings = makeDefaultSettings();

    const recoveredSession: SessionSnapshotDto = {
      state: "recovered",
      active_meeting_id: null,
      active_title: null,
      stt_mode: "local",
      language_mode: "vietnamese",
      compact_mode: false,
      fallback_notice: "Phat hien 1 phien bi gian doan",
      recovered_meetings: [
        {
          id: "rec-1",
          title: "Cuoc hop bi ngat ket noi",
          started_at: 1_765_190_000_000,
          ended_at: null,
          duration_ms: 120_000,
          status: "recovered",
          stt_mode: "local",
          language_mode: "vietnamese",
          audio_path: null,
          pre_call_brief: "",
          metrics: zeroMetrics,
        },
      ],
      metrics: zeroMetrics,
    };

    mockIPC(
      (cmd, payload) => {
        capturedCommands.push(cmd);
        switch (cmd) {
          case "bootstrap_state": {
            const boot: BootstrapStateDto = {
              session: recoveredSession,
              settings: currentSettings,
              audio_devices: {
                inputs: [
                  {
                    id: "mic-1",
                    name: "USB Mic",
                    is_default: true,
                    sample_rate: 48000,
                    channels: 1,
                  },
                ],
                outputs: [
                  {
                    id: "spk-1",
                    name: "Desktop Speakers",
                    is_default: true,
                    sample_rate: 48000,
                    channels: 2,
                  },
                ],
              },
              models: makeModels(),
              webhooks: [],
              mcp_servers: [],
              recent_meetings: [],
            };
            return boot;
          }
          case "dismiss_recovery":
            return {
              ...recoveredSession,
              state: "idle",
              recovered_meetings: [],
              fallback_notice: null,
            } satisfies SessionSnapshotDto;
          case "start_meeting": {
            const req = (payload as { request: StartMeetingRequest }).request;
            return {
              state: "recording",
              active_meeting_id: "live-1",
              active_title: req.title,
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: false,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            } satisfies SessionSnapshotDto;
          }
          case "pause_meeting":
            return {
              state: "paused",
              active_meeting_id: "live-1",
              active_title: "Daily Sync",
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: false,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            } satisfies SessionSnapshotDto;
          case "resume_meeting":
            return {
              state: "recording",
              active_meeting_id: "live-1",
              active_title: "Daily Sync",
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: false,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            } satisfies SessionSnapshotDto;
          case "set_compact_mode": {
            const compact = (payload as { compact: boolean }).compact;
            return {
              state: "recording",
              active_meeting_id: "live-1",
              active_title: "Daily Sync",
              stt_mode: "local",
              language_mode: "vietnamese",
              compact_mode: compact,
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            } satisfies SessionSnapshotDto;
          }
          case "stop_meeting":
            return makeMeetingDetail("live-1", "completed");
          case "list_meetings":
            return [makeMeetingDetail("live-1", "completed").meeting];
          case "get_settings":
            return currentSettings;
          default:
            return null;
        }
      },
      { shouldMockEvents: true },
    );

    const boot = await useSessionStore.getState().bootstrap();
    expect(boot?.session.state).toBe("recovered");
    expect(useSessionStore.getState().activeRoute).toBe("pre_call");
    expect(useSessionStore.getState().session?.recovered_meetings).toHaveLength(1);

    await useSessionStore.getState().dismissRecovery();
    expect(useSessionStore.getState().session?.state).toBe("idle");
    expect(useSessionStore.getState().session?.recovered_meetings).toHaveLength(0);

    await useSessionStore.getState().startMeeting({
      title: "Daily Sync",
      pre_call_brief: "Review tien do sprint",
      stt_mode: null,
      language_mode: null,
      vi_pipeline: null,
      non_commercial_license_accepted: null,
      input_device_id: "mic-1",
      output_device_id: "spk-1",
    });
    expect(useSessionStore.getState().session?.state).toBe("recording");
    expect(useSessionStore.getState().activeRoute).toBe("live_call");

    await useSessionStore.getState().pauseMeeting();
    expect(useSessionStore.getState().session?.state).toBe("paused");
    expect(useSessionStore.getState().activeRoute).toBe("live_call");

    await useSessionStore.getState().resumeMeeting();
    expect(useSessionStore.getState().session?.state).toBe("recording");

    await useSessionStore.getState().stopMeeting();
    expect(useSessionStore.getState().session?.state).toBe("completed");
    expect(useSessionStore.getState().activeRoute).toBe("post_call");
    expect(useSessionStore.getState().activeMeetingDetail?.meeting.id).toBe("live-1");
    expect(capturedCommands).toContain("stop_meeting");
  });

  it("syncs stt_mode from cloud_ws to local when sessionStateEvent signals mid-call auto-fallback", async () => {
    mockIPC(
      (cmd, payload) => {
        if (cmd === "start_meeting") {
          const req = (payload as { request: StartMeetingRequest }).request;
          return {
            state: "recording",
            active_meeting_id: "live-cloud-1",
            active_title: req.title,
            stt_mode: "cloud_ws",
            language_mode: "vietnamese",
            compact_mode: false,
            fallback_notice: null,
            recovered_meetings: [],
            metrics: zeroMetrics,
          } satisfies SessionSnapshotDto;
        }
        return null;
      },
      { shouldMockEvents: true },
    );

    unlistenFns.push(await useSessionStore.getState().bindEventListeners());
    await useSessionStore.getState().startMeeting({
      title: "Cloud Fallback Sync",
      pre_call_brief: "",
      stt_mode: "cloud_ws",
      language_mode: "vietnamese",
      vi_pipeline: null,
      non_commercial_license_accepted: null,
      input_device_id: null,
      output_device_id: null,
    });
    expect(useSessionStore.getState().session?.stt_mode).toBe("cloud_ws");

    await events.sessionStateEvent.emit({
      state: "recording",
      meeting_id: "live-cloud-1",
      stt_mode: "local",
      fallback_notice:
        "Kết nối Cloud STT bị gián đoạn; đã tự động chuyển sang Local STT mà không gián đoạn ghi âm.",
      error_message: null,
    });

    expect(useSessionStore.getState().session?.stt_mode).toBe("local");
    expect(useSessionStore.getState().session?.fallback_notice).toContain(
      "đã tự động chuyển sang Local STT",
    );
    expect(useSessionStore.getState().activeRoute).toBe("live_call");
  });
});

describe("useSettingsStore & useIntelligenceStore", () => {
  it("separates MIT vs opt-in non-commercial models and keeps raw secrets strictly out of store state", async () => {
    const captured: {
      settingsInput: SaveAppSettingsInput | null;
      webhookInput: UpsertWebhookInput | null;
    } = {
      settingsInput: null,
      webhookInput: null,
    };

    mockIPC((cmd, payload) => {
      switch (cmd) {
        case "save_settings": {
          const wrapped = payload as { input: SaveAppSettingsInput };
          captured.settingsInput = wrapped.input;
          return makeDefaultSettings({
            non_commercial_license_accepted:
              wrapped.input.settings.non_commercial_license_accepted,
            fast_llm: {
              ...wrapped.input.settings.fast_llm,
              has_api_key: Boolean(wrapped.input.fast_llm_api_key),
            },
            strong_llm: {
              ...wrapped.input.settings.strong_llm,
              has_api_key: Boolean(wrapped.input.strong_llm_api_key),
            },
            has_cloud_stt_api_key: Boolean(wrapped.input.cloud_stt_api_key),
          });
        }
        case "upsert_webhook_endpoint": {
          const wrapped = payload as { input: UpsertWebhookInput };
          captured.webhookInput = wrapped.input;
          const sanitized: WebhookEndpointDto = {
            id: wrapped.input.id,
            name: wrapped.input.name,
            platform: wrapped.input.platform,
            url: wrapped.input.url,
            secret_ref: wrapped.input.secret_ref,
            enabled: wrapped.input.enabled,
            auto_send_on_complete: wrapped.input.auto_send_on_complete,
            has_secret: Boolean(wrapped.input.secret),
          };
          return [sanitized];
        }
        default:
          return null;
      }
    });

    const initialSettings = makeDefaultSettings();
    useSettingsStore.getState().hydrateFromBootstrap(initialSettings, makeModels(), []);

    const models = useSettingsStore.getState().models;
    const mitModels = models.filter((m) => !m.is_non_commercial);
    const optInModels = models.filter((m) => m.is_non_commercial);
    expect(mitModels.map((m) => m.id)).toContain("moonshine-tiny-vi");
    expect(optInModels.map((m) => m.id)).toContain("zipformer-vi-30m");

    useSettingsStore.getState().setActiveModelTab("non_commercial");
    expect(useSettingsStore.getState().activeModelTab).toBe("non_commercial");

    const rawFastKey = "sk-super-secret-fast-key-999";
    const rawWebhookSecret = "whsec-super-secret-hmac-888";

    await useSettingsStore.getState().saveSettings({
      settings: {
        ...initialSettings,
        non_commercial_license_accepted: true,
      },
      fast_llm_api_key: rawFastKey,
      strong_llm_api_key: null,
      cloud_stt_api_key: null,
    });

    await useSettingsStore.getState().upsertWebhook({
      id: "wh-1",
      name: "n8n Automation",
      platform: "n8n",
      url: "https://hooks.example.com/call-complete",
      secret_ref: "webhook_wh_1",
      enabled: true,
      auto_send_on_complete: true,
      secret: rawWebhookSecret,
    });

    expect(captured.settingsInput?.fast_llm_api_key).toBe(rawFastKey);
    expect(captured.webhookInput?.secret).toBe(rawWebhookSecret);

    const serializedStore = JSON.stringify(useSettingsStore.getState());
    expect(serializedStore).not.toContain(rawFastKey);
    expect(serializedStore).not.toContain(rawWebhookSecret);
    expect(useSettingsStore.getState().settings?.fast_llm.has_api_key).toBe(true);
    expect(useSettingsStore.getState().webhooks[0]?.has_secret).toBe(true);
  });

  it("handles Ask AI AwaitingToolApproval pause/resume on Approve and Reject plus MCP server CRUD without leaking Bearer tokens", async () => {
    const rawMcpToken = "mcp-secret-bearer-token-never-in-store";
    let serversState: McpServerDto[] = [];

    mockIPC(
      (cmd, payload) => {
        if (cmd === "ask_ai_now") {
          const question = (payload as { question: string }).question;
          if (question.includes("CRM")) {
            return {
              ask_id: "ask-1",
              state: {
                state: "awaiting_tool_approval",
                ask_id: "ask-1",
                pending_proposal_id: "prop-1",
              },
              card: null,
              pending_proposal: {
                id: "prop-1",
                origin: "ask_ai",
                parent_ask_id: "ask-1",
                server_id: "crm",
                tool_name: "create_crm_note",
                arguments_json: "{\"account\":\"Acme\"}",
                reason: "Ghi nhan thong tin gia han",
                created_at_ms: 4000,
              },
              mcp_records: [],
            } satisfies AskAiTurnResponseDto;
          }
          return {
            ask_id: "ask-direct",
            state: { state: "completed" },
            card: {
              id: "card-ask-direct",
              kind: "manual_answer",
              title: "Cau tra loi nhanh",
              content: `Tom tat cho: ${question}`,
              source_mcp_invocation_ids: [],
              created_at_ms: 4200,
              triggered_by_segment_id: null,
            } satisfies CoachingCard,
            pending_proposal: null,
            mcp_records: [],
          } satisfies AskAiTurnResponseDto;
        }
        if (cmd === "approve_mcp_tool") {
          const proposalId = (payload as { proposalId: string }).proposalId;
          const record: McpInvocationRecord = {
            id: proposalId,
            origin: "ask_ai",
            parent_ask_id: "ask-1",
            server_id: "crm",
            tool_name: "create_crm_note",
            arguments_json: "{\"account\":\"Acme\"}",
            status: "completed",
            result_summary: "Active enterprise plan",
            raw_result_json: "{\"tier\":\"enterprise\"}",
            duration_ms: 120,
            created_at_ms: 4100,
          };
          return {
            record,
            resumed_ask_ai: {
              ask_id: "ask-1",
              state: { state: "completed" },
              card: {
                id: "card-ask-1",
                kind: "manual_answer",
                title: "Cap nhat CRM",
                content: "Da luu ghi chu CRM thanh cong.",
                source_mcp_invocation_ids: [proposalId],
                created_at_ms: 4150,
                triggered_by_segment_id: null,
              },
              pending_proposal: null,
              mcp_records: [],
            },
          } satisfies McpProposalResolutionDto;
        }
        if (cmd === "reject_mcp_tool") {
          const proposalId = (payload as { proposalId: string }).proposalId;
          return {
            record: {
              id: proposalId,
              origin: "auto_live",
              parent_ask_id: null,
              server_id: "crm",
              tool_name: "delete_draft",
              arguments_json: "{}",
              status: "rejected",
              result_summary: "User rejected MCP tool proposal.",
              raw_result_json: null,
              duration_ms: 0,
              created_at_ms: 4300,
            },
            resumed_ask_ai: null,
          } satisfies McpProposalResolutionDto;
        }
        if (cmd === "upsert_mcp_server") {
          const input = (payload as { input: UpsertMcpServerInput }).input;
          const hasToken = Boolean(input.auth_token && input.auth_token.trim().length > 0);
          const dto: McpServerDto = {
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
          serversState = [dto];
          return serversState;
        }
        if (cmd === "test_mcp_server") {
          const serverId = (payload as { serverId: string }).serverId;
          serversState = serversState.map((s) =>
            s.id === serverId
              ? {
                  ...s,
                  state: "connected",
                  tools: [
                    {
                      server_id: serverId,
                      tool_name: "lookup_account",
                      description: "Read account details",
                      input_schema_json: "{}",
                      read_only_hint: true,
                      effective_policy: "auto_read_only",
                    },
                  ],
                }
              : s,
          );
          return {
            server_id: serverId,
            ok: true,
            state: "connected",
            tool_count: 1,
            tools: serversState[0]?.tools ?? [],
            error: null,
          } satisfies McpServerTestResultDto;
        }
        if (cmd === "list_mcp_servers") {
          return serversState;
        }
        if (cmd === "set_mcp_tool_policy") {
          const input = (payload as { input: SetMcpToolPolicyInput }).input;
          serversState = serversState.map((s) =>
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
          return serversState[0];
        }
        if (cmd === "delete_mcp_server") {
          serversState = [];
          return serversState;
        }
        return null;
      },
      { shouldMockEvents: true },
    );

    unlistenFns.push(await useIntelligenceStore.getState().bindEventListeners());

    // 1. Ask AI pauses in AwaitingToolApproval -> Approve resumes & produces grounded card.
    const pausedTurn = await useIntelligenceStore.getState().askAiNow("Cap nhat ghi chu CRM");
    expect(pausedTurn?.state.state).toBe("awaiting_tool_approval");
    expect(useIntelligenceStore.getState().askAiTurnState?.state).toBe("awaiting_tool_approval");
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(1);

    const approved = await useIntelligenceStore.getState().approveMcpTool("prop-1");
    expect(approved?.record.status).toBe("completed");
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(0);
    expect(useIntelligenceStore.getState().askAiTurnState?.state).toBe("completed");
    expect(
      useIntelligenceStore.getState().cards.some(
        (c) => c.id === "card-ask-1" && c.source_mcp_invocation_ids.includes("prop-1"),
      ),
    ).toBe(true);

    // 2. AutoLive proposal rejected via rejectMcpTool.
    await events.mcpProposalEvent.emit({
      proposal: {
        id: "prop-auto-2",
        origin: "auto_live",
        parent_ask_id: null,
        server_id: "crm",
        tool_name: "delete_draft",
        arguments_json: "{}",
        reason: "Xoa ban nhap cu",
        created_at_ms: 4250,
      },
    });
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(1);
    const rejected = await useIntelligenceStore.getState().rejectMcpTool("prop-auto-2");
    expect(rejected?.record.status).toBe("rejected");
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(0);

    // 3. MCP server CRUD + Test + Policy without ever leaking raw Bearer token in store.
    await useSettingsStore.getState().upsertMcpServer({
      id: "notion",
      name: "Notion Remote",
      enabled: true,
      default_tool_policy: null,
      tool_policies: {},
      transport: {
        type: "streamable_http",
        url: "https://mcp.notion.example.com/v1",
        auth_secret_ref: "mcp_notion",
      },
      auth_token: rawMcpToken,
    });
    expect(useSettingsStore.getState().mcpServers[0]?.has_auth_token).toBe(true);
    expect(JSON.stringify(useSettingsStore.getState())).not.toContain(rawMcpToken);

    const testRes = await useSettingsStore.getState().testMcpServer("notion");
    expect(testRes?.ok).toBe(true);
    expect(useSettingsStore.getState().mcpServers[0]?.tools).toHaveLength(1);

    await useSettingsStore.getState().setMcpToolPolicy({
      server_id: "notion",
      tool_name: "lookup_account",
      policy: "disabled",
    });
    expect(useSettingsStore.getState().mcpServers[0]?.tools[0]?.effective_policy).toBe("disabled");

    await useSettingsStore.getState().deleteMcpServer("notion");
    expect(useSettingsStore.getState().mcpServers).toHaveLength(0);
  });

  it("handles multi-file model download progress, verifyModel, deleteModel, and cancelModelDownload", async () => {
    const cancelledModels: string[] = [];
    mockIPC(
      (cmd, payload) => {
        if (cmd === "verify_model") {
          const modelId = (payload as { modelId: string }).modelId;
          return {
            ...makeModels()[0],
            id: modelId,
            installed: true,
            verified_sha256: true,
            installed_bytes: 2_300_000,
            file_hashes: { "silero_vad.onnx": "abcdef0123456789abcdef0123456789" },
          } satisfies ModelStatusDto;
        }
        if (cmd === "delete_model") {
          const modelId = (payload as { modelId: string }).modelId;
          return {
            ...makeModels()[0],
            id: modelId,
            installed: false,
            verified_sha256: false,
            installed_bytes: 0,
            missing_files: ["silero_vad.onnx"],
            file_hashes: {},
          } satisfies ModelStatusDto;
        }
        if (cmd === "cancel_model_download") {
          const modelId = (payload as { modelId: string }).modelId;
          cancelledModels.push(modelId);
          return true;
        }
        return null;
      },
      { shouldMockEvents: true },
    );

    useSettingsStore.getState().hydrateFromBootstrap(makeDefaultSettings(), makeModels(), []);
    unlistenFns.push(await useSettingsStore.getState().bindEventListeners());

    await events.modelDownloadProgressEvent.emit({
      model_id: "zipformer-vi-30m",
      file_name: "encoder.onnx",
      file_index: 1,
      file_count: 4,
      downloaded_bytes: 1_048_576,
      total_bytes: 2_097_152,
      overall_downloaded_bytes: 1_048_576,
      overall_total_bytes: 8_388_608,
      completed: false,
      error: null,
    });
    expect(useSettingsStore.getState().downloadProgress["zipformer-vi-30m"]).toMatchObject({
      file_index: 1,
      file_count: 4,
      overall_downloaded_bytes: 1_048_576,
      overall_total_bytes: 8_388_608,
    });

    const verified = await useSettingsStore.getState().verifyModel("silero-vad");
    expect(verified?.verified_sha256).toBe(true);
    expect(
      useSettingsStore.getState().models.find((m) => m.id === "silero-vad")?.file_hashes[
        "silero_vad.onnx"
      ],
    ).toBe("abcdef0123456789abcdef0123456789");

    const deleted = await useSettingsStore.getState().deleteModel("silero-vad");
    expect(deleted?.installed).toBe(false);
    expect(
      useSettingsStore.getState().models.find((m) => m.id === "silero-vad")?.installed,
    ).toBe(false);

    const cancelled = await useSettingsStore.getState().cancelModelDownload("zipformer-vi-30m");
    expect(cancelled).toBe(true);
    expect(cancelledModels).toEqual(["zipformer-vi-30m"]);
  });

  it("refreshes local model catalog automatically when saveSettings changes models_dir", async () => {
    let listModelsCalls = 0;
    const refreshedModels: ModelStatusDto[] = [
      {
        id: "silero-vad",
        display_name: "Silero VAD v5",
        license: "mit",
        is_non_commercial: false,
        description: "MIT voice activity detector",
        approx_size_bytes: 2_000_000,
        source_repo: "k2-fsa/sherpa-onnx",
        installed: false,
        missing_files: ["silero_vad.onnx"],
        installed_bytes: 0,
        verified_sha256: false,
        file_hashes: {},
      },
    ];

    mockIPC((cmd, payload) => {
      if (cmd === "save_settings") {
        const wrapped = payload as { input: SaveAppSettingsInput };
        return wrapped.input.settings;
      }
      if (cmd === "list_models") {
        listModelsCalls += 1;
        return refreshedModels;
      }
      return null;
    });

    const initial = makeDefaultSettings({ models_dir: "C:/call-agent/models-a" });
    useSettingsStore.getState().hydrateFromBootstrap(initial, makeModels(), []);
    useSettingsStore.getState().setDownloadProgress({
      model_id: "silero-vad",
      file_name: "silero_vad.onnx",
      file_index: 1,
      file_count: 1,
      downloaded_bytes: 100,
      total_bytes: 100,
      overall_downloaded_bytes: 100,
      overall_total_bytes: 100,
      completed: true,
      error: null,
    });

    await useSettingsStore.getState().saveSettings({
      settings: { ...initial, models_dir: "D:/custom-models" },
      fast_llm_api_key: null,
      strong_llm_api_key: null,
      cloud_stt_api_key: null,
    });

    expect(listModelsCalls).toBe(1);
    expect(useSettingsStore.getState().settings?.models_dir).toBe("D:/custom-models");
    expect(useSettingsStore.getState().models).toEqual(refreshedModels);
    expect(useSettingsStore.getState().downloadProgress).toEqual({});
    expect(useSettingsStore.getState().error).toBeNull();
  });

  it("surfaces listModels error while keeping saved settings when models_dir refresh fails", async () => {
    mockIPC((cmd, payload) => {
      if (cmd === "save_settings") {
        const wrapped = payload as { input: SaveAppSettingsInput };
        return wrapped.input.settings;
      }
      if (cmd === "list_models") {
        throw new Error("permission denied on models_dir");
      }
      return null;
    });

    const initial = makeDefaultSettings({ models_dir: "C:/call-agent/models-a" });
    useSettingsStore.getState().hydrateFromBootstrap(initial, makeModels(), []);

    const saved = await useSettingsStore.getState().saveSettings({
      settings: { ...initial, models_dir: "Z:/inaccessible-models" },
      fast_llm_api_key: null,
      strong_llm_api_key: null,
      cloud_stt_api_key: null,
    });

    expect(saved?.models_dir).toBe("Z:/inaccessible-models");
    expect(useSettingsStore.getState().settings?.models_dir).toBe("Z:/inaccessible-models");
    expect(useSettingsStore.getState().error).toContain("permission denied");
  });
});
