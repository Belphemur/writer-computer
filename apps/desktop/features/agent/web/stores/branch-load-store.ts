/**
 * The summary a branched chat is waiting for (ADR 2026-12-01 addendum), by the NEW chat's id: pane
 * state only, never saved (a tab closed before its first message writes nothing). A load is
 * `loading` while the parent's agent writes the summary and `failed` when not even the replay
 * could be made; it is removed when the summary lands in the chat's draft. `seq` tells a late
 * answer of a cancelled or retried call from the current one.
 */
import { create } from "zustand";
import type { ChatId } from "@features/agent/web/lib/events";

/** What a branch was asked for: kept so Retry asks the same thing. */
export type BranchRequest = {
  parentId: ChatId;
  /** The message the summary runs through; `null`: the whole chat. */
  upTo: string | null;
  /** The parent's backend: it writes the summary, and names itself on the card. */
  parentBackend: string;
};

export type BranchLoad = {
  seq: number;
  status: "loading" | "failed";
  /** Epoch ms the branch started (the card counts the seconds from it). */
  startedAt: number;
  request: BranchRequest;
  /** Cancel's replay is being fetched (not the agent's summary). */
  replaying?: boolean;
  /** Set with `failed`. */
  error?: string;
};

type BranchLoadState = {
  loads: Record<ChatId, BranchLoad>;
  set: (chatId: ChatId, load: BranchLoad) => void;
  /** Removes the load of `chatId`, only when it is still the call `seq` (a stale answer is not). */
  clear: (chatId: ChatId, seq: number) => void;
};

export const useBranchLoadStore = create<BranchLoadState>((set) => ({
  loads: {},
  set: (chatId, load) => set((s) => ({ loads: { ...s.loads, [chatId]: load } })),
  clear: (chatId, seq) =>
    set((s) => {
      if (s.loads[chatId]?.seq !== seq) return s;
      const { [chatId]: _gone, ...loads } = s.loads;
      return { loads };
    }),
}));
