// The public entry of the agent feature that another feature may name: the service `agent.context`
// lets a view (the graph's "Attach to agent chat") attach notes to the chat being written without
// importing anything of the agent. Consumers use `getService` (`@/lib/features/services`) and take
// the TYPE from here with `import type` (erased: no runtime edge between the features); the service
// is absent while the agent feature is off.

/** The service id, one of the manifest's `provides`. */
export const AGENT_CONTEXT = "agent.context";

import type { SelectionRef } from "./lib/events";

export interface AgentContextService {
  /** Attach notes (vault-relative paths) to the draft of the active chat, as `@` mentions do, and
   *  show the pane. A new chat is made when none is open. */
  attachNotes(paths: readonly string[]): Promise<void>;
  /** Snapshot text selections (`selection` refs: path, lines and the quoted text, one per
   *  selected range) into the draft of the active chat as pins, and show the pane. A new chat is
   *  made when none is open. */
  attachSelections(sels: readonly SelectionRef[]): Promise<void>;
}

/** The service id of the chats, one of the manifest's `provides`. */
export const AGENT_CHATS = "agent.chats";

export interface AgentChatsService {
  /** Shows a chat in the pane by id (a saved chat is opened from its note); the Git history's
   *  "Open chat" on an agent version. */
  openChat(chatId: string, opts?: { background?: boolean }): Promise<void>;
  /** The same for a chat note's vault-relative path (a search hit); a path that is not a chat
   *  note rejects. `background`: a tab behind the one being read (a middle click). */
  openChatNote(path: string, opts?: { background?: boolean }): Promise<void>;
  /** Starts a chat (in `projectPath`'s project, or none) and sends `request` as its first
   *  message, then shows the pane: the Skills page's "Ask the agent to write it". */
  startChat(request: string, projectPath: string | null): Promise<void>;
}
