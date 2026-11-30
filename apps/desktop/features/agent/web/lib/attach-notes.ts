// Attaches vault files, folders and text selections to a chat's draft the way picking them from
// `@` does (the pure part is `mentionPatch`): the user sees the pills and can edit before sending.
import { openAgentPane } from "@features/agent/web/hooks/agent-api";
import { EMPTY_DRAFT, useAgentStore } from "@features/agent/web/stores/agent-store";
import type { ChatId, SelectionRef } from "./events";
import { mentionPatch, type MentionTarget } from "./mentions";

/** Adds `targets` to the draft of chat `chatId`. */
export function mentionInDraft(chatId: ChatId, targets: readonly MentionTarget[]): void {
  if (targets.length === 0) return;
  const store = useAgentStore.getState();
  const draft = store.drafts[chatId] ?? EMPTY_DRAFT;
  store.setDraft(chatId, mentionPatch(draft, targets));
}

/** The chat to attach to, making one when there is none, with the pane shown. */
function ensureChat(): ChatId | null {
  const store = useAgentStore.getState();
  if (store.activeChatId === null) store.newChat();
  openAgentPane();
  return useAgentStore.getState().activeChatId;
}

/** Adds notes to the active chat's draft (a new chat when there is none) and opens the pane. */
export function attachNotesToDraft(paths: readonly string[]): void {
  const chatId = ensureChat();
  if (chatId !== null)
    mentionInDraft(
      chatId,
      paths.map((path) => ({ path, isDir: false })),
    );
}

/** Snapshots a selection into the active chat's draft as a pin (a new chat when there is none)
 *  and opens the pane. A pin is a snapshot: what the user saw when pinning is what is sent.
 *  Several pins stack; pinning the exact same snapshot twice is one pin. */
export function attachSelectionToDraft(sel: SelectionRef): void {
  const chatId = ensureChat();
  if (chatId === null) return;
  const store = useAgentStore.getState();
  const draft = store.drafts[chatId] ?? EMPTY_DRAFT;
  if (
    draft.mentions.some((m) => m.kind === "selection" && JSON.stringify(m) === JSON.stringify(sel))
  )
    return;
  store.setDraft(chatId, { mentions: [...draft.mentions, sel] });
}
