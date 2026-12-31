// The open cards of the followed chats of this window, and the one way they are answered (ADR
// 2026-12-31 "show a server chat's cards in its Matrix room and on the desktop that follows it").
// `remote-chat.ts` feeds it the host's events and lists; the host stays the authority, so an answer
// is never shown as given before the host says so.
import { create } from "zustand";
import type {
  AgentRemoteChat,
  RemoteCardReply,
  RemoteFollowEvent,
} from "@/lib/features/remote-chats";
import { newestQuestion } from "@/lib/newest";
import type { AgentEvent } from "../lib/events";
import { changes, foldCard, IDLE, listedCards, waits, type RemoteCard } from "../lib/remote-cards";

type Target = Pick<AgentRemoteChat<RemoteFollowEvent>, "viewCard" | "answerCard" | "enterSecret">;

const NONE: readonly RemoteCard[] = [];

export const useRemoteCards = create<{
  cards: Readonly<Record<string, readonly RemoteCard[]>>;
}>(() => ({ cards: {} }));

export const selectRemoteCards =
  (chatId: string) => (s: { cards: Readonly<Record<string, readonly RemoteCard[]>> }) =>
    s.cards[chatId] ?? NONE;

/** A card of the followed chat waits for the user, whether its turn goes on or not. */
export const selectRemoteWaits =
  (chatId: string) => (s: { cards: Readonly<Record<string, readonly RemoteCard[]>> }) =>
    waits(selectRemoteCards(chatId)(s));

/** Who runs each followed chat. */
const targets = new Map<string, Target>();
const newestLook = newestQuestion<string>();

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const cardsOf = (chatId: string) => selectRemoteCards(chatId)(useRemoteCards.getState());

function setCards(chatId: string, next: readonly RemoteCard[]) {
  if (next === cardsOf(chatId)) return;
  useRemoteCards.setState(({ cards }) => {
    const { [chatId]: _was, ...others } = cards;
    return { cards: next.length > 0 ? { ...others, [chatId]: next } : others };
  });
}

function patch(chatId: string, cardId: string, change: (card: RemoteCard) => RemoteCard | null) {
  setCards(
    chatId,
    cardsOf(chatId).flatMap((c) => (c.id === cardId && c.closed === null ? (change(c) ?? []) : c)),
  );
}

/** Asks the host what the card shows now; one it does not know is over. */
async function look(chatId: string, cardId: string): Promise<void> {
  const target = targets.get(chatId);
  if (!target) return;
  const isNewest = newestLook(`${chatId} ${cardId}`);
  try {
    const view = await target.viewCard(chatId, cardId);
    if (isNewest() && targets.get(chatId) === target)
      patch(chatId, cardId, (c) => (view ? { ...c, view, ...IDLE } : null));
  } catch (e) {
    // (one that waits for its answer goes on waiting: the next connection brings the list)
    if (isNewest() && targets.get(chatId) === target)
      patch(chatId, cardId, (c) => ({ ...c, problem: errorText(e) }));
  }
}

function lookAtNew(chatId: string, before: readonly RemoteCard[]) {
  for (const card of cardsOf(chatId)) {
    if (card.view || card.questions || card.closed !== null || before.includes(card)) continue;
    void look(chatId, card.id);
  }
}

/** The cards of the chat are `target`'s from now on. */
export function followCards(chatId: string, target: Target) {
  targets.set(chatId, target);
}

/** Nobody runs the chat any more, or this device does. */
export function dropCards(chatId: string) {
  targets.delete(chatId);
  setCards(chatId, NONE);
}

export function cardEvent(chatId: string, event: AgentEvent) {
  const before = cardsOf(chatId);
  setCards(chatId, foldCard(before, event));
  lookAtNew(chatId, before);
  const changed = changes(event);
  if (changed !== null && before.some((c) => c.id === changed && !c.first && c.closed === null))
    void look(chatId, changed);
}

/** The host's list of open cards. Null: it does not say (an older one, or the list did not fit), and
 *  what the events said stays. */
export function cardList(chatId: string, open: readonly AgentEvent[] | null | undefined) {
  if (!open) return;
  setCards(chatId, listedCards(cardsOf(chatId), open));
  lookAtNew(chatId, NONE);
}

export const lookAgain = (chatId: string, cardId: string): void => {
  patch(chatId, cardId, (c) => ({ ...c, problem: null }));
  void look(chatId, cardId);
};

/** Sends the user's answer. One at a time for a card: a second press while one is on its way does
 *  nothing. */
export async function answerRemoteCard(
  chatId: string,
  cardId: string,
  reply: RemoteCardReply,
): Promise<void> {
  const target = targets.get(chatId);
  const card = cardsOf(chatId).find((c) => c.id === cardId);
  if (!target || !card || card.pending || card.closed !== null) return;
  patch(chatId, cardId, (c) => ({ ...c, pending: true, problem: null }));
  let problem: string | null = null;
  let known = true;
  try {
    const answered = await target.answerCard(chatId, cardId, reply);
    // the event that closes the card says how it ended
    if (answered.state === "taken")
      return patch(chatId, cardId, (c) => (c.first ? null : { ...c, taken: true }));
    if (answered.state !== "cancelled") problem = answered.message;
    known = answered.state !== "unknown";
  } catch (e) {
    problem = errorText(e);
  }
  patch(chatId, cardId, (c) =>
    c.first ? { ...c, ...IDLE, closed: c.first } : { ...c, pending: !known, taken: false, problem },
  );
  if (problem !== null) void look(chatId, cardId);
}

/** Opens the window a secret's value is typed in; the value goes to the host, never through here. */
export async function enterRemoteSecret(
  chatId: string,
  cardId: string,
  name: string,
): Promise<void> {
  try {
    await targets.get(chatId)?.enterSecret(name);
  } catch (e) {
    patch(chatId, cardId, (c) => ({ ...c, problem: errorText(e) }));
  }
}
