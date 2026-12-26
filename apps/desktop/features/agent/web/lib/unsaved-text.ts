/**
 * What the user sent and the chat's note does not hold yet, per chat, in the order it was written.
 * One text has one entry from Enter until a save wrote it or the composer has it again: a send that
 * replaces another (Retry, the replay in a new session) takes its entry over. Pure bookkeeping; the
 * store says when a text goes where (`giveBack` in `agent-store.ts`).
 *
 * A message shown as the "Queued" chip has no entry: the chip is its text (`queued`, `written`).
 */
import type { ChatId, ContextRef, MessageId } from "./events";

/** What the composer needs to show a message again as it was typed. */
export type SentDraft = {
  text: string;
  mentions: ContextRef[];
  removedSelections?: string[];
  activeNote?: boolean;
};

export type UnsavedText = {
  /** The message it is in the note as; null while it is no message (it waits for its turn, or its
   *  tab was closed before it was sent). */
  messageId: MessageId | null;
  draft: SentDraft;
  /** A save under way holds it: that save's answer says what becomes of it. */
  inSave: boolean;
};

export function createUnsavedTexts() {
  const byChat = new Map<ChatId, UnsavedText[]>();
  const of = (chatId: ChatId): readonly UnsavedText[] => byChat.get(chatId) ?? [];
  return {
    of,
    add(chatId: ChatId, messageId: MessageId | null, draft: SentDraft): UnsavedText {
      const text = { messageId, draft, inSave: false };
      byChat.set(chatId, [...of(chatId), text]);
      return text;
    },
    /** The message `old` goes out again as `messageId`. No entry when a save wrote `old`: the note
     *  has the text. */
    resend(chatId: ChatId, old: MessageId, messageId: MessageId): UnsavedText | undefined {
      const text = of(chatId).find((t) => t.messageId === old);
      if (text) text.messageId = messageId;
      return text;
    },
    /** Takes the entries out: whoever gets one is the only one that has it. */
    take(chatId: ChatId, wanted: (text: UnsavedText) => boolean): UnsavedText[] {
      const taken = of(chatId).filter(wanted);
      const left = of(chatId).filter((t) => !taken.includes(t));
      if (left.length > 0) byChat.set(chatId, left);
      else byChat.delete(chatId);
      return taken;
    },
    clear(chatId?: ChatId) {
      if (chatId === undefined) byChat.clear();
      else byChat.delete(chatId);
    },
  };
}
