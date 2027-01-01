/**
 * Domain hooks for the native agent pane. Components import these, never `web/stores/agent-store`
 * (docs/react-guidelines.md). One selector per hook; imperative actions live in `agent-api.ts`.
 */
import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { usePaneStore } from "@features/agent/web/stores/pane-store";
import { hasChatStarted, skillsKey, useAgentStore } from "@features/agent/web/stores/agent-store";
import { useBranchLoadStore } from "@features/agent/web/stores/branch-load-store";
import { useSettingsStore } from "@/stores/settings-store";
import { agentSettingsFrom, type ChatModelChoice } from "@features/agent/web/lib/agent-settings";
import type { AgentPermissionMode } from "@features/agent/web/lib/events";
import { useActiveFilePath } from "@/hooks/use-tabs";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import type { ChatId } from "@features/agent/web/lib/events";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { useChatId } from "@features/agent/web/lib/chat-id-context";
import { contextStatus, type ContextStatus } from "@features/agent/web/lib/context-usage";

export type { SkillsEntry } from "@features/agent/web/stores/agent-store";
export type {
  Draft,
  AgentView,
  AgentBackend,
  QueuedMessage,
} from "@features/agent/web/stores/agent-store";
/** The selection refs the next message would carry (the live chips' one policy, shared with the send). */
export { pendingSelections } from "@features/agent/web/stores/agent-store";
export { contextRefKey } from "@features/agent/web/lib/context-text";
export type { Chat, Turn, Block, PermissionView } from "@features/agent/web/lib/transcript";

export function useIsAgentPaneOpen() {
  return usePaneStore((s) => s.open);
}
export function useAgentPaneWidth() {
  return usePaneStore((s) => s.width);
}
export function useHistoryError() {
  return useAgentStore((s) => s.historyError);
}
export function useAgentView() {
  return useAgentStore((s) => s.view);
}
export function useAgentBackend() {
  return useAgentStore((s) => s.backend);
}
/** What program detection said about a backend; null before it ran (or when it failed). */
export function useAgentBinary(backendId: string) {
  return useAgentStore((s) => s.binaries[backendId] ?? null);
}
export function useAgentChatIds() {
  return useAgentStore((s) => s.order);
}
export function useActiveChatId() {
  return useAgentStore((s) => s.activeChatId);
}
export function useAgentChat(chatId: ChatId | null) {
  return useAgentStore((s) => (chatId ? (s.chats[chatId] ?? null) : null));
}
/** What the harness chip needs of a chat: its backend and project, and whether it has started
 *  (the backend is then locked). Shallow, so a streaming turn does not re-render the chip. */
export function useChatBackendLock(chatId: ChatId | null) {
  return useAgentStore(
    useShallow((s) => {
      const chat = chatId ? s.chats[chatId] : undefined;
      return {
        exists: !!chat,
        backendId: chat?.backendId ?? null,
        projectPath: chat?.projectPath ?? null,
        locked: chat ? hasChatStarted(chat) : false,
      };
    }),
  );
}
/** The chat being summarized for a branch, if any (the parent: its menu items wait). */
export function useBranching() {
  return useAgentStore((s) => s.branching);
}
/** What a new branched chat waits for: its summary is being written or could not be made. */
export function useBranchLoad(chatId: ChatId) {
  return useBranchLoadStore((s) => s.loads[chatId]);
}
/** The summary a branched chat carries in its draft (shown as its first card, sent with its first
 *  message), `undefined` when it has none (or the user dropped it). */
export function useBranchSummaryRef(chatId: ChatId) {
  return useAgentStore((s) => {
    const m = s.drafts[chatId]?.mentions.find((r) => r.kind === "branch-summary");
    return m?.kind === "branch-summary" ? m : undefined;
  });
}
/** Where a chat branched from (its note's link), `null` for a chat that did not. */
export function useBranchOrigin(chatId: ChatId) {
  const parentId = useAgentStore((s) => s.notes[chatId]?.meta.parentId);
  const branchedAt = useAgentStore((s) => s.notes[chatId]?.meta.branchedAt);
  return parentId ? { parentId, branchedAt } : null;
}
/** The messages of a chat's note (their ids are the branch points). */
export function useChatNoteMessages(chatId: ChatId) {
  return useAgentStore((s) => s.notes[chatId]?.messages);
}
/** The note's messages now, without subscribing: for what is only needed when the user acts. */
export function readChatNoteMessages(chatId: ChatId) {
  return useAgentStore.getState().notes[chatId]?.messages;
}
/** The chat's turns now, without subscribing. */
export function readChatTurns(chatId: ChatId) {
  return useAgentStore.getState().chats[chatId]?.turns ?? [];
}
export function useChatTitle(chatId: ChatId) {
  return useAgentStore((s) => s.chats[chatId]?.title ?? "");
}
/** The vault-relative project folder the chat runs in, null for the vault root. */
export function useChatProjectPath(chatId: ChatId) {
  return useAgentStore((s) => s.chats[chatId]?.projectPath ?? null);
}
export function useChatState(chatId: ChatId) {
  return useAgentStore((s) => s.chats[chatId]?.state ?? "idle");
}
/** The owner of the followed chat is live: what this vault has not can be asked for. */
export function useChatFollowed(chatId: ChatId | undefined): boolean {
  return useAgentStore((s) => (chatId ? s.chats[chatId]?.remoteFollowing === true : false));
}
/** What the owner of a followed chat takes from here; `undefined` for any other chat. */
export function useRemoteTakes(chatId: ChatId) {
  return useAgentStore((s) => s.chats[chatId]?.remoteTakes);
}
export function useAgentDraft(chatId: ChatId | null) {
  return useAgentStore((s) => (chatId ? s.drafts[chatId] : undefined));
}
export function useQueuedMessage(chatId: ChatId | null) {
  return useAgentStore((s) => (chatId ? s.queued[chatId] : undefined));
}
export function useFocusComposerTick() {
  return useAgentStore((s) => s.focusComposerTick);
}
export function useAgentProjectPath() {
  return useAgentStore((s) => s.currentProjectPath);
}
export function useNewProjectDialog() {
  return useAgentStore((s) => s.newProjectDialog);
}

