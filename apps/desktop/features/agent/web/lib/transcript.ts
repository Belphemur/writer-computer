/**
 * The transcript model the agent pane renders (spec section 3.3). Plain data only: the reducer
 * (`reduce.ts`) folds `AgentEvent`s into it, components read it, nothing here has behaviour.
 */
import type { RemoteChatTakes } from "@/lib/features/remote-chats";
import type { FolderRow } from "@/lib/secret-copy";
import type { SessionChangesState } from "./session-changes";
import type {
  AgentErrorKind,
  AgentSessionState,
  CardWaitRow,
  ChatAllowance,
  ChatId,
  ContextRef,
  McpServerStatus,
  MessageId,
  PermissionRequestId,
  PermissionSuggestion,
  Question,
  QuestionAnswer,
  QuestionResolution,
  RetryCause,
  SubagentRunStatus,
  ToolCallId,
  TurnChangesSummary,
  TurnFinishReason,
  WriterShellCall,
} from "./events";

/** `waiting`: the CLI asked for permission and the card is pending. `interrupted`: the turn
 *  was stopped (or the connection lost) before the tool finished. */
export type ToolStatus = "running" | "waiting" | "ok" | "error" | "rejected" | "interrupted";

/** What happened to the tool's permission request, if it had one. */
export type ToolPermission = "pending" | "allowed" | "denied" | "cancelled";

export type TextBlock = {
  kind: "text";
  /** `text:<messageId>:<blockIndex>` */
  id: string;
  messageId: MessageId;
  blockIndex: number;
  text: string;
  /** True once the final `text` event arrived (or the turn ended); the block stops streaming. */
  final: boolean;
  /** The sub-agent run (its `Agent`/`Task` call) that wrote it; absent: the main agent. */
  parentToolCallId?: ToolCallId | null;
};

export type ThinkingBlock = {
  kind: "thinking";
  /** `thinking:<messageId>:<blockIndex>` */
  id: string;
  messageId: MessageId;
  blockIndex: number;
  /** UI clock (ms): "Thought for Ns" is `endedAt - startedAt`, the CLI sends no duration. */
  startedAt: number;
  endedAt: number | null;
  text: string;
  estimatedTokens: number | null;
  /** The sub-agent run that thought it; absent: the main agent. */
  parentToolCallId?: ToolCallId | null;
};

/** The question card of a tool call (`question-request`): pending until the user answers or skips,
 *  then what happened. A restored chat keeps only the answers (`questions` empty). */
export type QuestionState = {
  /** The open request; null in a restored chat. */
  requestId: string | null;
  questions: Question[];
  status: "pending" | QuestionResolution;
  answers: QuestionAnswer[];
  /** The sub-agent role asking; absent: the main agent. */
  by?: string | null;
};

export type ToolBlock = {
  kind: "tool";
  /** The tool call id. */
  id: ToolCallId;
  messageId: MessageId;
  tool: string;
  /** Named like a tool of Writer's server but not one Writer listed to the chat's process: another
   *  server's (ADR 2026-12-15). Shown as any MCP tool, never as Writer's. */
  foreign?: true;
  parentToolCallId: ToolCallId | null;
  /** Streaming input JSON text (display only); empty once `input` is known. */
  inputText: string;
  /** The parsed input, once `tool-call-input` arrived. */
  input: unknown;
  hasInput: boolean;
  /** The Writer command of a shell call that is a bare `writer <command> ...` (the backend read it
   *  from the command text, `agent/shell_writer.rs`): the row renders it as that command. */
  writerCommand?: WriterShellCall;
  status: ToolStatus;
  output: string | null;
  truncated: boolean;
  permission: ToolPermission | null;
  /** The secrets this run used under an "allowed for this chat" (`secret-run-covered`): the compact
   *  row under the call, names only. */
  secretsUsed?: string[];
  /** The card this call waits on while it blocks (`card-waiting`): the app's pending card by its id,
   *  and the command of Writer's server the call is, as the app named it (a shell call the pane
   *  could not read has none of its own). The result's own marker names the same id, so one card. */
  waitingCard?: { key: string; command: string };
  /** Set when the call is a question to the user: it renders as a question card, not a tool row. */
  question?: QuestionState;
};

