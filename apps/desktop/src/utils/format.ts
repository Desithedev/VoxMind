import type {
  AudioMeterReading,
  LanguageMode,
  McpInvocationOrigin,
  McpServerStateDto,
  SessionState,
  SpeakerChannel,
  SttMode,
  ToolPolicyDto,
  VietnameseLocalPipeline,
} from "../bindings";

/** Formats elapsed or relative milliseconds into `MM:SS` or `HH:MM:SS`. */
export function formatDurationMs(ms: number): string {
  const safeMs = Number.isFinite(ms) && ms > 0 ? Math.floor(ms) : 0;
  const totalSeconds = Math.floor(safeMs / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const mm = String(minutes).padStart(2, "0");
  const ss = String(seconds).padStart(2, "0");
  if (hours > 0) {
    return `${hours}:${mm}:${ss}`;
  }
  return `${mm}:${ss}`;
}

/** Formats Unix epoch milliseconds using Vietnamese locale date-time formatting. */
export function formatDateTime(epochMs: number): string {
  if (!Number.isFinite(epochMs) || epochMs <= 0) {
    return "--";
  }
  return new Intl.DateTimeFormat("vi-VN", {
    dateStyle: "short",
    timeStyle: "short",
  }).format(new Date(epochMs));
}

/** Formats byte counts into readable B/KB/MB/GB sizes. */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  const kb = 1024;
  const mb = 1024 * 1024;
  const gb = 1024 * 1024 * 1024;
  if (bytes >= gb) {
    return `${(bytes / gb).toFixed(2)} GB`;
  }
  if (bytes >= mb) {
    return `${Math.max(1, Math.round(bytes / mb))} MB`;
  }
  if (bytes >= kb) {
    return `${(bytes / kb).toFixed(1)} KB`;
  }
  return `${Math.round(bytes)} B`;
}

/** Returns required local STT manifest model IDs matching `stt_engine::required_model_ids_for_config`. */
export function requiredModelIdsForConfig(
  language: LanguageMode,
  viPipeline: VietnameseLocalPipeline,
): string[] {
  switch (language) {
    case "vietnamese":
      switch (viPipeline) {
        case "moonshine_base_vi":
          return ["silero-vad", "moonshine-base-vi"];
        case "zipformer_vi_streaming":
          return ["silero-vad", "zipformer-30m-rnnt-streaming-6000h"];
        case "mit_moonshine_streaming":
          return ["silero-vad", "whisper-small-vi"];
        case "mit_moonshine_plus_whisper_turbo":
          return ["silero-vad", "whisper-small-vi", "whisper-large-v3-turbo-int8"];
        case "opt_in_non_commercial_zipformer_moonshine":
          return ["silero-vad", "zipformer-30m-rnnt-streaming-6000h", "moonshine-base-vi"];
      }
      break;
    case "english":
      return ["silero-vad", "whisper-small-en"];
    case "bilingual":
      return ["silero-vad", "whisper-large-v3-turbo-int8"];
  }
  return ["silero-vad", "moonshine-base-vi"];
}

/** Returns a live STT engine badge label, distinguishing Cloud->Local failover. */
export function sttModeBadgeLabel(
  sttMode: SttMode | undefined,
  fallbackNotice: string | null | undefined,
): string {
  if (sttMode === "cloud_ws") {
    return "Cloud WS";
  }
  if (
    sttMode === "local" &&
    fallbackNotice &&
    /Cloud STT|Local STT|chuyển sang Local/i.test(fallbackNotice)
  ) {
    return "Local (Fallback)";
  }
  return "Local";
}

/** Formats a long SHA-256 hex digest into a compact display snippet. */
export function shortSha256(hex: string): string {
  if (hex.length <= 20) {
    return hex;
  }
  return `${hex.slice(0, 12)}...${hex.slice(-8)}`;
}

/** Converts an RMS reading into a perceptually scaled 0-100 meter percentage. */
export function meterPercent(reading: AudioMeterReading | null): number {
  const rms = reading?.rms ?? 0;
  if (!Number.isFinite(rms) || rms <= 0) {
    return 0;
  }
  return Math.min(100, Math.round(Math.sqrt(rms) * 140));
}

/** Returns a concise Vietnamese label for the dual-channel speaker identity. */
export function speakerLabel(channel: SpeakerChannel): string {
  return channel === "you" ? "Bạn" : "Họ";
}

/** Returns a readable Vietnamese status label for session lifecycle states. */
export function sessionStateLabel(state: SessionState | undefined): string {
  switch (state) {
    case "idle":
      return "Sẵn sàng";
    case "pre_call_ready":
      return "Chuẩn bị cuộc gọi";
    case "recording":
      return "Đang ghi trực tiếp";
    case "paused":
      return "Đang tạm dừng";
    case "finalizing":
      return "Đang hoàn tất";
    case "completed":
      return "Đã hoàn thành";
    case "recovered":
      return "Cần khôi phục";
    case "error":
      return "Lỗi phiên";
    default:
      return "Đang tải";
  }
}

/** Returns a concise label for MCP invocation origin. */
export function mcpOriginLabel(origin: McpInvocationOrigin): string {
  switch (origin) {
    case "auto_live":
      return "Tự động (Auto)";
    case "ask_ai":
      return "Hỏi AI (Ask AI)";
    case "pre_call":
      return "Trước cuộc gọi";
  }
}

/** Returns a readable Vietnamese label for MCP tool execution policies. */
export function toolPolicyLabel(policy: ToolPolicyDto): string {
  switch (policy) {
    case "auto_read_only":
      return "Tự chạy (Chỉ đọc)";
    case "require_approval":
      return "Cần duyệt 1 chạm";
    case "disabled":
      return "Tắt công cụ";
  }
}

/** Returns a readable Vietnamese label for MCP server runtime connection state. */
export function mcpServerStateLabel(state: McpServerStateDto): string {
  switch (state) {
    case "connected":
      return "Đã kết nối";
    case "crashed":
      return "Mất kết nối (tự nối lại)";
    case "failed":
      return "Lỗi kết nối";
    case "disconnected":
      return "Chưa kết nối";
  }
}
