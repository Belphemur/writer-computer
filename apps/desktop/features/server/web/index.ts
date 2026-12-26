// The desktop Server feature (SPECs/server-mode-spec.md §5.2): Settings > Server lists the
// configured hosts and opens the setup dialog (Docker target → start and pair → agents → logins
// → done). Import-light: the page is a lazy chunk; every control call is on demand.
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import {
  notifyChatMovedToServer,
  notifyChatReturned,
  notifyRemoteHostsChanged,
} from "@/lib/features/remote-chats";
import { serverRemoteChats } from "./remote-chats";

export const SERVER_SECTION_ID = "server";

export default defineFeature({
  id: manifest.id,
  // A host accepted `ownership.request` (Matrix `/take`): the open pane goes read-only with a
  // "Moved to server" notice through the core bus (no cross-feature import).
  activate: (ctx) => {
    ctx.listen<{ chatId: string }>("chat-moved", (p) => notifyChatMovedToServer(p.chatId));
    ctx.listen<{ chatId: string; message: string }>("chat-returned", (p) => {
      if (!notifyChatReturned(p.chatId, p.message)) showEditorNotice(p.message);
    });
    ctx.listen<null>("hosts-changed", () => notifyRemoteHostsChanged());
    // a persistent connection coming online re-probes followed chats that were offline
    ctx.listen<{ connected: boolean }>("connection-status", (p) => {
      if (p.connected) notifyRemoteHostsChanged();
    });
  },
  contributes: {
    agentRemoteChats: [serverRemoteChats],
    settingsSection: {
      id: SERVER_SECTION_ID,
      label: "Server",
      order: 48,
      load: () => import("./components/server-section").then((m) => ({ default: m.ServerSection })),
    },
  },
});
