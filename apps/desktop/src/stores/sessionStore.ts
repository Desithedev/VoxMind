import { create } from "zustand";
import {
  commands,
  events,
  type AudioDevicesDto,
  type AudioMeterReading,
  type BootstrapStateDto,
  type ExportMarkdownResultDto,
  type LanguageMode,
  type MeetingDetailDto,
  type MeetingRecordDto,
  type MeetingSearchHitDto,
  type SessionSnapshotDto,
  type SessionState,
  type StartMeetingRequest,
  type SummaryDocument,
  type WebhookOutboxDto,
} from "../bindings";
import { formatAppError } from "./errorFormat";
import { useIntelligenceStore } from "./intelligenceStore";
import { useSettingsStore } from "./settingsStore";
import { useTranscriptStore } from "./transcriptStore";

export type DesktopRoute = "pre_call" | "live_call" | "post_call" | "history" | "settings";

export interface SessionStoreState {
  activeRoute: DesktopRoute;
  session: SessionSnapshotDto | null;
  audioDevices: AudioDevicesDto;
  audioMeters: {
    you: AudioMeterReading | null;
    them: AudioMeterReading | null;
  };
  previewActive: boolean;
  compactMode: boolean;
  activeMeetingDetail: MeetingDetailDto | null;
  recentMeetings: MeetingRecordDto[];
  searchQuery: string;
  searchHits: MeetingSearchHitDto[];
  lastExportResult: ExportMarkdownResultDto | null;
  bootstrapped: boolean;
  busy: boolean;
  error: string | null;
  clearError: () => void;
  setRoute: (route: DesktopRoute) => void;
  bootstrap: () => Promise<BootstrapStateDto | null>;
  refreshAudioDevices: () => Promise<AudioDevicesDto | null>;
  enterPreCall: () => Promise<SessionSnapshotDto | null>;
  startAudioPreview: (
    inputDeviceId: string | null,
    outputDeviceId: string | null,
  ) => Promise<void>;
  stopAudioPreview: () => Promise<void>;
  startMeeting: (request: StartMeetingRequest) => Promise<SessionSnapshotDto | null>;
  pauseMeeting: () => Promise<SessionSnapshotDto | null>;
  resumeMeeting: () => Promise<SessionSnapshotDto | null>;
  stopMeeting: () => Promise<MeetingDetailDto | null>;
  switchLanguage: (language: LanguageMode) => Promise<SessionSnapshotDto | null>;
  finalizeRecoveredMeeting: (meetingId: string) => Promise<MeetingDetailDto | null>;
  dismissRecovery: () => Promise<SessionSnapshotDto | null>;
  setCompactMode: (compact: boolean) => Promise<void>;
  loadRecentMeetings: (limit?: number, offset?: number) => Promise<MeetingRecordDto[]>;
  searchMeetings: (query: string, limit?: number) => Promise<MeetingSearchHitDto[]>;
  openMeetingDetail: (meetingId: string) => Promise<MeetingDetailDto | null>;
  updateMeetingSummary: (
    meetingId: string,
    summary: SummaryDocument,
  ) => Promise<MeetingDetailDto | null>;
  regenerateSummary: (meetingId: string) => Promise<MeetingDetailDto | null>;
  exportMarkdown: (
    meetingId: string,
    outputDir: string | null,
  ) => Promise<ExportMarkdownResultDto | null>;
  retryWebhook: (outboxId: string) => Promise<WebhookOutboxDto | null>;
  dispatchPendingWebhooks: () => Promise<number>;
  bindEventListeners: () => Promise<() => void>;
}

function routeForSessionState(
  state: SessionState,
  currentRoute: DesktopRoute,
  hasDetail: boolean,
): DesktopRoute {
  if (state === "recording" || state === "paused" || state === "finalizing") {
    return "live_call";
  }
  if (state === "completed" && hasDetail) {
    return "post_call";
  }
  if (currentRoute === "history" || currentRoute === "settings") {
    return currentRoute;
  }
  return "pre_call";
}

let activeSessionUnlisten: (() => void) | null = null;

