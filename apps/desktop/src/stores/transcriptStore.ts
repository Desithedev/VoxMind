import { create } from "zustand";
import { events, type TranscriptEvent } from "../bindings";

export interface TranscriptStoreState {
  segments: TranscriptEvent[];
  resetTranscript: () => void;
  setTranscriptSegments: (segments: TranscriptEvent[]) => void;
  upsertSegment: (segment: TranscriptEvent) => void;
  bindEventListeners: () => Promise<() => void>;
}

function compareSegments(a: TranscriptEvent, b: TranscriptEvent): number {
  if (a.start_ms !== b.start_ms) {
    return a.start_ms - b.start_ms;
  }
  return a.segment_id - b.segment_id;
}

export const useTranscriptStore = create<TranscriptStoreState>((set) => ({
  segments: [],

  resetTranscript: () => set({ segments: [] }),

  setTranscriptSegments: (segments) =>
    set({
      segments: [...segments].sort(compareSegments),
    }),

  upsertSegment: (segment) =>
    set((state) => {
      const idx = state.segments.findIndex(
        (existing) =>
          existing.segment_id === segment.segment_id &&
          existing.session_id === segment.session_id,
      );

      if (idx !== -1) {
        const current = state.segments[idx];
        // Never allow a late partial hypothesis to overwrite an already finalized segment.
        if (current.is_final && !segment.is_final) {
          return state;
        }
        const next = state.segments.slice();
        next[idx] = segment;
        return { segments: next };
      }

      const next = [...state.segments, segment];
      next.sort(compareSegments);
      return { segments: next };
    }),

  bindEventListeners: async () => {
    const unlisten = await events.transcriptStreamEvent.listen((ev) => {
      useTranscriptStore.getState().upsertSegment(ev.payload.segment);
    });
    return unlisten;
  },
}));
