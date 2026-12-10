import { create } from "zustand";
import {
  commands,
  events,
  type AskAiTurnResponseDto,
  type AskAiTurnState,
  type AskAiTurnStateEvent,
  type CoachingCard,
  type McpInvocationRecord,
  type McpProposalResolutionDto,
  type McpToolProposal,
  type MeetingDetailDto,
  type MeetingMetrics,
  type RunPreCallMcpToolInput,
} from "../bindings";
import { formatAppError } from "./errorFormat";

export interface IntelligenceStoreState {
  metrics: MeetingMetrics | null;
  cards: CoachingCard[];
  pendingProposals: McpToolProposal[];
  invocations: McpInvocationRecord[];
  askAiTurnState: AskAiTurnState | null;
  askAiActiveId: string | null;
  askingAi: boolean;
  resolvingProposalId: string | null;
  runningPreCallMcp: boolean;
  error: string | null;
  resetIntelligence: () => void;
  clearError: () => void;
  setMetrics: (metrics: MeetingMetrics) => void;
  loadFromMeetingDetail: (detail: MeetingDetailDto) => void;
  pushCard: (card: CoachingCard) => void;
  pushProposal: (proposal: McpToolProposal) => void;
  applyMcpResult: (record: McpInvocationRecord) => void;
  setAskAiTurnState: (ev: AskAiTurnStateEvent) => void;
  applyAskAiOutcome: (outcome: AskAiTurnResponseDto) => void;
  askAiNow: (question: string) => Promise<AskAiTurnResponseDto | null>;
  approveMcpTool: (proposalId: string) => Promise<McpProposalResolutionDto | null>;
  rejectMcpTool: (proposalId: string) => Promise<McpProposalResolutionDto | null>;
  runPreCallMcpTool: (input: RunPreCallMcpToolInput) => Promise<McpInvocationRecord | null>;
  bindEventListeners: () => Promise<() => void>;
}

function upsertById<T extends { id: string }>(items: T[], item: T): T[] {
  const idx = items.findIndex((existing) => existing.id === item.id);
  if (idx === -1) {
    return [...items, item];
  }
  const next = items.slice();
  next[idx] = item;
  return next;
}

export const useIntelligenceStore = create<IntelligenceStoreState>((set, get) => ({
  metrics: null,
  cards: [],
  pendingProposals: [],
  invocations: [],
  askAiTurnState: null,
  askAiActiveId: null,
  askingAi: false,
  resolvingProposalId: null,
  runningPreCallMcp: false,
  error: null,

  resetIntelligence: () =>
    set({
      metrics: null,
      cards: [],
      pendingProposals: [],
      invocations: [],
      askAiTurnState: null,
      askAiActiveId: null,
      askingAi: false,
      resolvingProposalId: null,
      runningPreCallMcp: false,
      error: null,
    }),

  clearError: () => set({ error: null }),

  setMetrics: (metrics) => set({ metrics }),

  loadFromMeetingDetail: (detail) =>
    set({
      metrics: detail.meeting.metrics,
      cards: detail.live_insights,
      invocations: detail.mcp_invocations,
      pendingProposals: [],
      askAiTurnState: null,
      askAiActiveId: null,
      askingAi: false,
      resolvingProposalId: null,
      error: null,
    }),

  pushCard: (card) =>
    set((state) => ({
      cards: upsertById(state.cards, card),
    })),

  pushProposal: (proposal) =>
    set((state) => ({
      pendingProposals: upsertById(state.pendingProposals, proposal),
    })),

  applyMcpResult: (record) =>
    set((state) => ({
      pendingProposals: state.pendingProposals.filter((p) => p.id !== record.id),
      invocations: upsertById(state.invocations, record),
    })),

  setAskAiTurnState: (ev) =>
    set({
      askAiActiveId: ev.ask_id || null,
      askAiTurnState: ev.state,
      askingAi: ev.state.state === "streaming" || ev.state.state === "awaiting_tool_approval",
    }),

  applyAskAiOutcome: (outcome) => {
    for (const rec of outcome.mcp_records) {
      get().applyMcpResult(rec);
    }
    if (outcome.pending_proposal) {
      get().pushProposal(outcome.pending_proposal);
    }
    if (outcome.card) {
      get().pushCard(outcome.card);
    }
    set({
      askAiActiveId: outcome.ask_id,
      askAiTurnState: outcome.state,
      askingAi:
        outcome.state.state === "streaming" || outcome.state.state === "awaiting_tool_approval",
    });
  },

  askAiNow: async (question) => {
    const trimmed = question.trim();
    if (!trimmed) {
      set({ error: "Vui lòng nhập câu hỏi cho Trợ lý AI." });
      return null;
    }
    set({ askingAi: true, error: null });
    try {
      const outcome = await commands.askAiNow(trimmed);
      get().applyAskAiOutcome(outcome);
      return outcome;
    } catch (err) {
      set({
        askingAi: false,
        askAiTurnState: { state: "failed" },
        error: formatAppError(err),
      });
      return null;
    }
  },

  approveMcpTool: async (proposalId) => {
    set({ resolvingProposalId: proposalId, error: null });
    try {
      const resolution = await commands.approveMcpTool(proposalId);
      get().applyMcpResult(resolution.record);
      if (resolution.resumed_ask_ai) {
        get().applyAskAiOutcome(resolution.resumed_ask_ai);
      }
      set({ resolvingProposalId: null });
      return resolution;
    } catch (err) {
      set({ resolvingProposalId: null, error: formatAppError(err) });
      return null;
    }
  },

  rejectMcpTool: async (proposalId) => {
    set({ resolvingProposalId: proposalId, error: null });
    try {
      const resolution = await commands.rejectMcpTool(proposalId);
      get().applyMcpResult(resolution.record);
      if (resolution.resumed_ask_ai) {
        get().applyAskAiOutcome(resolution.resumed_ask_ai);
      }
      set({ resolvingProposalId: null });
      return resolution;
    } catch (err) {
      set({ resolvingProposalId: null, error: formatAppError(err) });
      return null;
    }
  },

  runPreCallMcpTool: async (input) => {
    set({ runningPreCallMcp: true, error: null });
    try {
      const record = await commands.runPreCallMcpTool(input);
      get().applyMcpResult(record);
      set({ runningPreCallMcp: false });
      return record;
    } catch (err) {
      set({ runningPreCallMcp: false, error: formatAppError(err) });
      return null;
    }
  },

  bindEventListeners: async () => {
    const unlisteners = await Promise.all([
      events.coachingCardEvent.listen((ev) => {
        useIntelligenceStore.getState().pushCard(ev.payload.card);
      }),
      events.askAiTurnStateEvent.listen((ev) => {
        useIntelligenceStore.getState().setAskAiTurnState(ev.payload);
      }),
      events.mcpProposalEvent.listen((ev) => {
        useIntelligenceStore.getState().pushProposal(ev.payload.proposal);
      }),
      events.mcpResultEvent.listen((ev) => {
        useIntelligenceStore.getState().applyMcpResult(ev.payload.record);
      }),
    ]);

    return () => {
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  },
}));