/** One card a running call waits on, as the app named it (`card-waiting`): carried whole so a
 *  wait that arrives before its call's row can still be put on that row when the row shows. The
 *  shape a resync reports, less the id it is kept under. */
export type CardWait = Omit<CardWaitRow, "cardId">;

/** A message the user sent into the running turn, at the point of the timeline where it landed: a
 *  steer (Cmd+Enter, it cut the step, shown with the "Steer" mark), or a plain line the CLI injected
 *  after a tool result (`injected`, no mark, nothing interrupted). */
export type SteerBlock = {
  kind: "steer";
  /** `steer:<messageId>` */
  id: string;
  message: UserMessage;
  /** A queued line the CLI took at a tool boundary (`message-received`), not a steer. */
  injected?: boolean;
  /** The CLI never acknowledged it (`steer-undelivered`): shown with a Retry button. */
  undelivered?: boolean;
};

export type Block = TextBlock | ThinkingBlock | ToolBlock | SteerBlock;

/** What the backend said about one sub-agent run (keyed by its launch call id in
 *  `Turn.subagents`): who it is and the model it runs (`subagent-started`, resolved in Rust), how
 *  how it is going (`subagent-status`, decided in Rust: the only end of a background run), and the UI
 *  clock for its elapsed time. */
export type SubagentMeta = {
  /** The registry role id (`explorer`); null for a sub-agent type Writer does not define. */
  role: string | null;
  /** The sub-agent type as the call named it. */
  name: string;
  /** The tier's model as launched (`subagent-started`); null for a type Writer does not define. */
  model: string | null;
  /** The model the run really ran on (`subagent-model`, from its own messages), the latest one;
   *  shown in place of `model` when known. */
  ranOn?: string;
  status: SubagentRunStatus | null;
  startedAt: number | null;
  endedAt: number | null;
  /** The latest run's final report (`subagent-status`), kept in the chat note. */
  summary?: string;
  /** Each time the run was resumed (`SendMessage`), in order, with what the run before it left.
   *  `startedAt`, `endedAt` and `summary` above are always the latest run's. */
  resumes?: SubagentResume[];
};

/** One restart of a sub-agent run: where in its blocks it began again, and the run that ended
 *  there (its report stays readable at the divider, its time adds to the card's). */
export type SubagentResume = {
  /** Index in the run's own blocks (`splitRuns(...).children`) of the first block of the new run;
   *  a restored note counts only the tool calls it kept. */
  at: number;
  /** The earlier run's report; absent when it left none. */
  report?: string;
  /** The earlier run's time in milliseconds; null when it was never timed (a restored chat). */
  ms: number | null;
};

export type TurnStatus = "running" | TurnFinishReason;

export type UserMessage = {
  messageId: MessageId;
  text: string;
  context: ContextRef[];
  /** The `> context:` line of a reopened chat (the note keeps paths, not refs). */
  contextLabel?: string;
  /** Unix milliseconds. */
  ts: number;
  /** A reopened chat's message the backend never took: its card says "not sent". */
  unsent?: true;
};

export type TurnUsage = {
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  costUsd: number | null;
};

export type Turn = {
  id: string;
  /** Null for work the agent started on its own (replayed or resumed sessions). */
  user: UserMessage | null;
  blocks: Block[];
  status: TurnStatus;
  startedAt: number;
  finishedAt: number | null;
  /** From `turn-finished`; null while running. */
  durationMs: number | null;
  /** Authoritative `usage{scope:"turn"}`. */
  usage: TurnUsage | null;
  /** Output tokens summed from `usage{scope:"message"}` while the turn runs. */
  liveOutputTokens: number;
  /** API requests of the turn (`turn-finished.numTurns`); absent while running or unknown. */
  numTurns?: number | null;
  errors: string[];
  /** What the agent changed in the vault this turn (`turn-changes`, or the chat note). */
  changes?: TurnChangesSummary;
  /** The sub-agent runs of the turn by launch call id. */
  subagents?: Record<ToolCallId, SubagentMeta>;
  /** The sub-agent run that made each message (`subagent-message`); absent: the main agent's. */
  messageParents?: Record<MessageId, ToolCallId>;
};

