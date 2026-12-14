// Which waits of `agentToolCards` the user has answered. A card waits while its result names a wait
// key (`ResolvedToolCard.waitKey`: a review's id) and no answer is recorded for that key here. The
// key, not the row, is what waits: two rows of one review are one wait, one pinned card, one
// answer. This is a window-local cache over the app's own record (the review store in Rust, which
// stays the authority: a review that is gone says so when the card asks); it keeps a pane remount
// from pinning an answered card again and from losing its answer. A reopened chat's stale review is
// pinned once; its card asks the app, hears "gone" and settles. A closed chat's answers are dropped
// (`forgetChat`, called by `closeChat`).
import { create } from "zustand";
import type { Chat, ToolBlock } from "@features/agent/web/lib/transcript";
import { blockCard, type BlockCard } from "@features/agent/web/lib/block-card";
import { resolveToolCard } from "@/lib/features/agent-tool-cards";

const key = (chatId: string, waitKey: string) => `${chatId}\u0000${waitKey}`;

interface CardAnswersState {
  answers: Readonly<Record<string, string>>;
  answer: (chatId: string, waitKey: string, answer: string) => void;
  forgetChat: (chatId: string) => void;
}

export const useCardAnswers = create<CardAnswersState>((set) => ({
  answers: {},
  answer: (chatId, waitKey, answer) =>
    set((s) => {
      const k = key(chatId, waitKey);
      return s.answers[k] === answer ? s : { answers: { ...s.answers, [k]: answer } };
    }),
  forgetChat: (chatId) =>
    set((s) => {
      const prefix = `${chatId}\u0000`;
      const kept = Object.entries(s.answers).filter(([k]) => !k.startsWith(prefix));
      return kept.length === Object.keys(s.answers).length
        ? s
        : { answers: Object.fromEntries(kept) };
    }),
}));

/** The answer recorded for a wait, `null` while there is none (or no wait). */
export const selectCardAnswer =
  (chatId: string | null, waitKey: string | null) => (s: CardAnswersState) =>
    chatId === null || waitKey === null ? null : (s.answers[key(chatId, waitKey)] ?? null);

export interface WaitingCard {
  /** The row that carries the card; `null` for a wait no row took (see `waitingCards`). */
  block: ToolBlock | null;
  card: BlockCard["card"];
  waitKey: string;
}

/** The unanswered waits of a chat, one per key (the oldest row carries the card), in transcript
 *  order; then the waits the app announced (`Chat.cardWaits`) that no row carries. A call blocked
 *  on a card must always be answerable: when its row has not arrived, or the id the app named is
 *  no row of the pane, the card is pinned from the wait itself (the card reads the review by its
 *  key), and only the row's "waiting" line is missing. */
export function waitingCards(
  chat: Pick<Chat, "chatId" | "turns" | "cardWaits">,
  answers: CardAnswersState["answers"],
): WaitingCard[] {
  const seen = new Set<string>();
  const out: WaitingCard[] = [];
  for (const turn of chat.turns) {
    for (const block of turn.blocks) {
      if (block.kind !== "tool") continue;
      const found = blockCard(block);
      if (!found || found.waitKey === null || seen.has(found.waitKey)) continue;
      seen.add(found.waitKey);
      if (answers[key(chat.chatId, found.waitKey)] === undefined) {
        out.push({ block, card: found.card, waitKey: found.waitKey });
      }
    }
  }
  for (const [waitKey, wait] of Object.entries(chat.cardWaits ?? {})) {
    if (!wait.command || seen.has(waitKey)) continue;
    const card = resolveToolCard(wait.command, null);
    if (card && answers[key(chat.chatId, waitKey)] === undefined) {
      out.push({ block: null, card, waitKey });
    }
  }
  return out;
}
