/**
 * Imperative (non-reactive) access to the agent pane for event handlers, the palette and the
 * keyboard hook (docs/react-guidelines.md: an API module, not `store.getState()` in components).
 */
import {
  regenerateChatTitle,
  useAgentStore,
  type AgentBackend,
  type AgentView,
  type Draft,
} from "@features/agent/web/stores/agent-store";
import type { ChatModelChoice } from "@features/agent/web/lib/agent-settings";
import type {
  AgentPermissionMode,
  ChatId,
  ContextRef,
  PermissionPersist,
  QuestionAnswer,
  SecretAnswer,
  SecretRunAnswer,
} from "@features/agent/web/lib/events";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { isChatFileRef } from "@features/agent/web/lib/chat-files";
import { logger } from "@/lib/logger";
import { useSettingsStore } from "@/stores/settings-store";
import { usePaneStore } from "@features/agent/web/stores/pane-store";

export const toggleAgentPane = () => useAgentStore.getState().togglePane();
export const openAgentPane = () => useAgentStore.getState().openPane();
export const closeAgentPane = () => useAgentStore.getState().closePane();
export const setAgentPaneWidth = (w: number, persist = true) =>
  usePaneStore.getState().setWidth(w, persist);
export const persistAgentPaneWidth = () => usePaneStore.getState().persistWidth();
export const openSavedAgentChat = (id: ChatId) => useAgentStore.getState().openSavedChat(id);
export const setAgentView = (v: AgentView) => useAgentStore.getState().setView(v);
export const setAgentBackend = (b: AgentBackend) => useAgentStore.getState().setBackend(b);

/** Opens the pane on a fresh chat ("Agent: new chat"). */
export function startNewAgentChat(projectPath?: string | null, backendId?: string) {
  const s = useAgentStore.getState();
  s.newChat(projectPath, backendId);
  usePaneStore.getState().setOpen(true);
}
/** Opens the pane on the history view ("Agent: history"). Lane 4 renders the list. */
export function openAgentHistory() {
  const s = useAgentStore.getState();
  if (s.order.length === 0) s.newChat();
  usePaneStore.getState().setOpen(true);
  s.setView("history");
}
/** History "Regenerate title": any chat, open or not; an open chat updates live. */
export const regenerateAgentChatTitle = regenerateChatTitle;
/** "Reload session" on the active chat (header button, palette, `/reload` runs the same store path). */
export const reloadAgentSession = () => useAgentStore.getState().reloadSession();
/** Branches a chat (Branch, Branch from here, a locked harness chip's other agent): a summary
 *  from the chat's own agent, then a new chat that starts from it. */
export const branchAgentChat = (
  id: ChatId,
  opts?: { upTo?: string | null; backendId?: string; parentBackend?: string | null },
) => useAgentStore.getState().branchChat(id, opts);
/** The branch card's Cancel (the replay stands in) and Retry (after a failure). */
export const cancelAgentBranch = (id: ChatId) => useAgentStore.getState().cancelBranch(id);
export const dropAgentBranch = (id: ChatId) => useAgentStore.getState().dropBranch(id);
export const retryAgentBranch = (id: ChatId) => useAgentStore.getState().retryBranch(id);
export const closeAgentChat = (id: ChatId) => useAgentStore.getState().closeChat(id);
export const selectAgentChat = (id: ChatId) => useAgentStore.getState().selectChat(id);
export const cycleAgentChat = (d: 1 | -1) => useAgentStore.getState().cycleChat(d);
export const setAgentDraft = (id: ChatId, patch: Partial<Draft>) =>
  useAgentStore.getState().setDraft(id, patch);
export const addAgentDraftImages = (id: ChatId, refs: readonly ContextRef[]) =>
  useAgentStore.getState().addDraftImages(id, refs);
export const sendAgentMessage = (text: string) => useAgentStore.getState().sendMessage(text);
/** Cmd+Enter and "Send now": steers the text (or, with none, the queued messages) into the
 *  running turn. */
