/**
 * The message that waits behind a running turn (the "Queued" chip), as pure rules. Several messages
 * become one, except two that both bring files: together they could pass what one message may carry
 * (`shared/agent-chat-files.json`), and a message over it never goes. Those stay messages of their
 * own, and the chip shows them all.
 */
import { isChatFileRef } from "./chat-files";
import type { ContextRef } from "./events";

/** Text (and its context) the user sent that is not a message of the chat yet. `accepted`: its files
 *  were taken for the chat's model, so a model chosen since refuses them no more (it goes as it was
 *  accepted, and the provider's own error shows). */
export type PendingText = { text: string; context: ContextRef[]; accepted?: boolean };

/** The chip. `text` and `context` are all that waits. `id` null: held in Writer until the chat is
 *  idle. Otherwise the first of it was written to the CLI under that id (the receipt id of
 *  `message-received`) and waits there for the next tool call, or for the end of the turn. */
export type QueuedMessage = PendingText & {
  id: string | null;
  /** The messages not written to the CLI, each within the limits: behind the written line, or, held
   *  in Writer, all of them (absent: the chip is one message). */
  tail?: PendingText[];
};

const hasFiles = (m: PendingText) => m.context.some(isChatFileRef);

const canJoin = (a: PendingText, b: PendingText) => !(hasFiles(a) && hasFiles(b));

function join(a: PendingText, b: PendingText): PendingText {
  // of the two at most one brings files (`canJoin`), and only files are accepted or not
  const accepted = [a, b].filter(hasFiles).every((m) => m.accepted);
  return {
    text: `${a.text}\n\n${b.text}`,
    context: [...a.context, ...b.context],
    ...(accepted ? { accepted } : {}),
  };
}

/** `more` after `parts`: in the last of them where it fits. */
function add(parts: readonly PendingText[], more: PendingText): PendingText[] {
  const last = parts[parts.length - 1];
  return last && canJoin(last, more) ? [...parts.slice(0, -1), join(last, more)] : [...parts, more];
}

function chipOf(id: string | null, parts: readonly PendingText[], tail: PendingText[]) {
  const { text, context } = parts.reduce(join);
  return { text, context, id, ...(tail.length > 0 ? { tail } : {}) };
}

/** The chip of a line written to the CLI as `id`, with what waits behind it. */
export const writtenChip = (
  id: string,
  line: PendingText,
  tail: PendingText[] = [],
): QueuedMessage => chipOf(id, [line, ...tail], tail);

/** The chip of messages held in Writer, joined where they fit; undefined with none. */
export function heldChip(messages: readonly PendingText[]): QueuedMessage | undefined {
  const parts = messages.reduce<PendingText[]>(add, []);
  if (parts.length === 0) return undefined;
  if (parts.length > 1) return chipOf(null, parts, parts);
  return { ...parts[0]!, id: null };
}

/** The messages the chip is, in order; `line` is the one written to the CLI (absent when it is not
 *  the CLI's any more, or never was). */
export function messagesOf(chip: QueuedMessage, line?: PendingText): PendingText[] {
  if (chip.id !== null) return [...(line ? [line] : []), ...(chip.tail ?? [])];
  return chip.tail ?? [{ text: chip.text, context: chip.context, accepted: chip.accepted }];
}

/** The chip shows `more` after its text right now, before the CLI has been asked anything. */
export function withMore(chip: QueuedMessage, more: PendingText): QueuedMessage {
  if (chip.id === null) return heldChip([...messagesOf(chip), more])!;
  return { ...chip, ...join(chip, more), id: chip.id, tail: add(chip.tail ?? [], more) };
}

/** What to write when the CLI gave `line` back (`gone`) or keeps it: the next line and what waits
 *  behind it. */
export function nextLine(
  line: PendingText,
  tail: readonly PendingText[],
  gone: boolean,
): { line: PendingText; tail: PendingText[] } | null {
  const [first, ...rest] = gone ? [line, ...tail].reduce<PendingText[]>(add, []) : tail;
  return first ? { line: first, tail: rest } : null;
}

/** Can the first message behind `line` be a part of it? If not it waits until the CLI took `line`. */
export const fitsBehind = (line: PendingText, tail: readonly PendingText[]): boolean =>
  tail[0] !== undefined && canJoin(line, tail[0]);
