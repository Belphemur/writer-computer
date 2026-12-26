/**
 * Chat history and persisted-permission commands (spec sections 6.3 and 9, lane 4). Plain
 * request/response calls with their own file, like `project-client.ts`; `client.ts` stays the one
 * module for the chat transport. Types come from the shared contract in `events.ts`.
 */
import {
  callAgent as call,
  type AgentArgs as Args,
  type AgentResult as Result,
} from "@features/agent/web/ipc";
import type { RegenerateOutcome } from "./auto-title";
import type { BranchSummary, ChatId, ChatSummary, ReplaySeed } from "./events";

export type ChatFile = Result<"agent_save_chat_file">;

export type ChatAction = Args<"agent_chat_action">["action"];

export type AutoTitleArgs = {
  chatId: ChatId;
  /** `agent.title-model`; blank or `auto` means the cheapest model. */
  titleModel: string | null;
  /** The chat's own model, the fallback when the cheap one is refused. */
  chatModel: string | null;
};

export interface ChatHistoryClient {
  list(args: Args<"agent_list_chats">): Promise<ChatSummary[]>;
  /** Open or restore: the text returned is what the pane holds from now. */
  load(chatId: ChatId): Promise<Result<"agent_load_chat">>;
  /** A read that records nothing: the pane may decline the text. */
  peek(chatId: ChatId): Promise<Result<"agent_peek_chat">>;
  /** The pane took `markdown` (from a peek): the baseline a later save carries outside link
   *  changes against. */
  adopt(chatId: ChatId, markdown: string): Promise<void>;
  save(args: Args<"agent_save_chat">): Promise<ChatSummary>;
  action(
    chatId: ChatId,
    action: ChatAction,
    title?: string,
    owner?: string | null,
    epoch?: number | null,
  ): Promise<ChatSummary | null>;
  /** One small model call for a title, applied only while the user has not renamed the chat.
   *  `null`: nothing changed (no consented session, a failed call, a user title). */
  autoTitle(args: AutoTitleArgs): Promise<ChatSummary | null>;
  /** "Regenerate title" for any chat, open or not: the note on disk is the input. The user asked,
   *  so a title of their own is replaced too; the result is an automatic title. */
  regenerateTitle(
    chatId: ChatId,
    titleModel: string | null,
    hint: string | null,
  ): Promise<RegenerateOutcome>;
  /** Capped replay text for a new CLI session when the old one is gone. */
  replay(chatId: ChatId, maxTokens?: number): Promise<ReplaySeed>;
  /** The summary a branch starts from, from the chat's own agent (or the replay that stands in
   *  for it): `upTo` is the message id the branch point follows, `null` the end of the chat.
   *  `replayOnly` skips the agent (a cancelled summary's replay). */
  branchSummary(
    chatId: ChatId,
    upTo: string | null,
    titleModel: string | null,
    replayOnly?: boolean,
  ): Promise<BranchSummary>;
  /** The chat a chat note is (a search hit's path). */
  byPath(path: string): Promise<ChatSummary>;
  /** A pasted or browser-dropped image (base64) into the chat folder's hidden `assets/`. */
  saveImage(projectPath: string | null, name: string, dataBase64: string): Promise<ChatFile>;
  /** A Finder-dropped file or folder (absolute path): copied into the same folder, or, already in
   *  the vault, returned to be referenced in place. */
  importFile(projectPath: string | null, sourcePath: string): Promise<ChatFile>;
  permissionRules(projectPath: string | null): Promise<Result<"agent_permission_rules">>;
  removePermissionRule(projectPath: string | null, rule: string): Promise<void>;
}

export const chatHistoryClient: ChatHistoryClient = {
  list: (a) => call("agent_list_chats", a),
  load: (chatId) => call("agent_load_chat", { chatId }),
  peek: (chatId) => call("agent_peek_chat", { chatId }),
  adopt: async (chatId, markdown) => {
    await call("agent_adopt_chat", { chatId, markdown });
  },
  save: (a) =>
    call("agent_save_chat", {
      ...a,
      owner: a.owner ?? null,
      epoch: a.epoch ?? null,
    }),
  action: (chatId, action, title, owner, epoch) =>
    call("agent_chat_action", {
      chatId,
      action,
      title,
      owner: owner ?? null,
      epoch: epoch ?? null,
    }),
  autoTitle: (a) => call("agent_auto_title", a),
  regenerateTitle: (chatId, titleModel, hint) =>
    call("agent_regenerate_title", { chatId, titleModel, hint }),
  replay: (chatId, maxTokens) => call("agent_chat_replay", { chatId, maxTokens }),
  branchSummary: (chatId, upTo, titleModel, replayOnly) =>
    call("agent_branch_summary", { chatId, upTo, titleModel, replayOnly: replayOnly ?? null }),
  byPath: (path) => call("agent_chat_by_path", { path }),
  saveImage: (projectPath, name, dataBase64) =>
    call("agent_save_chat_file", { projectPath, name, dataBase64 }),
  importFile: (projectPath, sourcePath) =>
    call("agent_import_chat_file", { projectPath, sourcePath }),
  permissionRules: (projectPath) => call("agent_permission_rules", { projectPath }),
  removePermissionRule: (projectPath, rule) =>
    call("agent_remove_permission_rule", { projectPath, rule }).then(() => undefined),
};