export const sendAgentNow = (text: string) => useAgentStore.getState().sendNow(text);
export const stopAgent = () => useAgentStore.getState().stop();
export const removeQueuedMessage = (id: ChatId) => useAgentStore.getState().removeQueued(id);
/** Sends the last message again, or the undelivered steer `steerId`. */
export const retryAgent = (steerId?: string) => useAgentStore.getState().retry(steerId);
export const detectAgentBinary = (backendId: string, override?: string | null) =>
  useAgentStore.getState().detectBinary(backendId, override);
export const setAgentChatBackend = (chatId: ChatId, backendId: string) =>
  useAgentStore.getState().setChatBackend(chatId, backendId);
export const decideAgentPermission = (
  requestId: string,
  decision: "allow" | "deny",
  persist?: PermissionPersist,
  message?: string,
  rules?: string[],
) => useAgentStore.getState().decidePermission(requestId, decision, persist, message, rules);
export const answerAgentQuestion = (requestId: string, answers: QuestionAnswer[] | null) =>
  useAgentStore.getState().answerQuestion(requestId, answers);
export const answerAgentSecret = (requestId: string, answer: SecretAnswer, name?: string) =>
  useAgentStore.getState().answerSecret(requestId, answer, name);
export const openAgentSecretEntry = (requestId: string, name: string) =>
  useAgentStore.getState().openSecretEntry(requestId, name);
export const openAgentSecretEntryWithValue = (
  projectPath: string | null,
  suggestedName: string | null,
  value: string,
) => useAgentStore.getState().openSecretEntryWithValue(projectPath, suggestedName, value);
export const answerAgentSecretRun = (
  requestId: string,
  answer: SecretRunAnswer,
  readOnly: string[] = [],
) => useAgentStore.getState().answerSecretRun(requestId, answer, readOnly);
export const revokeAgentChatAllow = (allowId: string) =>
  useAgentStore.getState().revokeChatAllow(allowId);
export const setAgentPermissionMode = (m: AgentPermissionMode) =>
  useAgentStore.getState().setPermissionMode(m);
export const setAgentChatModel = (model: string | null, effort?: ChatModelChoice["effort"]) =>
  useAgentStore.getState().setChatModel(model, effort);
/** "Set as default" in the model menu: writes the chat's backend's model ("" is the agent's
 *  default) and effort settings. */
export async function setAgentDefaultModel(
  choice: ChatModelChoice,
  backendId: string,
): Promise<void> {
  const { setSetting } = useSettingsStore.getState();
  const { keys } = backendOrDefault(backendId);
  await setSetting(keys.model, choice.model ?? "");
  await setSetting(keys.effort, choice.effort ?? "default");
}
export const openNewProjectDialog = (opts?: { folder?: string | null }) =>
  useAgentStore.getState().openNewProjectDialog(opts);

export function hasPendingAgentPermission(): boolean {
  const s = useAgentStore.getState();
  const chat = s.activeChatId ? s.chats[s.activeChatId] : null;
  return (chat?.pendingPermissions.length ?? 0) > 0;
}

export const loadAgentSkills = (projectPath: string | null, backendId: string) =>
  useAgentStore.getState().loadSkills(projectPath, backendId);

/** The chats that were open in this vault come back (once per vault); a failure is logged, the
 *  pane starts empty. Called by the pane when it mounts, so the store loads on first use. */
export const restoreAgentChats = (root: string) =>
  useAgentStore
    .getState()
    .restoreChats(root)
    .catch((e: unknown) => logger.warn("agent", `could not restore the open chats: ${String(e)}`));

/** The images and PDFs the chat's draft holds now. */
export const draftFileCount = (id: ChatId): number =>
  useAgentStore.getState().drafts[id]?.mentions.filter(isChatFileRef).length ?? 0;
