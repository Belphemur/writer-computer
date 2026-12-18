// The `agent.context` service (`api.ts`). Import-light: it is registered with the feature at
// startup, so the chat store and everything under `lib/` load only when the service is first used.
import type { AgentChatsService, AgentContextService } from "./api";

export const agentContextService: AgentContextService = {
  async attachNotes(paths) {
    if (paths.length === 0) return;
    const { attachNotesToDraft } = await import("./lib/attach-notes");
    attachNotesToDraft(paths);
  },
  async attachSelections(sels) {
    const { attachSelectionsToDraft } = await import("./lib/attach-notes");
    attachSelectionsToDraft(sels);
  },
};

export const agentChatsService: AgentChatsService = {
  async startChat(request, projectPath) {
    const api = await import("@features/agent/web/hooks/agent-api");
    api.startNewAgentChat(projectPath);
    await api.sendAgentMessage(request);
  },
  async openChat(chatId) {
    const { useAgentStore } = await import("@features/agent/web/stores/agent-store");
    await useAgentStore.getState().openSavedChat(chatId);
  },
  async openChatNote(path) {
    const [{ useAgentStore }, { chatHistoryClient }, { useChatFamilyStore }] = await Promise.all([
      import("@features/agent/web/stores/agent-store"),
      import("./lib/chat-history-client"),
      import("@features/agent/web/stores/chat-family-store"),
    ]);
    // a chat the vault list already knows by this path needs no lookup
    const known = Object.values(useChatFamilyStore.getState().byId).find((c) => c.path === path);
    const chatId = known?.chatId ?? (await chatHistoryClient.byPath(path)).chatId;
    await useAgentStore.getState().openSavedChat(chatId);
  },
};
