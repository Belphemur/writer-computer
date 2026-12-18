// `openChatNote` resolves the chat through the backend's index: the vault's chat list is never
// polled, so a path it still maps to an old id must not decide.
import { describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  byPath: vi.fn(async (_p: string) => ({ chatId: "B" })),
  openSavedChat: vi.fn(async (_id: string) => {}),
}));
vi.mock("@features/agent/web/lib/chat-history-client", () => ({
  chatHistoryClient: { byPath: h.byPath },
}));
vi.mock("@features/agent/web/stores/agent-store", () => ({
  useAgentStore: { getState: () => ({ openSavedChat: h.openSavedChat }) },
}));

import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { agentChatsService } from "@features/agent/web/service";

describe("openChatNote", () => {
  it("opens the chat the index names for the path, not the one a stale list holds", async () => {
    useChatFamilyStore.setState({
      byId: { A: { chatId: "A", path: ".chats/p.md" } },
    } as never);
    await agentChatsService.openChatNote(".chats/p.md");
    expect(h.byPath).toHaveBeenCalledWith(".chats/p.md");
    expect(h.openSavedChat).toHaveBeenCalledWith("B");
  });
});
