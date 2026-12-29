// The typed client of the agent's Rust half: every command goes through `featureInvoke` (route
// `plugin:agent|<command>`, manifest guard), the event through `featureEvents`. This is the ONLY
// module that imports the generated `bindings.ts` (tauri-specta, rewritten by
// `WRITER_UPDATE_BINDINGS=1 cargo test bindings`), and only for types, so the generated runtime
// stays out of the app.
//
// `AgentCommands` is the argument object of each command as the pane uses them (argument names are
// the one thing the generated functions do not keep as a type) and its result, which is always the
// generated one (`Ret`): no wire result is described by hand. The pane's own types
// (`web/lib/events.ts`) re-export the generated ones and add the UI-only fields (`ContextRef.label`).
// This is the one client that is not a thin call of the generated `commands.*` (every call site of
// the pane passes an object), so its keys are the one hand-typed thing: `agent-ipc.test.ts` drives
// every command through `describeFeatureIpc` and holds each key to the bindings' (camelCase).
import { featureEvents } from "@/lib/features/events";
import { featureInvoke } from "@/lib/features/ipc";
import manifest from "../feature.json";
import type {
  AgentEventEnvelope,
  AgentSettings,
  ChatActionName,
  ContextRef,
  Effort,
  MemoryScope,
  PermissionDecision,
  PermissionPersist,
  ProjectUpdate,
  QuestionAnswer,
  SecretAnswer,
  SecretRunAnswer,
  commands,
} from "./bindings";

export type * from "./bindings";

type Gen = typeof commands;
type Camel<S extends string> = S extends `${infer A}_${infer B}`
  ? `${A}${Capitalize<Camel<B>>}`
  : S;
/** Result of a command, from the generated function of the same name. */
type Ret<K extends string> = Awaited<ReturnType<Gen[Camel<K> & keyof Gen]>>;

/** A Rust `Option<T>` argument: may be left out or null. */
type Opt<T> = T | null | undefined;

type Command<K extends string, A extends object> = { args: A; result: Ret<K> };

