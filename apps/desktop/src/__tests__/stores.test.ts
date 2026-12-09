import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import {
  events,
  type AppSettingsDto,
  type BootstrapStateDto,
  type CoachingCard,
  type McpInvocationRecord,
  type MeetingDetailDto,
  type MeetingMetrics,
  type ModelStatusDto,
  type SaveAppSettingsInput,
  type SessionSnapshotDto,
  type StartMeetingRequest,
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
              fallback_notice: null,
              recovered_meetings: [],
              metrics: zeroMetrics,
            } satisfies SessionSnapshotDto;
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

  it("handles Ask AI invocation and MCP proposal approval cleanly", async () => {
    mockIPC(
      (cmd, payload) => {
        if (cmd === "ask_ai_now") {
          const question = (payload as { question: string }).question;
          return {
            id: "card-ask-1",
            kind: "manual_answer",
            title: "Cau tra loi nhanh",
            content: `Tom tat cho: ${question}`,
            source_mcp_invocation_ids: [],
            created_at_ms: 4200,
            triggered_by_segment_id: null,
          } satisfies CoachingCard;
        }
        if (cmd === "approve_mcp_tool") {
          const proposalId = (payload as { proposalId: string }).proposalId;
          return {
            id: proposalId,
            origin: "ask_ai",
            parent_ask_id: "ask-1",
            server_id: "crm",
            tool_name: "lookup_account",
            arguments_json: "{\"account\":\"Acme\"}",
            status: "completed",
            result_summary: "Active enterprise plan",
            raw_result_json: "{\"tier\":\"enterprise\"}",
            duration_ms: 120,
            created_at_ms: 4100,
          } satisfies McpInvocationRecord;
        }
        return null;
      },
      { shouldMockEvents: true },
    );

    unlistenFns.push(await useIntelligenceStore.getState().bindEventListeners());
    await events.mcpProposalEvent.emit({
      proposal: {
        id: "prop-1",
        origin: "ask_ai",
        parent_ask_id: "ask-1",
        server_id: "crm",
        tool_name: "lookup_account",
        arguments_json: "{\"account\":\"Acme\"}",
        reason: "Kiem tra goi dich vu hien tai",
        created_at_ms: 4000,
      },
    });
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(1);

    await useIntelligenceStore.getState().approveMcpTool("prop-1");
    expect(useIntelligenceStore.getState().pendingProposals).toHaveLength(0);
    expect(useIntelligenceStore.getState().invocations[0]?.status).toBe("completed");

    const card = await useIntelligenceStore.getState().askAiNow("Gia han hop dong bao lau?");
    expect(card?.id).toBe("card-ask-1");
    expect(useIntelligenceStore.getState().cards.some((c) => c.id === "card-ask-1")).toBe(true);
  });
});
