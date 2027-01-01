// The open cards of a followed chat, as pure functions over the events of its stream. The host owns
// the list and its rules (`agent/cards.rs` `CARD_KINDS`); this is what the pane knows of it. A card
// is drawn from what the host says of it (`RemoteCardView`), never from its kind.
import type { RemoteCardView } from "@/lib/features/remote-chats";
import type { AgentEvent, Question } from "./events";

export type RemoteCard = {
  id: string;
  /** Its questions, answered by picking options; null for every other card. */
  questions: readonly Question[] | null;
  /** Who asked, when it was not the chat's own agent. */
  by: string | null;
  /** What it shows; null until the host has said so. A question needs none. */
  view: RemoteCardView | null;
  /** An answer is on its way. Only the host's word ends this: the event that closes the card, the
   *  list that comes with a new connection, or its answer that it did not take it. */
  pending: boolean;
  /** The host took the answer from here: the event that closes the card is about it. */
  taken: boolean;
  /** Another answer came first, or the host's event was faster than its answer to this one: what is
   *  said of the card when it turns out that the one from here did not count. */
  first: string | null;
  problem: string | null;
  /** It was answered in another place: what the pane says of it until the turn ends. */
  closed: string | null;
};

/** No answer is on its way from here. */
export const IDLE = { pending: false, taken: false, first: null } as const;

const opened = (id: string, event: AgentEvent): RemoteCard => ({
  id,
  questions: event.type === "question-request" ? event.questions : null,
  by: ("by" in event && event.by) || null,
  view: null,
  ...IDLE,
  problem: null,
  closed: null,
});

/** The cards that still wait for an answer. */
export const waits = (cards: readonly RemoteCard[]): boolean =>
  cards.some((c) => c.closed === null);

/** The id of the card `event` opens. */
function opens(event: AgentEvent): string | null {
  switch (event.type) {
    case "permission-request":
    case "question-request":
    case "secret-run-request":
    case "secret-request":
      return event.requestId;
    case "card-waiting":
      // only a feature's card names the command it waits in; the others have their own event
      return event.waiting && event.command ? event.cardId : null;
    default:
      return null;
  }
}

function closes(event: AgentEvent): string | null {
  switch (event.type) {
    case "permission-resolved":
    case "question-resolved":
    case "secret-resolved":
      return event.requestId;
    default:
      return null;
  }
}

/** The card whose content or state `event` may have changed: the host is asked again. */
export function changes(event: AgentEvent): string | null {
  if (event.type === "secret-row-stored") return event.requestId;
  return event.type === "card-waiting" && !event.waiting ? event.cardId : null;
}

export function answeredText(place: Extract<AgentEvent, { type: "card-answered" }>["place"]) {
  return place.type === "room" ? "Answered in the room" : `Answered on ${place.name}`;
}

export function foldCard(cards: readonly RemoteCard[], event: AgentEvent): readonly RemoteCard[] {
  const id = opens(event);
  if (id !== null) {
    return cards.some((c) => c.id === id) ? cards : [...cards, opened(id, event)];
  }
  const over = closes(event);
  if (over !== null) {
    const left = cards.filter((c) => c.id !== over || c.closed !== null || c.first !== null);
    return left.length === cards.length ? cards : left;
  }
  switch (event.type) {
    case "card-answered": {
      const card = cards.find((c) => c.id === event.cardId);
      if (!card) return cards;
      const said = answeredText(event.place);
      if (card.pending && event.place.type === "device") {
        // the user has just answered it here
        if (card.taken) return cards.filter((c) => c !== card);
        // this device or another one: the host's answer to this one tells
        return cards.map((c) => (c === card ? { ...c, first: said } : c));
      }
      return cards.map((c) => (c === card ? { ...c, ...IDLE, problem: null, closed: said } : c));
    }
    case "turn-finished": {
      const left = cards.filter((c) => c.closed === null);
      return left.length === cards.length ? cards : left;
    }
    case "session-ended":
      return cards.length === 0 ? cards : [];
    default:
      return cards;
  }
}

/** The host's own list, newer than every event before it: a card that is not in it is over, and an
 *  answer nobody heard back about was not taken when its card still is. */
export function listedCards(
  cards: readonly RemoteCard[],
  open: readonly AgentEvent[],
): readonly RemoteCard[] {
  return open.flatMap((event) => {
    const id = opens(event);
    if (id === null) return [];
    const known = cards.find((c) => c.id === id && c.closed === null);
    return [known ? { ...known, view: null, ...IDLE, problem: null } : opened(id, event)];
  });
}
