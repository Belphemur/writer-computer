/**
 * The chats of the vault as summaries (title, parent, branch point), for the surfaces that draw a
 * chat's relatives: the child's "Branched from" header, the parent's "Branched →" markers, the
 * link targets. Derived from the notes through `agent_list_chats` (the child alone stores the
 * link, see `lib/chat-family.ts`); refreshed when a chat that has a parent is saved and when a
 * branch is made, never polled. One entry per chat id, so a refresh and an `adopt` (a summary the
 * saver just got back) agree.
 */
import { create } from "zustand";
import type { ChatId, ChatSummary } from "@features/agent/web/lib/events";

type ChatFamilyState = {
  byId: Record<ChatId, ChatSummary>;
  /** Replaces the list with what `load` answers (a failure keeps what is there). */
  refresh: (load: () => Promise<ChatSummary[]>) => Promise<void>;
  /** One summary known now (a save's answer, a branch just made). */
  adopt: (summary: ChatSummary) => void;
};

export const useChatFamilyStore = create<ChatFamilyState>((set) => ({
  byId: {},
  refresh: async (load) => {
    try {
      const all = await load();
      set({ byId: Object.fromEntries(all.map((c) => [c.chatId, c])) });
    } catch {
      // the relatives are a convenience: a failed listing leaves the markers as they were
    }
  },
  adopt: (summary) => set((s) => ({ byId: { ...s.byId, [summary.chatId]: summary } })),
}));