export const useSessionStore = create<SessionStoreState>((set, get) => ({
  activeRoute: "pre_call",
  session: null,
  audioDevices: { inputs: [], outputs: [] },
  audioMeters: { you: null, them: null },
  previewActive: false,
  compactMode: false,
  activeMeetingDetail: null,
  recentMeetings: [],
  searchQuery: "",
  searchHits: [],
  lastExportResult: null,
  bootstrapped: false,
  busy: false,
  error: null,

  clearError: () => set({ error: null }),

  setRoute: (route) => set({ activeRoute: route }),

  bootstrap: async () => {
    set({ busy: true, error: null });
    try {
      await get().bindEventListeners();
      const boot = await commands.bootstrapState();
      useSettingsStore
        .getState()
        .hydrateFromBootstrap(
          boot.settings,
          boot.models,
          boot.webhooks,
          boot.mcp_servers,
        );
      useIntelligenceStore.getState().setMetrics(boot.session.metrics);

      set({
        session: boot.session,
        compactMode: boot.session.compact_mode,
        audioDevices: boot.audio_devices,
        recentMeetings: boot.recent_meetings,
        activeRoute: routeForSessionState(boot.session.state, "pre_call", false),
        bootstrapped: true,
        busy: false,
      });
      return boot;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  refreshAudioDevices: async () => {
    set({ error: null });
    try {
      const audioDevices = await commands.listAudioDevices();
      set({ audioDevices });
      return audioDevices;
    } catch (err) {
      set({ error: formatAppError(err) });
      return null;
    }
  },

  enterPreCall: async () => {
    set({ busy: true, error: null });
    try {
      const session = await commands.enterPreCall();
      set({
        session,
        activeRoute: "pre_call",
        busy: false,
      });
      return session;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  startAudioPreview: async (inputDeviceId, outputDeviceId) => {
    set({ error: null });
    try {
      await commands.startAudioPreview(inputDeviceId, outputDeviceId);
      set({ previewActive: true });
    } catch (err) {
      set({ previewActive: false, error: formatAppError(err) });
    }
  },

  stopAudioPreview: async () => {
    set({ error: null });
    try {
      await commands.stopAudioPreview();
      set({ previewActive: false });
    } catch (err) {
      set({ error: formatAppError(err) });
    }
  },

  startMeeting: async (request) => {
    set({ busy: true, error: null, lastExportResult: null });
    useTranscriptStore.getState().resetTranscript();
    useIntelligenceStore.getState().resetIntelligence();
    try {
      const session = await commands.startMeeting(request);
      set({
        session,
        previewActive: false,
        activeMeetingDetail: null,
        activeRoute: "live_call",
        busy: false,
      });
      return session;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  pauseMeeting: async () => {
    set({ busy: true, error: null });
    try {
      const session = await commands.pauseMeeting();
      set({
        session,
        activeRoute: "live_call",
        busy: false,
      });
      return session;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  resumeMeeting: async () => {
    set({ busy: true, error: null });
    try {
      const session = await commands.resumeMeeting();
      set({
        session,
        activeRoute: "live_call",
        busy: false,
      });
      return session;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  stopMeeting: async () => {
    const wasCompact = get().compactMode;
    set({ busy: true, error: null });
    try {
      const detail = await commands.stopMeeting();
      useTranscriptStore.getState().setTranscriptSegments(detail.transcript);
      useIntelligenceStore.getState().loadFromMeetingDetail(detail);

      set((state) => ({
        activeMeetingDetail: detail,
        activeRoute: "post_call",
        previewActive: false,
        compactMode: false,
        busy: false,
        session: state.session
          ? {
              ...state.session,
              state: "completed",
              active_meeting_id: null,
              active_title: detail.meeting.title,
              metrics: detail.meeting.metrics ?? state.session.metrics,
            }
          : null,
      }));
      if (wasCompact) {
        void commands.setCompactMode(false);
      }
      await get().loadRecentMeetings();
      return detail;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  switchLanguage: async (language) => {
    set({ error: null });
    try {
      const session = await commands.switchLanguage(language);
      set({ session });
      return session;
    } catch (err) {
      set({ error: formatAppError(err) });
      return null;
    }
  },

  finalizeRecoveredMeeting: async (meetingId) => {
    set({ busy: true, error: null, lastExportResult: null });
    try {
      const detail = await commands.finalizeRecoveredMeeting(meetingId);
      useTranscriptStore.getState().setTranscriptSegments(detail.transcript);
      useIntelligenceStore.getState().loadFromMeetingDetail(detail);

      set((state) => {
        const remainingRecovered =
          state.session?.recovered_meetings.filter((item) => item.id !== meetingId) ?? [];
        return {
          activeMeetingDetail: detail,
          activeRoute: "post_call",
          busy: false,
          session: state.session
            ? {
                ...state.session,
                state: remainingRecovered.length > 0 ? "recovered" : "completed",
                active_meeting_id: null,
                recovered_meetings: remainingRecovered,
              }
            : null,
        };
      });
      await get().loadRecentMeetings();
      return detail;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  dismissRecovery: async () => {
    set({ busy: true, error: null });
    try {
      const session = await commands.dismissRecovery();
      set({
        session,
        activeRoute: "pre_call",
        busy: false,
      });
      return session;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  setCompactMode: async (compact) => {
    set({ error: null });
    try {
      const updated = await commands.setCompactMode(compact);
      set((state) => ({
        compactMode: updated?.compact_mode ?? compact,
        session: updated ?? state.session,
      }));
    } catch (err) {
      set({ error: formatAppError(err) });
    }
  },

  loadRecentMeetings: async (limit = 30, offset = 0) => {
    try {
      const recentMeetings = await commands.listMeetings(limit, offset);
      set({ recentMeetings });
      return recentMeetings;
    } catch (err) {
      set({ error: formatAppError(err) });
      return get().recentMeetings;
    }
  },

  searchMeetings: async (query, limit = 25) => {
    const trimmed = query.trim();
    set({ searchQuery: query, error: null });
    if (!trimmed) {
      set({ searchHits: [] });
      return [];
    }
    try {
      const searchHits = await commands.searchMeetings(trimmed, limit);
      set({ searchHits });
      return searchHits;
    } catch (err) {
      set({ error: formatAppError(err) });
      return [];
    }
  },

  openMeetingDetail: async (meetingId) => {
    set({ busy: true, error: null, lastExportResult: null });
    try {
      const detail = await commands.getMeetingDetail(meetingId);
      useTranscriptStore.getState().setTranscriptSegments(detail.transcript);
      useIntelligenceStore.getState().loadFromMeetingDetail(detail);
      set({
        activeMeetingDetail: detail,
        activeRoute: "post_call",
        busy: false,
      });
      return detail;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  updateMeetingSummary: async (meetingId, summary) => {
    set({ busy: true, error: null });
    try {
      const detail = await commands.updateMeetingSummary(meetingId, summary);
      set({ activeMeetingDetail: detail, busy: false });
      return detail;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  regenerateSummary: async (meetingId) => {
    set({ busy: true, error: null });
    try {
      const detail = await commands.regenerateSummary(meetingId);
      set({ activeMeetingDetail: detail, busy: false });
      return detail;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  exportMarkdown: async (meetingId, outputDir) => {
    set({ busy: true, error: null });
    try {
      const result = await commands.exportMarkdown(meetingId, outputDir);
      set({ lastExportResult: result, busy: false });
      return result;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  retryWebhook: async (outboxId) => {
    set({ busy: true, error: null });
    try {
      const updated = await commands.retryWebhook(outboxId);
      set((state) => ({
        busy: false,
        activeMeetingDetail: state.activeMeetingDetail
          ? {
              ...state.activeMeetingDetail,
              outbox_items: state.activeMeetingDetail.outbox_items.map((item) =>
                item.id === updated.id ? updated : item,
              ),
            }
          : null,
      }));
      return updated;
    } catch (err) {
      set({ busy: false, error: formatAppError(err) });
      return null;
    }
  },

  dispatchPendingWebhooks: async () => {
    set({ error: null });
    try {
      const deliveredCount = await commands.dispatchPendingWebhooks();
      const activeId = get().activeMeetingDetail?.meeting.id;
      if (activeId) {
        const refreshed = await commands.getMeetingDetail(activeId);
        set({ activeMeetingDetail: refreshed });
      }
      return deliveredCount;
    } catch (err) {
      set({ error: formatAppError(err) });
      return 0;
    }
  },

  bindEventListeners: async () => {
    if (activeSessionUnlisten) {
      activeSessionUnlisten();
      activeSessionUnlisten = null;
    }

    const [
      unlistenSessionState,
      unlistenAudioMeter,
      unlistenMetrics,
      unlistenTranscript,
      unlistenIntelligence,
      unlistenSettings,
    ] = await Promise.all([
      events.sessionStateEvent.listen((ev) => {
        const payload = ev.payload;
        set((state) => {
          const nextSession: SessionSnapshotDto | null = state.session
            ? {
                ...state.session,
                state: payload.state,
                active_meeting_id: payload.meeting_id,
                stt_mode: payload.stt_mode,
                fallback_notice: payload.fallback_notice,
              }
            : null;
          return {
            session: nextSession,
            error: payload.error_message ?? state.error,
            activeRoute: routeForSessionState(
              payload.state,
              state.activeRoute,
              Boolean(state.activeMeetingDetail),
            ),
          };
        });
      }),
      events.audioMeterEvent.listen((ev) => {
        const reading = ev.payload.reading;
        set((state) => ({
          audioMeters:
            reading.channel === "you"
              ? { ...state.audioMeters, you: reading }
              : { ...state.audioMeters, them: reading },
        }));
      }),
      events.metricsEvent.listen((ev) => {
        useIntelligenceStore.getState().setMetrics(ev.payload.metrics);
        set((state) => ({
          session: state.session
            ? { ...state.session, metrics: ev.payload.metrics }
            : null,
        }));
      }),
      useTranscriptStore.getState().bindEventListeners(),
      useIntelligenceStore.getState().bindEventListeners(),
      useSettingsStore.getState().bindEventListeners(),
    ]);

    const cleanup = () => {
      unlistenSessionState();
      unlistenAudioMeter();
      unlistenMetrics();
      unlistenTranscript();
      unlistenIntelligence();
      unlistenSettings();
    };
    activeSessionUnlisten = cleanup;
    return cleanup;
  },
}));