/** The chat's permission mode: the composer choice, else the `agent.permission-mode` setting. */
export function useChatPermissionMode(chatId: ChatId | null): AgentPermissionMode {
  const override = useAgentStore((s) => (chatId ? s.modes[chatId] : undefined));
  const fromSettings = useSettingsStore((s) => s.settings["agent.permission-mode"]);
  return override ?? agentSettingsFrom({ "agent.permission-mode": fromSettings }).permissionMode;
}

/** What the model chip shows for a chat: the requested model (chat choice, else the settings) and
 *  the one the CLI reported after the last turn (the truth). */
export function useChatModel(chatId: ChatId | null): {
  choice: ChatModelChoice;
  reported: string | null;
  sessionModel: string | null;
  /** Selected in a running session, not yet confirmed by the CLI. */
  pending: boolean;
  /** The chat's backend (its keys hold the defaults). */
  backendId: string;
} {
  const backendId = useAgentStore((s) => (chatId ? s.chats[chatId]?.backendId : undefined));
  const own = useAgentStore((s) => (chatId ? s.chatModels[chatId] : undefined));
  const reported = useAgentStore((s) => (chatId ? (s.chats[chatId]?.reportedModel ?? null) : null));
  const sessionModel = useAgentStore((s) =>
    chatId ? (s.chats[chatId]?.session?.model ?? null) : null,
  );
  const pending = useAgentStore((s) => (chatId ? !!s.modelPending[chatId] : false));
  // a new chat starts on its backend's default model and effort
  const backend = backendOrDefault(backendId);
  const model = useSettingsStore((s) => s.settings[backend.keys.model]);
  const effort = useSettingsStore((s) => s.settings[backend.keys.effort]);
  const base = useMemo(() => {
    const d = agentSettingsFrom(
      { [backend.keys.model]: model, [backend.keys.effort]: effort },
      backend,
    );
    return { model: d.model, effort: d.effort };
  }, [backend, model, effort]);
  return { choice: own ?? base, reported, sessionModel, pending, backendId: backend.id };
}

/** The backend of the chat a transcript card belongs to (Claude's outside a chat). */
export function useChatBackendId(): string {
  const chatId = useChatId();
  const id = useAgentStore((s) => (chatId ? s.chats[chatId]?.backendId : undefined));
  return backendOrDefault(id).id;
}

/** How full the chat's context window is (`web/lib/context-usage.ts`); null without a chat. */
export function useChatContext(chatId: ChatId | null): ContextStatus | null {
  const chat = useAgentChat(chatId);
  const { choice } = useChatModel(chatId);
  return useMemo(() => (chat ? contextStatus(chat, choice.model) : null), [chat, choice.model]);
}

/** Is the active-note chip allowed by `agent.attach-active-note` (default on)? */
export function useAttachActiveNoteSetting(): boolean {
  return useSettingsStore((s) => s.settings["agent.attach-active-note"]) !== false;
}

/** Skills on disk for a chat's project (vault root when null), as last loaded. */
export function useDiskSkills(projectPath: string | null, backendId: string) {
  return useAgentStore((s) => s.skills[skillsKey(projectPath, backendId)]);
}

/** The note open in the editor, vault-relative; null when none is open or it is outside the vault. */
export function useActiveNoteRelative(): string | null {
  const path = useActiveFilePath();
  const root = useWorkspaceRoot();
  if (!path || !root) return null;
  const base = root.endsWith("/") ? root : `${root}/`;
  return path.startsWith(base) ? path.slice(base.length) : null;
}

/** The CLI's last reported slash commands and skills in this window (null before any chat started). */
export function useCliCatalog() {
  return useAgentStore((s) => s.cliCatalog);
}