export type PermissionView = {
  requestId: PermissionRequestId;
  toolCallId: ToolCallId | null;
  tool: string;
  displayName: string | null;
  input: unknown;
  description: string | null;
  decisionReason: string | null;
  suggestions: PermissionSuggestion[];
  /** The sub-agent role asking (`worker`); absent: the main agent. */
  by?: string | null;
  /** Named like a tool of Writer's server but not one Writer listed to the chat's process: another
   *  server's (ADR 2026-12-15). Shown as any MCP tool, never as Writer's. */
  foreign?: true;
};

/** One row of a request for secrets: a name, the agent's own reason and hint, never a value. */
export type SecretRowView = {
  name: string;
  reason: string;
  hint?: string | null;
  /** A secret of this name is stored: the row offers to grant or replace it. */
  exists: boolean;
  /** The agent asks to replace the value of a secret it is already granted in this project: the
   *  row offers Replace… only (no Grant), and the answer says "updated". */
  update: boolean;
  /** Stored (or granted) while the card is open: shown as stored. */
  stored: boolean;
};

/** A request for secrets that waits for the user (`secret-request`): one card, one row each.
 *  Transient: never saved to the chat note. */
export type SecretRequestView = {
  requestId: string;
  secrets: SecretRowView[];
};

/** Writer's own approval of an online run that uses stored secrets (`secret-run-request`): the
 *  names and the run, never a value. Transient: never saved to the chat note. */
export type SecretRunView = {
  requestId: string;
  secrets: string[];
  /** The folders of the home folder the run reads (ADR 2026-12-04): the real folder, the name it
   *  was asked for when that was a link, and the mode; one row each on the card. */
  folders: FolderRow[];
  /** The run has the network; false: a run of folders alone. */
  online: boolean;
  /** The call as the app observed it (`code`, `dependencies`, `files`, `timeout`, `secrets`): what
   *  the card shows, as the permission card shows a tool input. */
  input: unknown;
  /** The call came by the agent's shell: no "Always allow" (a standing approval never covers it). */
  viaShell: boolean;
};

export type ChatError = {
  kind: AgentErrorKind;
  message: string;
  retryable: boolean;
  /** The error of answering an open card (the answer could not be saved): the id of that request.
   *  Never retried, as a retry sends the turn's message again; gone when that request resolves or
   *  the turn ends. */
  answering?: string;
  /** Unix milliseconds. */
  at: number;
};

export type SessionInfo = {
  sessionId: string;
  model: string | null;
  cwd: string;
  permissionMode: string | null;
  tools: string[];
  slashCommands: string[];
  skills: string[];
  /** The MCP servers of the latest `init`; `null` after a reload until the next message's init
   *  (the CLI reports them only then). */
  mcpServers: McpServerStatus[] | null;
  cliVersion: string | null;
};

/** What the model was given on the latest API call, plus what it answered. `turnIndex` is
 *  `turns.length` when it was recorded, so a turn's summed result cannot overwrite the more
 *  accurate per-call numbers already seen in that turn. */
export type ContextUsage = {
  inputTokens: number;
  cacheReadTokens: number;
  cacheCreationTokens: number;
  outputTokens: number;
  turnIndex: number;
};

/** What the retry line shows (`retrying` event, with its time made absolute). */
export type RetryStatus = {
  attempt: number;
  maxAttempts: number | null;
  at: number | null;
  cause: RetryCause;
};

