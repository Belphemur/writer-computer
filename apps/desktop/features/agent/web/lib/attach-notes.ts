// Attaches vault files, folders and text selections to a chat's draft the way picking them from
// `@` does (the pure part is `mentionPatch`): the user sees the pills and can edit before sending.
import { openAgentPane } from "@features/agent/web/hooks/agent-api";
import { EMPTY_DRAFT, useAgentStore } from "@features/agent/web/stores/agent-store";
import { MAX_SELECTION_RANGES } from "@/hooks/editor-api";
import { contextRefKey } from "./context-text";
import { showSelectionLimitNotice, type SelectionDrop } from "./selection";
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

/** Takes a drop of note text (`selectionDropOf`): pins its refs, or says why not when it holds more
 *  ranges than a message carries. False when there is nothing to claim (the drop stays the
 *  editor's, plain text). */
export function pinDroppedSelections(drop: SelectionDrop): boolean {
  if (drop.refs.length === 0 && !drop.tooMany) return false;
  if (drop.tooMany) showSelectionLimitNotice();
  else attachSelectionsToDraft(drop.refs);
  return true;
}

/** Snapshots selections (one per range, in order) into the active chat's draft as pins (a new
 *  chat when there is none) and opens the pane. The one pin path: the right-click item and a
 *  drop onto the composer both end here. A pin is a snapshot: what the user saw when pinning is
 *  what is sent. Several pins stack (at most `MAX_SELECTION_RANGES` per message, else none and a notice);
 *  pinning the exact same snapshot twice is one pin. */
export function attachSelectionsToDraft(sels: readonly SelectionRef[]): void {
  if (sels.length === 0) return;
  const chatId = ensureChat();
  if (chatId === null) return;
  const store = useAgentStore.getState();
  const draft = store.drafts[chatId] ?? EMPTY_DRAFT;
  const mentions = [...draft.mentions];
  const known = new Set(mentions.map(contextRefKey));
  // the same snapshot twice, in the draft or in `sels`, is one pin
  const fresh = sels.filter((s) => {
    const key = contextRefKey(s);
    if (known.has(key)) return false;
    known.add(key);
    return true;
  });
  if (mentions.filter((m) => m.kind === "selection").length + fresh.length > MAX_SELECTION_RANGES) {
    showSelectionLimitNotice();
    return;
  }
  if (fresh.length > 0) store.setDraft(chatId, { mentions: [...mentions, ...fresh] });
}
