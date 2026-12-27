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
  /** Its place among the texts of this window, by when it was written. */
  at: number;
  /** A save under way holds it: that save's answer says what becomes of it. */
  inSave: boolean;
  /** The vault it was written in: a copy of the vault has a chat with the same id. */
  root: string | null;
};

/** `currentRoot`: the vault that is open. Only its texts are answered for a chat. */
export function createUnsavedTexts(currentRoot: () => string | null) {
  const byChat = new Map<ChatId, UnsavedText[]>();
  let last = 0;
  /** The place of a text written now. */
  const place = () => ++last;
  const all = (chatId: ChatId): readonly UnsavedText[] => byChat.get(chatId) ?? [];
  const keep = (chatId: ChatId, left: UnsavedText[]) =>
    left.length > 0 ? byChat.set(chatId, left) : byChat.delete(chatId);
  const of = (chatId: ChatId): readonly UnsavedText[] => {
    const root = currentRoot();
    return all(chatId).filter((t) => t.root === root);
  };
  /** Takes these entries out, also those of a vault that was closed since. */
  const remove = (chatId: ChatId, texts: readonly UnsavedText[]) =>
    void keep(
      chatId,
      all(chatId).filter((t) => !texts.includes(t)),
    );
  return {
    place,
    remove,
    of,
    add(chatId: ChatId, messageId: MessageId | null, draft: SentDraft, at = place()): UnsavedText {
      const text = { messageId, draft, at, inSave: false, root: currentRoot() };
      byChat.set(
        chatId,
        [...all(chatId), text].sort((a, b) => a.at - b.at),
      );
      return text;
    },
    /** The note does not hold the message any more: its text is here, once, as it was typed and
     *  where it was (`at`), and no save under way answers for it. */
    restore(chatId: ChatId, messageId: MessageId, draft: SentDraft, at?: number) {
      const old = of(chatId).find((t) => t.messageId === messageId);
      if (!old) return void this.add(chatId, messageId, draft, at);
      byChat.set(
        chatId,
        all(chatId).map((t) => (t === old ? { ...old, inSave: false } : t)),
      );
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
      remove(chatId, taken);
      return taken;
    },
    clear(chatId?: ChatId) {
      if (chatId === undefined) byChat.clear();
      else remove(chatId, of(chatId));
    },
  };
}