export type Chat = {
  chatId: ChatId;
  /** Tab title; set from the first user message unless renamed. */
  title: string;
  projectPath: string | null;
  /** The agent backend this chat talks to (`backends.ts`); a chat keeps it for good. */
  backendId: string;
  state: AgentSessionState;
  /** A saved chat whose note is still being read (`openSavedChat`): its tab and title show at
   *  once, the transcript says "Loading…", nothing can be sent. Never saved. */
  opening?: boolean;
  turns: Turn[];
  session: SessionInfo | null;
  /** Permission requests waiting for an answer, oldest first. */
  pendingPermissions: PermissionView[];
  /** The one open request for a secret, shown in the pinned stack; null or absent: none. */
  secretRequest?: SecretRequestView | null;
  /** The one open approval of an online run's secrets; null or absent: none. */
  secretRun?: SecretRunView | null;
  /** The "allowed for this chat" lines (`chat-secret-allowances`): the latest event is the state.
   *  In memory in the session, so never saved to the chat note. */
  secretAllowances?: ChatAllowance[];
  /** The runs of the chat in flight (`runs-in-flight`): a late run goes on after the turn, and
   *  Stop stops it. Session state, never saved to the chat note. */
  runsInFlight?: number;
  /** The cards a running call waits on (`card-waiting`), by id, with the command and call the app
   *  named: what a wait whose row had not arrived yet still needs to find its row by. */
  cardWaits?: Readonly<Record<string, CardWait>>;
  error: ChatError | null;
  /** Shown as a banner row ("Connection lost, resuming"). */
  banner: string | null;
  /** The result line of a Writer slash command (`writer-commands.ts`): local to this window, never
   *  saved to the chat note; the next user turn clears it. */
  localNotice: string | null;
  /** The backend is retrying a request (a countdown line, no error card): transient, never saved
   *  to the chat note, cleared by the next event of the turn. `at` is when the next try is due. */
  retry: RetryStatus | null;
  rateLimit: { status: string; resetsAt: number | null } | null;
  /** Context window of the model from the last `usage{scope:"turn"}`. */
  contextWindow: number | null;
  /** The model the CLI says did the last turn (`usage{scope:"turn"}.model`); null before one. */
  reportedModel: string | null;
  /** The latest API call's usage (the context as of now); null on a new chat. See `context-usage.ts`. */
  contextUsage: ContextUsage | null;
  /** Sum of the `costUsd` of every finished turn of this chat (a lower bound: null costs add 0). */
  totalCostUsd: number;
  /** Last `seq` applied from the backend; 0 before the first event. */
  lastSeq: number;
  /** The CLI session to `--resume` on the next start (a reopened chat); null for a new one. */
  resumeSessionId: string | null;
  /** The last save failed: the message, shown under the composer. */
  saveError: string | null;
  /** Another device took ownership of the note: this tap must neither save nor run the chat
   *  (spec 3.1/3.2). In memory only; a successful save or opening the note clears it. */
  ownershipRefused?: boolean;
  /** The chat's note no longer exists on disk (deleted elsewhere or lost in a sync): saving is
   *  stopped and the pane offers "Save as new note" instead of reporting an ownership handoff
   *  (spec 3.1). In memory only; a successful save clears it. */
  noteMissing?: boolean;
  /** The notes this chat changed (the tray row and the Session changes tab). Read through
   *  `selectSessionChanges`. */
  sessionChanges?: SessionChangesState;
  /** The remote owner of a chat followed live (`SPECs/server-mode-spec.md` §3.4, §3.6). */
  remoteInfo?: RemoteChatInfo;
  /** "Taking over…" / "Cancelling…" / "Moving to server…" while a handoff is in flight (one
   *  pending label). */
  remotePending?: "taking-over" | "cancelling-take-over" | "moving-to-server";
  /** A short failure of the last remote operation. */
  remoteError?: string | null;
  /** Live follow is connected (the live dot). */
  remoteFollowing?: boolean;
  /** What the owner of a followed chat takes from here; absent: no message. */
  remoteTakes?: RemoteChatTakes;
};

/** The ownership chip facts of a chat owned by another device. */
export type RemoteChatInfo = {
  ownerDeviceId: string;
  ownerName?: string;
  hostName?: string;
  state: "remote-online" | "remote-offline";
};
