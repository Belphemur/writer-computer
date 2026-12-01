/**
 * The relationships of branched chats (ADR 2026-12-01, spec "Chat branching"). The child alone
 * stores the link (`writer-chat-parent` and the branch point in its note); everything here is
 * derived from the chat summaries the pane already lists, so the parent stores nothing and there
 * is one source of truth. Pure: the store holds the summaries, the components draw.
 */
import type { ChatNoteMessage } from "./chat-note";
import type { ChatId, ChatSummary } from "./events";

/** The chats that branched from `parentId`, in the order they were branched. */
export function childrenOf(summaries: readonly ChatSummary[], parentId: ChatId): ChatSummary[] {
  return summaries
    .filter((c) => c.parentId === parentId)
    .sort((a, b) => (a.branchedAt ?? a.createdAt) - (b.branchedAt ?? b.createdAt));
}

/** Where a chat's "Branched → child" markers sit in its transcript: right after a user message,
 *  right after the end of an assistant turn (keyed by the user message that opened it), or at the
 *  end of the chat. */
export type MarkerSlots = {
  afterUser: Map<string, ChatSummary[]>;
  afterTurn: Map<string, ChatSummary[]>;
  end: ChatSummary[];
};

function push<K, V>(map: Map<K, V[]>, key: K, value: V) {
  map.set(key, [...(map.get(key) ?? []), value]);
}

/** The slot of each child: its `branchMessage` is a message id of the chat's note. A user message
 *  gets the marker under its own card; an assistant message gets it after its turn; a branch of
 *  the whole chat (no message), or a message the note no longer has (trimmed), gets it at the
 *  end. `messages` are the note's messages in order. */
export function markerSlots(
  children: readonly ChatSummary[],
  messages: readonly Pick<ChatNoteMessage, "role" | "id" | "steer">[],
): MarkerSlots {
  const slots: MarkerSlots = { afterUser: new Map(), afterTurn: new Map(), end: [] };
  for (const child of children) {
    const at = child.branchMessage ? messages.findIndex((m) => m.id === child.branchMessage) : -1;
    const m = at >= 0 ? messages[at]! : null;
    if (!m) {
      slots.end.push(child);
    } else if (m.role === "user" && !m.steer) {
      push(slots.afterUser, m.id, child);
    } else {
      // an assistant message (or a steer): the turn it belongs to, opened by the user message
      // before it
      let opener: string | null = null;
      for (let i = at - 1; i >= 0 && opener === null; i--) {
        const x = messages[i]!;
        if (x.role === "user" && !x.steer) opener = x.id;
      }
      if (opener) push(slots.afterTurn, opener, child);
      else slots.end.push(child);
    }
  }
  return slots;
}

/** Which message of a turn a "Branch from here" sits on. */
export type BranchSide = "user" | "answer";

/** The message a "Branch from here" on the turn opened by `userMessageId` means. On the user
 *  message: that message, without its answer. On the answer: the last assistant message of the
 *  turn in the note, up to its end (`null` while the turn has none). `null` too when the note does
 *  not have the message. */
export function branchPoint(
  messages: readonly Pick<ChatNoteMessage, "role" | "id" | "steer">[],
  userMessageId: string,
  side: BranchSide,
): string | null {
  const start = messages.findIndex((m) => m.id === userMessageId);
  if (start < 0) return null;
  if (side === "user") return userMessageId;
  let point: string | null = null;
  for (const m of messages.slice(start + 1)) {
    if (m.role === "user" && !m.steer) break;
    if (m.role === "assistant") point = m.id;
  }
  return point;
}

/** A history row and its place: the chats of one list with each branched chat under its parent
 *  (when the parent is in the list), the order of the rest kept. `depth` is 0 for the rest, 1
 *  and more for a branch (a branch of a branch is nested once more). */
export type NestedChat = { chat: ChatSummary; depth: number };

export function nestChats(chats: readonly ChatSummary[]): NestedChat[] {
  const inList = new Set(chats.map((c) => c.chatId));
  const kids = new Map<ChatId, ChatSummary[]>();
  const roots: ChatSummary[] = [];
  for (const c of chats) {
    if (c.parentId && inList.has(c.parentId) && c.parentId !== c.chatId) {
      push(kids, c.parentId, c);
    } else roots.push(c);
  }
  const out: NestedChat[] = [];
  const seen = new Set<ChatId>();
  const place = (c: ChatSummary, depth: number) => {
    if (seen.has(c.chatId)) return; // a cycle in hand-edited notes never loops
    seen.add(c.chatId);
    out.push({ chat: c, depth });
    const own = (kids.get(c.chatId) ?? [])
      .slice()
      .sort((a, b) => (a.branchedAt ?? a.createdAt) - (b.branchedAt ?? b.createdAt));
    for (const k of own) place(k, depth + 1);
  };
  for (const r of roots) place(r, 0);
  // chats only reachable through a cycle are still listed, as roots
  for (const c of chats) place(c, 0);
  return out;
}