export interface AgentCommands {
  agent_detect_binary: Command<"agent_detect_binary", { binaryOverride?: Opt<string> }>;
  /** The models the backend's program lists (null: Claude's). */
  agent_list_models: Command<"agent_list_models", { backend?: Opt<string> }>;
  /** The last list the backend's program gave, read without running it (null: never). */
  agent_known_models: Command<"agent_known_models", { backend?: Opt<string> }>;
  agent_start: Command<
    "agent_start",
    {
      chatId: string;
      /** Vault-relative project folder, or null for the vault root. */
      projectPath: string | null;
      /** The chat's backend id (`backends.ts`); null: Claude. */
      backend: string | null;
      resumeSessionId: string | null;
      settings: AgentSettings;
      /** The project's `AGENTS.md` text is injected through this. */
      appendSystemPrompt: string | null;
    }
  >;
  agent_send: Command<
    "agent_send",
    { chatId: string; messageId: string; text: string; context: ContextRef[] }
  >;
  /** `agent_send` into the running turn at once, never queued (an ordinary send when idle). */
  agent_steer: Command<
    "agent_steer",
    { chatId: string; messageId: string; text: string; context: ContextRef[] }
  >;
  /** A plain line into the running turn at once (Enter): the CLI injects it after the next tool
   *  result or runs it after the turn; `message-received` is the receipt. */
  agent_queue: Command<
    "agent_queue",
    { chatId: string; messageId: string; text: string; context: ContextRef[] }
  >;
  /** Takes a waiting `agent_queue` line back: true when it will never run, false when the CLI
   *  already took it. */
  agent_unqueue: Command<"agent_unqueue", { chatId: string; messageId: string }>;
  agent_cancel: Command<"agent_cancel", { chatId: string }>;
  agent_permission: Command<
    "agent_permission",
    {
      chatId: string;
      requestId: string;
      decision: PermissionDecision;
      persist?: Opt<PermissionPersist>;
      /** The offered rules (their `ruleContent`) the user kept ticked; absent keeps them all. */
      rules?: Opt<string[]>;
      /** Shown to the model on deny. */
      message?: Opt<string>;
    }
  >;
  /** Answers an open question card; `answers` null (or left out) declines it. */
  agent_answer_question: Command<
    "agent_answer_question",
    { chatId: string; requestId: string; answers?: Opt<QuestionAnswer[]> }
  >;
  /** Answers an open secret request card without a value (grant, not now, don't ask again). */
  agent_answer_secret: Command<
    "agent_answer_secret",
    { chatId: string; requestId: string; answer: SecretAnswer; name?: Opt<string> }
  >;
  /** Opens the secret-entry window for a row of the open request card: the value is typed there. */
  agent_open_secret_entry: Command<
    "agent_open_secret_entry",
    { chatId: string; requestId: string; name: string }
  >;
  /** Opens the same window for a token the composer found; the value is held there. */
  agent_open_secret_entry_with_value: Command<
    "agent_open_secret_entry_with_value",
    { projectPath: Opt<string>; suggestedName: Opt<string>; value: string }
  >;
  /** Answers the approval of an online run's secrets: once (a one-shot ticket) or deny.
   *  `readOnly`: the real folders the user made read-only on the card. */
  agent_answer_secret_run: Command<
    "agent_answer_secret_run",
    { chatId: string; requestId: string; answer: SecretRunAnswer; readOnly?: Opt<string[]> }
  >;
  /** Stops one "allowed for this chat" of a run's secrets: the next run that names them asks again. */
  agent_revoke_chat_allow: Command<"agent_revoke_chat_allow", { chatId: string; allowId: string }>;
  agent_set_permission_mode: Command<
    "agent_set_permission_mode",
    { chatId: string; mode: AgentSettings["permissionMode"] }
  >;
  agent_set_model: Command<
    "agent_set_model",
    { chatId: string; model: string | null; effort: Effort | null }
  >;
  /** "Reload session": restart an idle chat's process (`--resume`); `busy` during a turn or card. */
  agent_reload: Command<"agent_reload", { chatId: string }>;
  agent_close: Command<"agent_close", { chatId: string }>;
  agent_resume: Command<"agent_resume", { chatId: string; sessionId: string }>;
  /** Events with seq > afterSeq still buffered (bounded ring), plus the current state. */
  agent_snapshot: Command<"agent_snapshot", { chatId: string; afterSeq: number }>;
  /** The diffs of a finished turn; `null` once the in-memory snapshot is gone (app restart). */
  agent_turn_changes: Command<"agent_turn_changes", { chatId: string; turnId: string }>;
  /** The chat's session diff (every note it changed against its first touch); `null`: none yet. */
  agent_session_changes: Command<"agent_session_changes", { chatId: string }>;
  /** Undo: restore the pre-turn content; one outcome per path; `null` when the snapshot is gone. */
  agent_revert_changes: Command<
    "agent_revert_changes",
    { chatId: string; turnId: string; paths: string[] }
  >;
  agent_list_skills: Command<
    "agent_list_skills",
    { projectPath: string | null; backend: string | null }
  >;
  /** A backend's MCP servers menu (null: Claude). `refresh` reads the list now; without it only
   *  what the chats and earlier reads have seen comes back. */
  agent_mcp_servers: Command<"agent_mcp_servers", { backend: string | null; refresh: boolean }>;
  /** A switch of the backend's setting changed: puts it in force and marks the chats stale. */
  agent_mcp_apply: Command<"agent_mcp_apply", { backend: string | null }>;
  /** The vault memory and, with a project, that project's (`.writer/memory/`, `<project>/.memory/`). */
  agent_memory_list: Command<"agent_memory_list", { projectPath: string | null }>;
  agent_memory_delete: Command<
    "agent_memory_delete",
    { scope: MemoryScope; projectPath: string | null; name: string }
  >;
  agent_memory_forget_all: Command<
    "agent_memory_forget_all",
    { scope: MemoryScope; projectPath: string | null }
  >;
  /** The user-clicked import of Claude Code's own memory for this vault and its projects. */
  agent_memory_import_claude: Command<"agent_memory_import_claude", Record<string, never>>;
  /** `all: true` lists every project's chats; `query` filters by title and first user message. */
  agent_list_chats: Command<
    "agent_list_chats",
    {
      projectPath: string | null;
      includeArchived?: Opt<boolean>;
      all?: Opt<boolean>;
      query?: Opt<string>;
    }
  >;
  agent_load_chat: Command<"agent_load_chat", { chatId: string }>;
  agent_peek_chat: Command<"agent_peek_chat", { chatId: string }>;
  agent_adopt_chat: Command<"agent_adopt_chat", { chatId: string; markdown: string }>;
  agent_save_chat: Command<
    "agent_save_chat",
    {
      chatId: string;
      markdown: string;
      titleHint?: Opt<string>;
      owner?: Opt<string>;
      epoch?: Opt<number>;
    }
  >;
  agent_chat_action: Command<
    "agent_chat_action",
    {
      chatId: string;
      action: ChatActionName;
      title?: Opt<string>;
      owner?: Opt<string>;
      epoch?: Opt<number>;
    }
  >;
  agent_auto_title: Command<
    "agent_auto_title",
    { chatId: string; titleModel?: Opt<string>; chatModel?: Opt<string> }
  >;
  agent_regenerate_title: Command<
    "agent_regenerate_title",
    { chatId: string; titleModel?: Opt<string>; hint?: Opt<string> }
  >;
  agent_chat_replay: Command<"agent_chat_replay", { chatId: string; maxTokens?: Opt<number> }>;
  /** The summary a branched chat starts from: the chat's own agent writes it from the saved note
   *  up to `upTo` (a message id; null: the whole chat), or the replay of the note says it could
   *  not (`replayOnly`: the replay alone, a cancelled summary's). */
  agent_branch_summary: Command<
    "agent_branch_summary",
    { chatId: string; upTo?: Opt<string>; titleModel?: Opt<string>; replayOnly?: Opt<boolean> }
  >;
  /** The chat a chat note is, from its vault-relative path (a Chats search hit). */
  agent_chat_by_path: Command<"agent_chat_by_path", { path: string }>;
  /** A pasted or browser-dropped image (base64) into the chat's hidden `assets/` folder. */
  agent_save_chat_file: Command<
    "agent_save_chat_file",
    { projectPath: string | null; name: string; dataBase64: string }
  >;
  /** A Finder-dropped file or folder (absolute path): copied into the chat's `assets/` folder, or
   *  referenced in place when it is already in the vault. */
  agent_import_chat_file: Command<
    "agent_import_chat_file",
    { projectPath: string | null; sourcePath: string }
  >;
  agent_permission_rules: Command<"agent_permission_rules", { projectPath: string | null }>;
  agent_remove_permission_rule: Command<
    "agent_remove_permission_rule",
    { projectPath: string | null; rule: string }
  >;
  /** Writer's own saved "Always allow" rules for shell commands, of this vault's projects. */
  agent_shell_rules: Command<"agent_shell_rules", Record<string, never>>;
  agent_remove_shell_rule: Command<"agent_remove_shell_rule", { project: string; rule: string }>;
  agent_list_projects: Command<"agent_list_projects", { includeArchived?: Opt<boolean> }>;
  agent_read_project: Command<"agent_read_project", { path: string }>;
  agent_create_project: Command<
    "agent_create_project",
    {
      /** Folder name; created under `parent` (default: `Projects`). */
      name: string;
      parent?: Opt<string>;
      description: string;
      inclusions: string[];
      /** Seeds `AGENTS.md`. Empty means the short template. */
      instructions: string;
    }
  >;
  agent_make_project: Command<
    "agent_make_project",
    {
      path: string;
      createAgentsMd: boolean;
      instructions?: Opt<string>;
      description?: Opt<string>;
      inclusions?: Opt<string[]>;
    }
  >;
  agent_update_project: Command<"agent_update_project", { path: string; update: ProjectUpdate }>;
  agent_archive_project: Command<"agent_archive_project", { path: string; archived: boolean }>;
  agent_archive_destination: Command<"agent_archive_destination", { path: string }>;
  agent_inspect_folder: Command<"agent_inspect_folder", { path: string }>;
  agent_project_manifest: Command<"agent_project_manifest", { path: string }>;
}

/** `agentCommand("agent_start", { ... })` -> `invoke("plugin:agent|agent_start", ...)`. */
export const agentCommand = featureInvoke<AgentCommands>(manifest.id, manifest.rust.commands);

export type AgentArgs<K extends keyof AgentCommands> = AgentCommands[K]["args"];
export type AgentResult<K extends keyof AgentCommands> = AgentCommands[K]["result"];

/** The call a client module makes with a command name chosen by type (`featureInvoke`'s own
 *  signature cannot take a generic key). */
export const callAgent = <K extends keyof AgentCommands>(
  command: K,
  args: AgentArgs<K>,
): Promise<AgentResult<K>> =>
  (agentCommand as (c: K, a: AgentArgs<K>) => Promise<AgentResult<K>>)(command, args);

/** The one event: every chat event of a window, in order (`seq` per chat). */
export const agentEvents = featureEvents<{ event: AgentEventEnvelope }>(manifest.id);
