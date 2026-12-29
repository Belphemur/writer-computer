import type { Chat } from "@features/agent/web/hooks/use-agent";
import { CHAT_NOTE_MISSING_NOTICE, useAgentStore } from "@features/agent/web/stores/agent-store";

const LINK =
  "ml-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--text-muted)] underline hover:text-[var(--text-primary)]";

/** Footer under the composer: only a save error, or the missing-note state with its one action.
 *  The cost shows once per turn in the timeline; the context fill is the ring. */
export function UsageLine({ chat }: { chat: Chat }) {
  if (chat.noteMissing)
    return (
      <p
        role="alert"
        data-agent-save-error
        data-agent-note-missing
        className="px-4 pb-2 text-[11px] text-[var(--agent-error)]"
      >
        {CHAT_NOTE_MISSING_NOTICE}
        <button
          type="button"
          className={LINK}
          onClick={() => useAgentStore.getState().saveMissingChatAsNewNote(chat.chatId)}
        >
          Save as new note
        </button>
      </p>
    );
  if (chat.saveError)
    return (
      <p
        role="alert"
        data-agent-save-error
        className="px-4 pb-2 text-[11px] text-[var(--agent-error)]"
      >
        This chat could not be saved: {chat.saveError}
      </p>
    );
  return null;
}
