import { create } from "zustand";
import {
  commands,
  events,
  type AskAiTurnState,
  type AskAiTurnStateEvent,
  type CoachingCard,
  type McpInvocationRecord,
  type McpToolProposal,
  type MeetingDetailDto,
} from "../bindings";
import { formatAppError } from "./errorFormat";

export interface IntelligenceStoreState {
  cards: CoachingCard[];
  pendingProposals: McpToolProposal[];
  invocations: McpInvocationRecord[];
  askAiTurnState: AskAiTurnState | null;
  askAiActiveId: string | null;
  askingAi: boolean;
  error: string | null;
  resetIntelligence: () => void;
  clearError: () => void;
  loadFromMeetingDetail: (detail: MeetingDetailDto) => void;
  pushCard: (card: CoachingCard) => void;
  pushProposal: (proposal: McpToolProposal) => void;
  applyMcpResult: (record: McpInvocationRecord) => void;
  setAskAiTurnState: (ev: AskAiTurnStateEvent) => void;
  askAiNow: (question: string) => Promise<CoachingCard | null>;
  approveMcpTool: (proposalId: string) => Promise<McpInvocationRecord | null>;
  rejectMcpTool: (proposalId: string) => Promise<McpInvocationRecord | null>;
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
  cards: [],
  pendingProposals: [],
  invocations: [],
  askAiTurnState: null,
  askAiActiveId: null,
  askingAi: false,
  error: null,

  resetIntelligence: () =>
    set({
      cards: [],
      pendingProposals: [],
      invocations: [],
      askAiTurnState: null,
      askAiActiveId: null,
      askingAi: false,
      error: null,
    }),

  clearError: () => set({ error: null }),

  loadFromMeetingDetail: (detail) =>
    set({
      cards: detail.live_insights,
      invocations: detail.mcp_invocations,
      pendingProposals: [],
      askAiTurnState: null,
      askAiActiveId: null,
      askingAi: false,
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
      askAiActiveId: ev.ask_id,
      askAiTurnState: ev.state,
      askingAi: ev.state.state === "streaming" || ev.state.state === "awaiting_tool_approval",
    }),

  askAiNow: async (question) => {
    const trimmed = question.trim();
    if (!trimmed) {
      set({ error: "Vui lòng nhập câu hỏi cho Trợ lý AI." });
      return null;
    }
    set({ askingAi: true, error: null });
    try {
      const card = await commands.askAiNow(trimmed);
      get().pushCard(card);
      set({ askingAi: false });
      return card;
    } catch (err) {
      set({ askingAi: false, error: formatAppError(err) });
      return null;
    }
  },

  approveMcpTool: async (proposalId) => {
    set({ error: null });
    try {
      const record = await commands.approveMcpTool(proposalId);
      get().applyMcpResult(record);
      return record;
    } catch (err) {
      set({ error: formatAppError(err) });
      return null;
    }
  },

  rejectMcpTool: async (proposalId) => {
    set({ error: null });
    try {
      const record = await commands.rejectMcpTool(proposalId);
      get().applyMcpResult(record);
      return record;
    } catch (err) {
      set({ error: formatAppError(err) });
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
