// The desktop Server feature (SPECs/server-mode-spec.md §5.2): Settings > Server lists the
// configured hosts and opens the setup dialog (Docker target → start and pair → agents → logins
// → Matrix gateway → done). Import-light: the page and everything that talks to a host (`ipc.ts` and
// the generated bindings) are lazy chunks, pinned by a startup-graph test.
import { featureEvents } from "@/lib/features/events";
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import {
  notifyChatMovedToServer,
  notifyChatReturned,
  notifyRemoteHostsChanged,
} from "@/lib/features/remote-chats";
import { logger } from "@/lib/logger";
import type { AgentRemoteChatContribution } from "@/lib/features/remote-chats";

export const SERVER_SECTION_ID = "server";

const remoteChats = () => import("./remote-chats");
const lazyRemoteChats: AgentRemoteChatContribution = {
  id: "server.remote-chats",
  remoteChat: async (args) => (await remoteChats()).serverRemoteChats.remoteChat(args),
  moveTarget: async () => (await remoteChats()).serverRemoteChats.moveTarget(),
  hasHost: async () => (await remoteChats()).serverRemoteChats.hasHost(),
  canMoveChat: async (args) => (await remoteChats()).serverRemoteChats.canMoveChat(args),
};

const windowEvents = featureEvents<{
  /** `quiet`: another window on this vault says why; this one only takes the note in. */
  "chat-returned": { chatId: string; message: string; quiet?: boolean };
}>(manifest.id);

export default defineFeature({
  id: manifest.id,
  // A host accepted `ownership.request` (Matrix `/take`): the open pane goes read-only with a
  // "Moved to server" notice through the core bus (no cross-feature import).
  activate: (ctx) => {
    ctx.listen<{ chatId: string }>("chat-moved", (p) => notifyChatMovedToServer(p.chatId));
    // This window's own listener: a window of another vault does not have the chat, and would only
    // show a notice about one it does not know (`ctx.listen` hears what is sent to any window).
    const returned = (async () =>
      windowEvents.listen("chat-returned", (p) => {
        const shown = notifyChatReturned(p.chatId, p.quiet ? null : p.message);
        if (!shown && !p.quiet) showEditorNotice(p.message);
      }))();
    returned.catch((e) => logger.error("server", `chat-returned is not heard: ${String(e)}`));
    ctx.onDispose(() => void returned.then((off) => off()).catch(() => {}));
    ctx.listen<null>("hosts-changed", () => notifyRemoteHostsChanged());
    // a persistent connection coming online re-probes followed chats that were offline
    // and a lost one stops their live dot
    ctx.listen<{ hostId: string; connected: boolean }>("connection-status", (p) => {
      if (p.connected) notifyRemoteHostsChanged();
      else
        void remoteChats()
          .then((m) => m.relayDisconnect(p.hostId))
          .catch((e) => logger.warn("server", `a lost connection was not relayed: ${String(e)}`));
    });
  },
  contributes: {
    agentRemoteChats: [lazyRemoteChats],
    settingsSection: {
      id: SERVER_SECTION_ID,
      label: "Server",
      order: 48,
      load: () => import("./components/server-section").then((m) => ({ default: m.ServerSection })),
    },
  },
});
