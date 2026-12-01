import type { WorkspaceListenerContribution } from "@/lib/features/workspace-events";
import { syncChatNoteFromDisk } from "@features/agent/web/lib/store-lifecycle";

// A note the pane has open, rewritten by a rename of a note it links to (relocate rewrites links
// in every note, chat notes included), is an outside change for the pane's view: a quiet chat
// takes the rewritten messages. (Its next save keeps the rewrite either way: Rust carries the
// links someone else rewrote since the pane last sent or adopted the note, `chat_store`.)
// Light: it loads nothing, and the store, when loaded, picks the chat whose note path is `path`
// (none: nothing happens).
export const chatDiskSyncListener: WorkspaceListenerContribution = {
  id: "agent.chat-disk-sync",
  onFileChanged(kind, path) {
    if (kind === "delete") return;
    return syncChatNoteFromDisk(path).then(() => undefined);
  },
};
