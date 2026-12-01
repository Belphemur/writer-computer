// Attaches vault files and folders to a chat's draft the way picking them from `@` does (the pure
// part is `mentionPatch`), and note text selections as inline quotes (`inline-quote.ts`): the user
// sees the pills and quotes and can edit before sending.
import { openAgentPane } from "@features/agent/web/hooks/agent-api";
import { EMPTY_DRAFT, useAgentStore } from "@features/agent/web/stores/agent-store";
import { MAX_SELECTION_RANGES } from "@/hooks/editor-api";
import { composerHandleOf, type ScreenPoint } from "./composer-handle";
import { contextRefKey } from "./context-text";
import type { ChatId, SelectionRef } from "./events";
import { isQuotablePath, parseQuotes, quoteInsertion } from "./inline-quote";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { showSelectionLimitNotice, type SelectionDrop } from "./selection";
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

/** Takes a drop of note text (`selectionDropOf`): quotes its ranges into the composer text at the
 *  drop `point`, or says why not when it holds more ranges than a message carries. False when
 *  there is nothing to claim (the drop stays the editor's, plain text). */
export function quoteDroppedSelections(drop: SelectionDrop, point?: ScreenPoint): boolean {
  if (drop.refs.length === 0 && !drop.tooMany) return false;
  if (drop.tooMany) showSelectionLimitNotice();
  else attachSelectionsToDraft(drop.refs, point);
  return true;
}

/** The key two quotes of the same snapshot share (what `contextRefKey` says of a selection). */
const quoteKey = (q: Pick<SelectionRef, "path" | "fromLine" | "toLine" | "text">) =>
  contextRefKey({ kind: "selection", ...q });

/** Puts selections (one block per range, in order) into the active chat's composer text as inline
 *  quotes (a new chat when there is none) and opens the pane. The one quote path: the right-click
 *  item and a drop onto the composer both end here. A quote is a snapshot: what the user saw is
 *  what is sent, verbatim, with the comment typed under it. Several stack (at most
 *  `MAX_SELECTION_RANGES` per message, else none and a notice); the exact same snapshot twice is
 *  one quote. They go in at `point` (a drop), else at the caret of a focused composer, else at the
 *  end of the text; with no composer mounted they are appended to the draft. */
export function attachSelectionsToDraft(
  allSels: readonly SelectionRef[],
  point?: ScreenPoint,
): void {
  // a header cannot spell a path the mention grammar cannot (a quote inside a quoted token)
  const sels = allSels.filter((s) => isQuotablePath(s.path));
  if (sels.length < allSels.length) showEditorNotice("Cannot quote a note whose name has a quote");
  if (sels.length === 0) return;
  const chatId = ensureChat();
  if (chatId === null) return;
  const store = useAgentStore.getState();
  const draft = store.drafts[chatId] ?? EMPTY_DRAFT;
  const carried = [
    ...parseQuotes(draft.text),
    ...draft.mentions.filter((m): m is SelectionRef => m.kind === "selection"),
  ];
  const known = new Set(carried.map(quoteKey));
  // the same snapshot twice, in the draft or in `sels`, is one quote
  const fresh = sels.filter((s) => {
    const key = quoteKey(s);
    if (known.has(key)) return false;
    known.add(key);
    return true;
  });
  if (fresh.length === 0) return;
  if (carried.length + fresh.length > MAX_SELECTION_RANGES) {
    showSelectionLimitNotice();
    return;
  }
  if (composerHandleOf(chatId)?.insertQuotes(fresh, point)) return;
  store.setDraft(chatId, {
    text: draft.text + quoteInsertion(draft.text, draft.text.length, fresh).insert,
  });
}
