// A message from the composer to a followed chat, which its owner runs (ADR 2026-12-31 "take images in
// a server's chats ..."). The text stays in the composer until the owner has it, so a refusal, a lost
// connection or a Cancel costs nothing; the message itself shows when the chat's note has it.
import { create } from "zustand";
import type { RemoteAnswer } from "@/lib/features/remote-chats";
import { isChatFileRef } from "../lib/chat-files";
import { contextRefKey } from "../lib/context-text";
import { parseWriterCommand } from "../lib/writer-commands";
import { composeForOwner, dropSentText, type Draft } from "./agent-store";
import { followedTarget } from "./remote-chat";

export type RemoteSend =
  /** `percent`: of its files; null when there is nothing (more) to bring. */
  | { state: "sending"; percent: number | null }
  /** It is still in the composer, and why. */
  | { state: "back"; problem: string }
  /** The owner has it, and the composer has another text since. */
  | { state: "edited" };

const mayBeSent = (why?: string) =>
  `It may have been sent${why ? ` (${why})` : ""}. Send again to check.`;
const NO_COMMANDS = "Writer's own commands do not run in a server's chat.";

/** One message on its way, or one that may have gone. */
type Attempt = {
  chatId: string;
  messageId: string;
  /** What makes another send the same message: the text and what the user attached. The note that is
   *  open and the selection in it do not count, or a click elsewhere would send it twice. */
  same: string;
  draft: Draft;
  /** What the owner gets, made once: asked about again it is the same. */
  message?: Awaited<ReturnType<typeof composeForOwner>>;
  /** Its files as they were when it went. */
  stamps?: readonly (string | null)[];
  /** The user took it back before the owner was asked. */
  cancelled: boolean;
  /** The owner's side has it: a Cancel asks there. */
  asked: boolean;
  /** An earlier answer was lost. */
  unsure: boolean;
  running: boolean;
};

/** The last message of each chat that has no certain end yet. */
const attempts = new Map<string, Attempt>();

const useSends = create<{ sends: Readonly<Record<string, RemoteSend>> }>(() => ({ sends: {} }));
export const useRemoteSend = (chatId: string): RemoteSend | undefined =>
  useSends((s) => s.sends[chatId]);
export const useIsSendingRemote = (chatId: string): boolean =>
  useSends((s) => s.sends[chatId]?.state === "sending");

const isSending = (chatId: string) => useSends.getState().sends[chatId]?.state === "sending";
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function show(chatId: string, next: RemoteSend | null) {
  useSends.setState(({ sends }) => {
    const { [chatId]: _was, ...others } = sends;
    return { sends: next ? { ...others, [chatId]: next } : others };
  });
}

export const dismissRemoteSend = (chatId: string): void => {
  if (!isSending(chatId)) show(chatId, null);
};

function onProgress(attempt: Attempt, sent: number, total: number) {
  const { chatId } = attempt;
  const now = useSends.getState().sends[chatId];
  if (attempts.get(chatId) !== attempt || now?.state !== "sending") return;
  const percent = sent < total ? Math.floor((100 * sent) / total) : null;
  if (percent !== now.percent) show(chatId, { state: "sending", percent });
}

/** Sends the draft to the chat's owner. One at a time for a chat: while one is on its way another does
 *  nothing. */
export async function sendRemoteMessage(chatId: string, draft: Draft): Promise<void> {
  if (!followedTarget(chatId) || isSending(chatId)) return;
  if (parseWriterCommand(draft.text)) return show(chatId, { state: "back", problem: NO_COMMANDS });
  const same = JSON.stringify([
    draft.text.trim(),
    draft.mentions.map(contextRefKey).sort(),
    draft.activeNote !== false,
  ]);
  const last = attempts.get(chatId);
  // the same message again after an answer that never came is asked about, not sent twice
  const attempt: Attempt =
    last?.same === same
      ? last
      : {
          chatId,
          messageId: crypto.randomUUID(),
          same,
          draft,
          cancelled: false,
          asked: false,
          unsure: false,
          running: false,
        };
  attempt.cancelled = false;
  attempts.set(chatId, attempt);
  show(chatId, { state: "sending", percent: draft.mentions.some(isChatFileRef) ? 0 : null });
  // (one the user stopped waiting for still runs: its answer is this one's)
  if (attempt.running) return;
  attempt.running = true;
  const answer = await ask(attempt);
  attempt.running = false;
  settle(attempt, answer);
}

/** A picture was saved again at the same path: what may have gone is not what would go now. */
const changed = (before: Attempt["stamps"] = [], now: readonly (string | null)[]) =>
  now.some((stamp, i) => stamp && before[i] && stamp !== before[i]);

async function ask(attempt: Attempt): Promise<RemoteAnswer> {
  const { chatId } = attempt;
  try {
    const message = (attempt.message ??= await composeForOwner(chatId, attempt.draft));
    const target = followedTarget(chatId);
    if (!target) throw new Error("The server is not connected.");
    const stamps = message.files.length > 0 ? await target.fileStamps(message.files) : [];
    if (attempt.cancelled) return { state: "cancelled" };
    if (attempt.unsure && changed(attempt.stamps, stamps)) {
      attempt.messageId = crypto.randomUUID();
      attempt.unsure = false;
    }
    attempt.stamps = stamps;
    attempt.asked = true;
    return await target.send(
      { chatId, messageId: attempt.messageId, again: attempt.unsure, ...message },
      (sent, total) => onProgress(attempt, sent, total),
    );
  } catch (e) {
    // it did not go now; whether it did before is as unknown as it was
    return { state: attempt.unsure ? "unknown" : "refused", message: errorText(e) };
  } finally {
    attempt.asked = false;
  }
}

/** The one place where a message ends, whenever its answer comes. */
function settle(attempt: Attempt, answer: RemoteAnswer) {
  const { chatId } = attempt;
  const edited = answer.state === "taken" && !dropSentText(chatId, attempt.draft);
  // another message was sent since: what shows is about that one
  if (attempts.get(chatId) !== attempt) return;
  const wanted = isSending(chatId);
  if (answer.state === "unknown" || (answer.state === "cancelled" && attempt.unsure)) {
    attempt.unsure = true;
    const why = answer.state === "unknown" ? answer.message : undefined;
    show(chatId, { state: "back", problem: mayBeSent(why) });
    return;
  }
  attempts.delete(chatId);
  if (answer.state === "refused") show(chatId, { state: "back", problem: answer.message });
  else show(chatId, edited ? { state: "edited" } : null);
  // taken back, and sent again before that was known
  if (answer.state === "cancelled" && wanted && !attempt.cancelled)
    void sendRemoteMessage(chatId, attempt.draft);
}

/** Ends the wait at once; what the owner then says of the message is shown when it comes. */
export async function cancelRemoteSend(chatId: string): Promise<void> {
  const attempt = attempts.get(chatId);
  if (!attempt || !isSending(chatId)) return;
  attempt.cancelled = true;
  show(chatId, null);
  if (!attempt.asked) return;
  const target = followedTarget(chatId);
  const gone = await target?.cancelSend(attempt.messageId).catch(() => false);
  if (gone || !attempt.running || attempts.get(chatId) !== attempt || isSending(chatId)) return;
  show(chatId, { state: "back", problem: mayBeSent() });
}

/** Test seam. */
export function resetRemoteSendsForTests(): void {
  attempts.clear();
  useSends.setState({ sends: {} });
}
