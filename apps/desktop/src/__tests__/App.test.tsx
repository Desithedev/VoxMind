import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { App } from "../App";
import { events, type BootstrapStateDto, type MeetingMetrics } from "../bindings";
import { useIntelligenceStore } from "../stores/intelligenceStore";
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

function makeBootstrap(): BootstrapStateDto {
  return {
    session: {
      state: "idle",
      active_meeting_id: null,
      active_title: null,
      stt_mode: "local",
      language_mode: "vietnamese",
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
      },
    ],
    webhooks: [],
    recent_meetings: [],
  };
}

beforeEach(() => {
  mockWindows("main");
  useTranscriptStore.getState().resetTranscript();
  useIntelligenceStore.getState().resetIntelligence();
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
});
