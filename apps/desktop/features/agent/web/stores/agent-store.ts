import chatErrors from "@shared/agent-chat-errors.json";
import { reportedMatches } from "@features/agent/web/lib/model-label";
import { RELOAD_NOT_STARTED_TEXT, reloadNoticeFor } from "@features/agent/web/lib/session-reload";
import { parseWriterCommand } from "@features/agent/web/lib/writer-commands";
import { create } from "zustand";
import { getPreference, setPreference } from "@/lib/preferences";
import { useCardAnswers } from "@features/agent/web/stores/card-answers-store";
import { projectAgentOf, useProjectsStore } from "@features/agent/web/stores/projects-store";
import {
  createEventPump,
  createTauriAgentClient,
  type AgentClient,
  type EventPump,
  type Unsubscribe,
} from "@features/agent/web/lib/client";
import { backendOrDefault, detectBackend, listBackends } from "@features/agent/web/lib/backends";
import {
  detectUsableBackends,
  resolveNewChatBackend,
  useBackendUsability,
} from "@features/agent/web/stores/backend-usability";
import { agentBackendContributions } from "@/lib/features/agent-backends";
import { resolveStartModel } from "@features/agent/web/lib/live-models";
import { agentSettingsFrom, type ChatModelChoice } from "@features/agent/web/lib/agent-settings";
import type {
  AgentBinaryInfo,
  AgentSettings,
  AgentEvent,
  MessageId,
  AgentErrorKind,
  AgentPermissionMode,
  ChatId,
  ChatSummary,
  ContextRef,
  DiskSkill,
  PermissionPersist,
  QuestionAnswer,
  SecretAnswer,
  SecretRunAnswer,
  SelectionRef,
} from "@features/agent/web/lib/events";
import {
  appendSteer,
  appendUserTurn,
  canSteer,
  createChat,
  failSend,
  canStop,
  isBusy,
  isRequestOpen,
  isComposerDisabled,
  takesNoMessage,
  takesRemoteMessage,
  markCancelling,
  NOT_SENT,
  reduceEvents,
  reopenStopped,
  markTaken,
  takeBackMessage,
  undeliveredSteer,
  withCardWaits,
} from "@features/agent/web/lib/reduce";
import type { Chat } from "@features/agent/web/lib/transcript";
import {
  applySessionStarted,
  buildNote,
  dropLastExchange,
  eventErrorTexts,
  isSessionMissing,
  newNoteState,
  noteStateFromDoc,
  recordEvents,
  recordSend,
  isUnsent,
  adoptDelivery,
  markDelivered,
  markUndelivered,
  holdsMessage,
  writtenIn,
  savedMessages,
  unrecordSend,
  recordSteer,
  type NoteState,
} from "@features/agent/web/lib/chat-persist";
import {
  applyTitleSummary,
  shouldAutoTitle,
  type RegenerateOutcome,
} from "@features/agent/web/lib/auto-title";
import { buildPrompt, contextRefKey, relativeToCwd } from "@features/agent/web/lib/context-text";
import {
  fitsBehind,
  heldChip,
  messagesOf,
  nextLine,
  withMore,
  writtenChip,
  type PendingText,
  type QueuedMessage,
} from "@features/agent/web/lib/queued-message";
import { isQuoteRef, quoteRefs, stripQuotes } from "@features/agent/web/lib/inline-quote";
import { mentionsActiveNote } from "@features/agent/web/lib/mentions";
import { openTabsBlock, openTabsFrom, type OpenTab } from "@features/agent/web/lib/open-tabs";
import { propertyTypeInfo } from "@/stores/property-types-store";
import { reconcileRefs } from "@features/agent/web/lib/draft-refs";
import { createRefIo, prepareRefs, type RefIo } from "@features/agent/web/lib/ref-resolve";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import {
  onChatMovedToServer,
  onChatReturned,
  type RemoteChatMessage,
} from "@/lib/features/remote-chats";
import { isChatFileRef } from "@features/agent/web/lib/chat-files";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import type { BranchSummary } from "@features/agent/web/lib/events";
import {
  useBranchLoadStore,
  type BranchRequest,
} from "@features/agent/web/stores/branch-load-store";
import { parseChatNote, type ChatNoteDoc } from "@features/agent/web/lib/chat-note";
import { beginOpenTrace, markOpen, traceIpc } from "@features/agent/web/lib/open-trace";
import { hideSessionChanges } from "@features/agent/web/lib/session-changes";
import { createChatSaver, type ChatSaver } from "@features/agent/web/lib/chat-saver";
import {
  createUnsavedTexts,
  type SentDraft,
  type UnsavedText,
} from "@features/agent/web/lib/unsaved-text";
import { flushSave } from "@/lib/save";
import { registerBeforeWindowClose } from "@/lib/features/before-window-close";
import { ownerOf } from "@/lib/features/id";
import {
  MAX_SELECTION_RANGES,
  getActiveSelectionCount,
  getActiveSelections,
} from "@/hooks/editor-api";
import { selectionRefOf, showSelectionLimitNotice } from "@features/agent/web/lib/selection";
import {
  chatHistoryClient,
  type ChatHistoryClient,
} from "@features/agent/web/lib/chat-history-client";
import {
  followChatNoteRename,
  reloadChatNoteIfOpen,
} from "@features/agent/web/lib/chat-editor-sync";
import { keyedQueue } from "@/lib/keyed-queue";
import { logger } from "@/lib/logger";
import { relativeInVault } from "@/lib/paths";
import { secretErrorText } from "@/lib/secrets-client";
import { loadAgentChats, saveAgentChats, type AgentChatsSession } from "@/lib/session";
import { useEditorStore } from "@/stores/editor-store";
import { useSettingsStore } from "@/stores/settings-store";
import type { DetectedProgram } from "@/lib/features/agent-backends";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { usePaneStore } from "@features/agent/web/stores/pane-store";
import { selectRemoteWaits, useRemoteCards } from "@features/agent/web/stores/remote-cards";
import type { FeatureContext } from "@/lib/features/types";
import {
  attachAgentStoreForTests,
  registerAgentStore,
  registerChatNoteSync,
} from "@features/agent/web/lib/store-lifecycle";

/** Skills on disk per project (`""` = the vault root): what the `/` menu lists before and next to the CLI's own list. */
export type SkillsEntry = {
  status: "loading" | "ready" | "error";
  items: DiskSkill[];
  error: string | null;
};
/** The disk list is per project and per backend: the backend names the bundled skills. */
export const skillsKey = (projectPath: string | null, backendId: string) =>
  `${backendId}\u0000${projectPath ?? ""}`;

export type AgentView = "chat" | "history" | "projects" | "project";
export type AgentBackend = "tauri" | "mock";

/** What the user typed and attached but has not sent; kept per chat so tab switches lose nothing. */
export type Draft = {
  text: string;
  /** Explicit `@` mentions shown as chips; a pinned selection rides here too. */
  mentions: ContextRef[];
  /** False once the user removed the active-note chip for this chat. */
  activeNote: boolean;
  /** Keys (`contextRefKey`) of the live-selection chips the user removed for the next message.
   *  Not sticky: send consumes them and the next send re-attaches while a selection exists. */
  removedSelections?: string[];
  /** Refs whose last token left the text (`draft-refs.ts`); undo or a paste brings them back. */
  parked?: ContextRef[];
};

export type { QueuedMessage };

/** A message written to the CLI that it has not echoed yet: what the receipt turns into a card. */
export type WrittenLine = PendingText & { chatId: ChatId };

/** The draft a chat starts with: also what the attach paths build from when none exists yet. */
export const EMPTY_DRAFT: Draft = { text: "", mentions: [], activeNote: true };

interface AgentState {
  chats: Record<ChatId, Chat>;
  /** Tab order. */
  order: ChatId[];
  activeChatId: ChatId | null;
  drafts: Record<ChatId, Draft>;
  queued: Record<ChatId, QueuedMessage>;
  /** Every message written to the CLI and not echoed yet, by message id: the chip shows the
   *  latest, but one the CLI took while it was being merged still needs its text for its card. */
  written: Record<string, WrittenLine>;
  /** Per-chat permission mode chosen in the composer; the setting is the default. */
  modes: Record<ChatId, AgentPermissionMode>;
  /** Per-chat model (and effort) chosen in the composer; null model is "Agent default". Absent:
   *  the `agent.model` / `agent.effort` settings. Also restored from a saved chat's note. */
  chatModels: Record<ChatId, ChatModelChoice>;
  /** Chats whose model or effort was changed in a running session and not yet confirmed by the
   *  CLI (a `session-started` or turn `usage` naming the model, or `model-refused`). The chip
   *  shows the selected choice with a pending hint until then. */
  modelPending: Record<ChatId, true>;
  /** What each chat's note holds (see `chat-persist.ts`); saved after a send and a turn end. */
  notes: Record<ChatId, NoteState>;
  /** Chats being handed to a server now, their tab open or not (`remote-chat.ts`). */
  movingToServer: Record<ChatId, true>;
  /** Chats that started with `--resume`: a "session not found" answer triggers the replay path. */
  resuming: Record<ChatId, boolean>;
  skills: Record<string, SkillsEntry>;
  /** The CLI's last reported lists in this window (it reports only after a first message). */
  cliCatalog: { slashCommands: string[]; skills: string[] } | null;
  /** Why the last attempt to open a saved chat failed. */
  historyError: string | null;
  /** The PARENT being summarized for a branch (one at a time: the summary takes seconds); the new
   *  chat's own wait is in `branch-load-store.ts`. */
  branching: { chatId: ChatId } | null;
  view: AgentView;
  backend: AgentBackend;
  /** What program detection said, per backend id (the not-found card reads it). */
  binaries: Record<string, DetectedProgram | AgentBinaryInfo | null>;
  /** Project (vault-relative folder) new chats start in; Lane 3 sets it from the switcher. */
  currentProjectPath: string | null;
  /** Bumped to ask the composer to take focus. */
  focusComposerTick: number;
  /** Lane 3 renders the dialog from this; lane 2 only opens and closes it. */
  newProjectDialog: { open: boolean; folder: string | null };

  /** Shows the pane on a chat tab (makes one when there is none). The pane's visibility and width
   *  are in `pane-store.ts`. */
  openPane: () => void;
  closePane: () => void;
  togglePane: () => void;
  /** Brings back the chats that were open in this vault (`agent.restore-chats`): transcripts from
   *  their notes, no CLI process; the session resumes on the next send. Once per vault. */
  restoreChats: (root: string) => Promise<void>;
  /** Opens a saved chat in a tab: transcript from its note, resumes its CLI session on send. */
  openSavedChat: (chatId: ChatId) => Promise<void>;
  /** Branches a chat (ADR 2026-12-01): opens the new chat AT ONCE and asks the parent's own agent
   *  for a summary of it (up to `upTo`, a message id; the whole chat by default); the summary
   *  lands in the new chat's draft, drawn as its first card. `backendId` is the agent the new
   *  chat runs on (a locked chip's "branch and switch"); the parent's by default. Resolves to the
   *  new chat when the summary landed or failed (the card says which and offers Retry). */
  branchChat: (
    chatId: ChatId,
    opts?: { upTo?: string | null; backendId?: string; parentBackend?: string | null },
  ) => Promise<ChatId | null>;
  /** The card's Cancel: the agent's call cannot be stopped, so its late result is discarded and
   *  the replay of the parent stands in. */
  cancelBranch: (childId: ChatId) => Promise<void>;
  /** The card's Retry after a failure: the same request again. */
  retryBranch: (childId: ChatId) => Promise<void>;
  /** The failed card's x: forgets the wait; the chat stays branched, with no summary. */
  dropBranch: (childId: ChatId) => void;
  /** Reads the skills on disk for a project (cached entry stays visible while it refreshes). */
  loadSkills: (projectPath: string | null, backendId: string) => Promise<void>;
  /** Switches the active chat's model (and effort): live when a session runs (`set_model`), else
   *  at the next start. `effort` undefined keeps the current one. */
  setChatModel: (model: string | null, effort?: ChatModelChoice["effort"]) => Promise<void>;
  /** Reloads the active chat's session (header action, palette, `/reload`). */
  reloadSession: () => Promise<void>;
  setView: (view: AgentView) => void;
  setBackend: (backend: AgentBackend) => void;
  /** `backendId`: start on that backend (the user's pick, kept over a later re-resolution). */
  newChat: (projectPath?: string | null, backendId?: string) => ChatId;
  /** Moves a chat nothing was sent in to another project (null = the vault root), keeping its
   *  draft: the one write of an unstarted chat's project. `false`: the chat has started or is
   *  not there, nothing changed. */
  retargetUnstartedChat: (chatId: ChatId, path: string | null) => boolean;
  closeChat: (chatId: ChatId) => void;
  /** Drop the tab of a chat the user just deleted (its note is gone; nothing is saved). */
  discardDeletedChat: (chatId: ChatId) => void;
  /** Recreate a vanished note from the open transcript, unowned so the first save claims it. */
  saveMissingChatAsNewNote: (chatId: ChatId) => void;
  selectChat: (chatId: ChatId) => void;
  cycleChat: (delta: 1 | -1) => void;
  setDraft: (chatId: ChatId, patch: Partial<Draft>) => void;
  /** Adds image refs to the draft (read at call time, so a save that finished after more typing
   *  never overwrites it); an image already attached is not added twice. */
  addDraftImages: (chatId: ChatId, refs: readonly ContextRef[]) => void;
  /** Enter: sends; while a turn runs the message is written to the CLI at once (it lands after
   *  the next tool call, or runs after the turn) and shows as the "Queued" chip, several of them
   *  merged into one message. `steer` (Cmd+Enter) cuts the current step instead (a normal send
   *  when idle). */
  sendMessage: (text: string, opts?: { steer?: boolean }) => Promise<void>;
  /** Cmd+Enter and the chip's "Send now": the text in the composer is steered; with none, the
   *  queued messages are (one merged message, the chip clears). */
  sendNow: (text: string) => Promise<void>;
  /** The chip's x and Esc: drops the message, and takes it back out of the CLI when it was
   *  written there (nothing happens when the CLI has already taken it). */
  removeQueued: (chatId: ChatId) => Promise<void>;
  /** The x of the changed-notes row: hidden until the list changes again. */
  hideSessionChanges: (chatId: ChatId) => void;
  stop: () => Promise<void>;
  decidePermission: (
    requestId: string,
    decision: "allow" | "deny",
    persist?: PermissionPersist,
    message?: string,
    rules?: string[],
  ) => Promise<void>;
  /** Answers the open question card; `answers` null skips it. */
  answerQuestion: (requestId: string, answers: QuestionAnswer[] | null) => Promise<void>;
  /** Answers the open secret request card without a value (Grant, Not now, Don't ask again).
   *  Resolves to an error message (the card shows it and stays open), null when it is answered. */
  answerSecret: (requestId: string, answer: SecretAnswer, name?: string) => Promise<string | null>;
  /** Opens the secret-entry window for the open request card: the value is typed there, in a
   *  window of its own, and this store never holds one. An error message or null. */
  openSecretEntry: (requestId: string, name: string) => Promise<string | null>;
  /** "Save as secret" on a token found in the composer: the one time a value passes through here,
   *  on its way into the entry window; it is not kept. An error message or null. */
  openSecretEntryWithValue: (
    projectPath: string | null,
    suggestedName: string | null,
    value: string,
  ) => Promise<string | null>;
  /** The user's answer to the approval of an online run's secrets; an error text or null. */
  answerSecretRun: (
    requestId: string,
    answer: SecretRunAnswer,
    readOnly?: string[],
  ) => Promise<string | null>;
  /** The user's Stop on an "allowed for this chat" line; an error text or null. */
  revokeChatAllow: (allowId: string) => Promise<string | null>;
  setPermissionMode: (mode: AgentPermissionMode) => Promise<void>;
  /** Sends a message of the open chat again, in place of the card that shows it: the last one, or
   *  the "not delivered" steer with this id. What is typed in the composer stays there. */
  retry: (steerId?: MessageId) => Promise<void>;
  /** Detects a backend's program (the chat's not-found card reads it); resolves to what it found,
   *  null when the check failed. */
  detectBinary: (
    backendId: string,
    override?: string | null,
  ) => Promise<DetectedProgram | AgentBinaryInfo | null>;
  /** The backend of an untouched chat (the new-chat picker); its model choice is forgotten. */
  setChatBackend: (chatId: ChatId, backendId: string) => void;
  openNewProjectDialog: (opts?: { folder?: string | null }) => void;
  closeNewProjectDialog: () => void;
  /** Applies a batch from the event pump (also the test seam). */
  ingest: (chatId: ChatId, events: AgentEvent[], lastSeq: number) => void;
}

// ---------------------------------------------------------------------------------------------
// Runtime: the one client + pump, created lazily so opening the pane costs nothing

type Runtime = { client: AgentClient; pump: EventPump; unsubscribe: Unsubscribe };
let runtime: Runtime | null = null;
let runtimeStarting: Promise<Runtime> | null = null;
let testClient: { client: AgentClient; schedule?: (flush: () => void) => void } | null = null;

async function makeClient(backend: AgentBackend): Promise<AgentClient> {
  if (testClient) return testClient.client;
  if (backend === "mock") {
    const { createMockAgentClient, loadGoldens } =
      await import("@features/agent/web/lib/mock-client");
    return createMockAgentClient({ goldens: await loadGoldens(), delayMs: 45 });
  }
  return createTauriAgentClient();
}

async function ensureRuntime(): Promise<Runtime> {
  if (runtime) return runtime;
  runtimeStarting ??= (async () => {
    const client = await makeClient(useAgentStore.getState().backend);
    const pump = createEventPump({
      snapshot: (a) => client.snapshot(a),
      schedule: testClient?.schedule,
      onBatch: (id, events, last) => useAgentStore.getState().ingest(id, events, last),
      onResync: (id, state, allowances, cardWaits, runsInFlight) =>
        useAgentStore.setState((s) => {
          const chat = s.chats[id];
          if (!chat) return s;
          const sameState = chat.state === state || chat.state === "starting";
          const sameAllowances =
            JSON.stringify(chat.secretAllowances ?? []) === JSON.stringify(allowances);
          // the waits are session state too: what the app reports now replaces what events said
          const folded = withCardWaits(chat, cardWaits);
          const sameWaits =
            JSON.stringify(Object.keys(chat.cardWaits ?? {}).sort()) ===
            JSON.stringify(Object.keys(folded.cardWaits ?? {}).sort());
          const sameRuns = (chat.runsInFlight ?? 0) === runsInFlight;
          if (sameState && sameAllowances && sameWaits && sameRuns) return s;
          return {
            chats: {
              ...s.chats,
              [id]: {
                ...folded,
                state: sameState ? chat.state : state,
                secretAllowances: allowances,
                runsInFlight,
              },
            },
          };
        }),
    });
    const unsubscribe = await client.subscribe((e) => pump.push(e));
    runtime = { client, pump, unsubscribe };
    return runtime;
  })().finally(() => {
    runtimeStarting = null;
  });
  return runtimeStarting;
}

/** A command on the active chat's behalf that answers an error text or null (the card shows it and
 *  stays open): "No chat is open." with no active chat, the classified error when it fails. */
async function onActiveChat(
  f: (client: AgentClient, chatId: ChatId) => Promise<unknown>,
): Promise<string | null> {
  const chatId = useAgentStore.getState().activeChatId;
  if (!chatId) return "No chat is open.";
  try {
    const { client } = await ensureRuntime();
    await f(client, chatId);
    return null;
  } catch (e) {
    const message = classifyStartError(e).message;
    if (isOwnershipRefusal(message)) applyOwnershipRefusal(chatId);
    return secretErrorText(message);
  }
}

/** The one client, for the stores that call agent commands outside this one (turn changes). */
export async function getAgentClient(): Promise<AgentClient> {
  return (await ensureRuntime()).client;
}

function teardownRuntime() {
  runtime?.unsubscribe();
  runtime = null;
}

/** Test seam: route the store through `client` and flush batches with `schedule` (default: now). */
export function configureAgentRuntimeForTests(
  client: AgentClient | null,
  schedule: (flush: () => void) => void = (f) => f(),
) {
  attachAgentStoreForTests();
  teardownRuntime();
  testClient = client ? { client, schedule } : null;
}

// ---------------------------------------------------------------------------------------------
// Helpers

const newId = () => crypto.randomUUID();

/** Maps what a failed start/send throws (an `AppError` or a string) to an error kind. */
export function classifyStartError(e: unknown): { kind: AgentErrorKind; message: string } {
  const raw =
    typeof e === "string"
      ? e
      : e && typeof e === "object" && "message" in e
        ? String((e as { message: unknown }).message)
        : String(e);
  const kindField =
    e && typeof e === "object" && "kind" in e ? String((e as { kind: unknown }).kind) : "";
  const lower = `${kindField} ${raw}`.toLowerCase();
  if (/binary.?not.?found|not installed|could not find .*claude/.test(lower))
    return { kind: "binary-not-found", message: raw };
  if (/denied|consent|declined/.test(lower)) return { kind: "spawn-denied", message: raw };
  if (/command .* not found|unknown command/.test(lower))
    return { kind: "unknown", message: "The agent backend is not available in this build." };
  return { kind: "spawn-failed", message: raw };
}

let refIoOverride: RefIo | null = null;
/** Test seam: the I/O behind send-time reference resolution (default: the real index). */
export function configureRefIoForTests(io: RefIo | null) {
  refIoOverride = io;
}

/** Follows renames of picked notes and resolves hand-typed exact paths; on any failure the refs
 *  stay as they were (the message must still go out). */
async function resolveRefs(text: string, refs: ContextRef[]): Promise<ContextRef[]> {
  try {
    const root = useWorkspaceStore.getState().root;
    const io = refIoOverride ?? (root ? createRefIo(root) : null);
    return io ? await prepareRefs(text, refs, io) : refs;
  } catch (e) {
    logger.log("debug", "agent", `could not resolve references: ${String(e)}`);
    return refs;
  }
}

/** Skill names this chat can use: its session's, the window's last CLI lists, the disk scan. */
function knownSkillNames(s: AgentState, chat: Chat): string[] {
  const disk = s.skills[skillsKey(chat.projectPath, chat.backendId)]?.items ?? [];
  return [...disk.map((d) => d.invoke), ...(chat.session?.skills ?? s.cliCatalog?.skills ?? [])];
}

function activeNoteRef(): ContextRef | null {
  const path = useEditorStore.getState().activeFilePath;
  const root = useWorkspaceStore.getState().root;
  const rel = path && root ? relativeInVault(path, root) : null;
  return rel ? { kind: "active-note", path: rel, inline: false } : null;
}

function attachActiveNoteDefault(): boolean {
  return useSettingsStore.getState().settings["agent.attach-active-note"] !== false;
}

function attachSelectionDefault(): boolean {
  return useSettingsStore.getState().settings["agent.attach-selection"] !== false;
}

/** The live editor selections as `selection` refs, one per selected range in document order;
 *  empty when there are none or the note is outside the vault.
 *  By construction they are the active note's: `getActiveSelections` reads the active file, as
 *  `activeNoteRef` does. */
const activeSelectionRefs = (): SelectionRef[] =>
  getActiveSelections().flatMap((s) => selectionRefOf(s, useWorkspaceStore.getState().root) ?? []);

function shareOpenTabsSetting(): boolean {
  return useSettingsStore.getState().settings["agent.share-open-tabs"] !== false;
}

/** Vault-file editor tabs right now (`agent.share-open-tabs`), empty when the setting is off. */
function currentOpenTabs(cwd: string | null): OpenTab[] {
  if (!shareOpenTabsSetting()) return [];
  const { tabs, activeTabId, openFiles } = useEditorStore.getState();
  const root = useWorkspaceStore.getState().root;
  return openTabsFrom({
    tabs,
    activeTabId,
    toSentPath: (p) => {
      const rel = root ? relativeInVault(p, root) : null;
      return rel ? relativeToCwd(rel, cwd) : null;
    },
    frontmatterOf: (p) => openFiles.get(p)?.frontmatter,
    typeOf: (key) => propertyTypeInfo(key)?.type,
  });
}

/** Signature of the `<open-tabs>` block last sent per chat; a turn repeats it only when it changed. */
const lastOpenTabsSent = new Map<ChatId, string>();

/** What the agent gets for a message, built when it goes out (the active note resolves now); the card
 *  and the chat note keep `text` as the user saw it. `fresh`: a session that never saw the open tabs
 *  of an earlier message. */
async function composePrompt(chat: Chat, text: string, context: ContextRef[], fresh: boolean) {
  const refs = await resolveRefs(text, context);
  const tabs = currentOpenTabs(chat.projectPath);
  const tabsBlock = openTabsBlock(tabs);
  const unchanged = !fresh && tabsBlock !== null && lastOpenTabsSent.get(chat.chatId) === tabsBlock;
  const prompt = buildPrompt({
    text,
    refs,
    cwd: chat.projectPath,
    skills: knownSkillNames(useAgentStore.getState(), chat),
    openTabs: unchanged ? [] : tabs,
  });
  return { refs, prompt, tabsBlock };
}

/** The draft as a message to the device that runs the chat: its pictures and PDFs go as files, which
 *  that device names in the prompt itself. */
export async function composeForOwner(
  chatId: ChatId,
  draft: Draft,
): Promise<Pick<RemoteChatMessage, "text" | "prompt" | "context" | "files">> {
  const text = draft.text.trim();
  const context = contextForSend(draft, text);
  if (selectionsOverCap(draft, text)) showSelectionLimitNotice();
  await saveActiveNoteBeforeSend();
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat) throw new Error("The chat is closed.");
  const others = context.filter((r) => !isChatFileRef(r));
  // (the tabs each time: whose session it is now, and what that one saw, is not known here)
  const { refs, prompt } = await composePrompt(chat, text, others, true);
  return { text, prompt, context: refs, files: context.filter(isChatFileRef).map((r) => r.path) };
}

/** The owner has the message: its text leaves the composer, or what waits for the tab to be opened
 *  again. False: the user wrote something else there since, which stays as it is. */
export function dropSentText(chatId: ChatId, sent: Draft): boolean {
  const { drafts, setDraft } = useAgentStore.getState();
  const text = sent.text.trim();
  const isSent = (d: { text: string }) => d.text.trim() === text;
  const draft = drafts[chatId];
  if (!draft) {
    const taken = unsaved.take(chatId, (t) => t.messageId === null && isSent(t.draft));
    return taken.length > 0 || unsaved.of(chatId).length === 0;
  }
  if (draft.text.trim() && !isSent(draft)) return false;
  const keys = new Set(sent.mentions.map(contextRefKey));
  const mentions = draft.mentions.filter((m) => !keys.has(contextRefKey(m)));
  setDraft(chatId, { text: "", mentions, parked: [], removedSelections: [] });
  return true;
}

/** The selections a message carries besides the live ones: the inline quotes in its text and the
 *  pinned mentions (older drafts, and "Add selection" before the composer took quotes). The one
 *  list the cap and the live dedupe count. */
function carriedSelections(draft: Draft, text: string): SelectionRef[] {
  return [...quoteRefs(text), ...draft.mentions.filter((m) => m.kind === "selection")];
}

/** The same range as `ref` is already carried: path and lines equal (the text is not compared, an
 *  inline quote's footer ref has none). */
const sameRange = (a: SelectionRef, b: SelectionRef) =>
  a.path === b.path && a.fromLine === b.fromLine && a.toLine === b.toLine;

/** The live selections the message would carry with the active note: one ref per selected range
 *  (a single range is a list of one; identical ranges collapse), minus the chips removed for this
 *  message and the ranges already carried as an inline quote or a pin (one line shown once, not
 *  twice); none when `agent.attach-selection` is off. `tooMany` is the range count when the live
 *  ranges plus the carried selections exceed `MAX_SELECTION_RANGES`: then none ride, and the chip
 *  row and the send say so. The cap is enforced here and in `attachSelectionsToDraft`, nowhere
 *  else; a huge selection is refused by its count before any line is computed. */
function liveSelections(draft: Draft, text: string): { refs: SelectionRef[]; tooMany: number } {
  const none = { refs: [], tooMany: 0 };
  if (!attachSelectionDefault()) return none;
  const count = getActiveSelectionCount();
  if (count === 0) return none;
  // a huge selection is refused by its count before any line is computed
  if (count > MAX_SELECTION_RANGES) return { refs: [], tooMany: count };
  const carried = carriedSelections(draft, text);
  const skip = new Set(draft.removedSelections);
  // The same range twice is one ref (first wins), as a pin of that range is: the card and the
  // footer never show more than the agent was told.
  const refs = activeSelectionRefs().filter((r) => {
    const key = contextRefKey(r);
    if (skip.has(key) || carried.some((c) => sameRange(c, r))) return false;
    skip.add(key);
    return true;
  });
  // only the live refs that add something count against the cap: a live range that is already a
  // quote or a pin is not a twenty-first selection
  if (new Set(carried.map(contextRefKey)).size + refs.length > MAX_SELECTION_RANGES)
    return { refs: [], tooMany: count };
  return { refs, tooMany: 0 };
}

/** Is the active note attached to the next message (the selections ride with it)? */
function activeNoteWanted(draft: Draft, text: string): boolean {
  return mentionsActiveNote(stripQuotes(text)) || (draft.activeNote && attachActiveNoteDefault());
}

/** The refs sent with a message: the active note unless removed, then the live selections of that
 *  note, then the inline quotes of the text (path and lines, the text is in the body), then the
 *  explicit mentions and pins. */
export function contextForSend(draft: Draft, text = ""): ContextRef[] {
  const refs: ContextRef[] = [];
  // `@activenote` typed in the text attaches the note even when its chip was removed.
  const note = activeNoteWanted(draft, text) ? activeNoteRef() : null;
  if (note) refs.push(note);
  // The selection rides with the active note (the user's "if the active note is present"): the
  // note stays attached as a path and the selection adds its lines and text.
  if (note) refs.push(...liveSelections(draft, text).refs);
  refs.push(...quoteRefs(text));
  const seen = new Set(refs.map(contextRefKey));
  for (const m of draft.mentions) {
    const key = contextRefKey(m);
    if (!seen.has(key)) refs.push(m);
    seen.add(key);
  }
  // The one cap over every selection ref, live, quoted and pinned: never more than a message carries.
  let selections = 0;
  return refs.filter((r) => r.kind !== "selection" || ++selections <= MAX_SELECTION_RANGES);
}

/** The live selections the next message from this draft would carry (one chip each, its remove
 *  drives `draft.removedSelections`; `tooMany` when none ride because of the cap); none unless
 *  the active note rides along. One policy, shared with the send: `contextForSend`. */
export function pendingSelections(
  draft: Draft,
  text: string,
): { refs: SelectionRef[]; tooMany: number } {
  return activeNoteWanted(draft, text) && activeNoteRef()
    ? liveSelections(draft, text)
    : { refs: [], tooMany: 0 };
}

/** Would the send leave selections out because of the cap? (Pins are refused at the pin entry,
 *  so only live ranges, or a draft set around it, can.) */
function selectionsOverCap(draft: Draft, text: string): boolean {
  return (
    pendingSelections(draft, text).tooMany > 0 ||
    carriedSelections(draft, text).length > MAX_SELECTION_RANGES
  );
}

/** The open note is on disk before the send resolves its context, so the lines of a selection —
 *  and the note the agent later reads by path — match disk (spec 5). A failed save never blocks
 *  the send. */
async function saveActiveNoteBeforeSend(): Promise<void> {
  const path = useEditorStore.getState().activeFilePath;
  if (!path) return;
  try {
    await flushSave(path);
  } catch (e) {
    logger.log("debug", "agent", `could not save the open note before the send: ${String(e)}`);
  }
}

/** A refused model switch in a batch: the chat falls back to what the CLI says it uses. */
function refusedModelFrom(events: readonly AgentEvent[]): { using: string | null } | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i]!;
    if (e.type === "model-refused") return { using: e.using ?? null };
  }
  return null;
}

/** Does a batch confirm the chat's pending model? The CLI refusing it settles it too; otherwise a
 *  `session-started` or turn `usage` naming a model that matches the choice does. */
function confirmsModel(
  events: readonly AgentEvent[],
  choice: ChatModelChoice | undefined,
  backendId: string,
) {
  return events.some(
    (e) =>
      e.type === "model-refused" ||
      ((e.type === "session-started" || e.type === "usage") &&
        !!e.model &&
        reportedMatches(choice?.model ?? null, e.model, backendId)),
  );
}

/** The slash commands and skills of the newest `session-started` in a batch. */
function catalogFrom(events: readonly AgentEvent[]): AgentState["cliCatalog"] {
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i]!;
    if (e.type === "session-started")
      return { slashCommands: e.slashCommands, skills: e.skills ?? [] };
  }
  return null;
}

function omitKey<T>(map: Record<string, T>, key: string): Record<string, T> {
  const { [key]: _gone, ...rest } = map;
  return rest;
}

function withChat(s: AgentState, id: ChatId, next: Chat): Pick<AgentState, "chats"> {
  return { chats: { ...s.chats, [id]: next } };
}

// ---------------------------------------------------------------------------------------------
// Persistence glue: the note is built from the store's state and written by the debounced saver

/** Has anything been sent in the chat (or is it running or resumed)? Its backend is then fixed. */
export function hasChatStarted(chat: Chat): boolean {
  return chat.turns.length > 0 || !!chat.session || !!chat.resumeSessionId || chat.state !== "idle";
}

/** Something is typed or attached. */
function holdsDraft(draft: Draft | undefined): draft is Draft {
  return !!draft && (draft.text.trim() !== "" || draft.mentions.length > 0);
}

/** A chat nothing happened in: no turns, no CLI session, nothing typed or attached. */
function isUntouchedChat(chat: Chat, draft: Draft | undefined): boolean {
  return (
    !hasChatStarted(chat) &&
    !chat.opening &&
    !holdsDraft(draft) &&
    // a branch waiting for its summary is not an empty tab
    !useBranchLoadStore.getState().loads[chat.chatId]
  );
}

/** The saved chats being opened, by id: one read per chat however often its row is clicked. */
const openingChats = new Map<ChatId, Promise<void>>();
/** A chat's in-flight live model change (`setChatModel`): a send waits for the chosen model to be
 *  resolved and applied before it prompts, so it can never run on the model it replaced. */
const modelChanges = new Map<ChatId, Promise<void>>();

/** The chat's live model change now, including one started while an earlier was awaited. */
async function waitForModelChange(chatId: ChatId): Promise<void> {
  for (;;) {
    const pending = modelChanges.get(chatId);
    if (!pending) return;
    await pending;
    if (modelChanges.get(chatId) === pending) return;
  }
}
/** A send whose answer is not in yet. */
type Sending = {
  chatId: ChatId;
  /** The backend said it will never write it: final, whichever answer comes last. */
  dropped: boolean;
  /** Its send answered and the backend took it. */
  taken: boolean;
  /** A Stop pressed while it was in flight found nothing: repeated once it is known taken. */
  stopMissed: boolean;
  /** Why it never goes out from here on (`endSends`). Only what the user stopped leaves the note:
   *  a message whose chat was closed, moved or lost its note stays in it, as not sent. */
  ended: null | "stopped" | "left";
};
/** The sends in flight, by message id (a Cmd+Enter can start a second steer while the first still
 *  resolves its references). What the note holds as `unsent` is the note's own fact. */
const sending = new Map<MessageId, Sending>();

/** The one way the chat's sends under way are void: each stops at its next await (`deliver`), before
 *  it starts, sends or steers. A chat that was left stays left, whatever the user stopped before. */
function endSends(chatId: ChatId, why: "stopped" | "left") {
  for (const flight of sending.values())
    if (flight.chatId === chatId && flight.ended !== "left") flight.ended = why;
}

/** A closed tab whose send or close has not answered: what its note still needs to be saved
 *  with the answer. */
type Closed = {
  root: string | null;
  chat: Chat;
  note: NoteState;
  model: string | null | undefined;
  closing: boolean;
};
const closed = new Map<ChatId, Closed>();

/** The chat's tab once it holds the chat: a tab still loading its note (`opening`) holds a
 *  placeholder, so what the chat's note learns meanwhile goes to its `closed` entry. */
function loadedChat(chatId: ChatId): Chat | undefined {
  const chat = useAgentStore.getState().chats[chatId];
  return chat?.opening ? undefined : chat;
}

/** Drops a closed tab's note once nothing can change it any more and it is on disk. A tab being
 *  reopened still needs it: its read takes it over (`loadOpeningChat`). */
function forgetClosed(chatId: ChatId) {
  const needed = () => useAgentStore.getState().chats[chatId]?.opening;
  const entry = closed.get(chatId);
  if (!entry || entry.closing || needed()) return;
  if ([...sending.values()].some((s) => s.chatId === chatId)) return;
  void persistence
    .saver()
    .flush(chatId)
    .finally(() => {
      if (closed.get(chatId) === entry && !needed()) closed.delete(chatId);
    });
}
const OPEN_SOURCE = "agent-open";
const shortId = (id: string) => id.slice(0, 8);

/** The refusal Rust answers when the note on disk is owned by another device (spec 3.1). One
 *  shared source: `shared/agent-chat-errors.json`. */
export const CHAT_OWNERSHIP_REFUSED = chatErrors.ownershipRefused;

/** The refusal Rust answers a start or a send with while the chat is being handed to a server, by
 *  Move to server or by a Matrix take. One shared source: `shared/agent-chat-errors.json`. */
export const CHAT_HANDOFF_IN_PROGRESS = chatErrors.handoffInProgress;

/** Shown when a send lands after another device took the chat: this device runs no turn. */
export const CHAT_OWNERSHIP_REFUSED_NOTICE =
  "This chat is read-only on this device: another device now owns it.";

/** Why a message is in the composer again while the chat is being handed to a server. */
const CHAT_MOVING_NOTICE = "This chat is moving to the server.";

/** The shared error text for a chat note that disappeared (spec 3.1). One shared source:
 *  `shared/agent-chat-errors.json`, twin `chat_store::chat_missing_message`. */
export const CHAT_NOT_FOUND = chatErrors.notFound;

/** Shown when the note behind the open pane no longer exists on disk. */
export const CHAT_NOTE_MISSING_NOTICE = "This chat note no longer exists on disk.";

/** Stop found nothing to stop at the backend: "Stopping…" ends at once. A turn with no event and
 *  whose message the note holds as unsent was never taken: it shows as not sent, so the user can
 *  send again. Any other stays as it is. */
function settleStopWithNothing(s: AgentState, chatId: ChatId): Partial<AgentState> {
  const chat = s.chats[chatId];
  if (
    !chat ||
    (chat.state !== "cancelling" && chat.state !== "starting" && chat.state !== "running")
  )
    return s;
  const last = chat.turns[chat.turns.length - 1];
  // a turn with no block yet whose message the backend has was not stopped: only one the note
  // holds as unsent is "Not sent"
  if (
    last?.status === "running" &&
    last.blocks.length === 0 &&
    !!last.user &&
    isUnsent(s.notes[chatId], last.user.messageId)
  )
    return withChat(s, chatId, failSend(chat, NOT_SENT, "unknown", Date.now()));
  return withChat(s, chatId, {
    ...chat,
    state: last?.status === "running" ? "running" : "idle",
  });
}

/** Branch calls made in this window, and the one the parent's "summarizing" state belongs to. */
let branchSeq = 0;
let activeBranchSeq = 0;

// ---------------------------------------------------------------------------------------------
// The text the user wrote that is not in the note yet. It is in one place at a time: the composer
// (`drafts`), the chip (`queued`, and `written` for a line the CLI was given), or `unsaved`. It
// leaves for the note when a save wrote it, and for the composer by `giveBack`, the one way back.

const unsaved = createUnsavedTexts(() => useWorkspaceStore.getState().root);

/** `queued` with the chat's chip holding these messages in Writer; with none it has no chip. */
function withHeld(
  queued: Record<ChatId, QueuedMessage>,
  chatId: ChatId,
  messages: readonly PendingText[],
): Record<ChatId, QueuedMessage> {
  const chip = heldChip(messages);
  return chip ? { ...queued, [chatId]: chip } : omitKey(queued, chatId);
}

/** A text that is no message of the note: it was never sent. */
const neverSent = (t: UnsavedText) => t.messageId === null;

/** A message as the composer shows it again: the open note is the composer's own chip and a quote is
 *  in the text, neither is something the user attached. */
function draftOf({ text, context }: { text: string; context: ContextRef[] }): SentDraft {
  return {
    text,
    mentions: context.filter((c) => c.kind !== "active-note" && !isQuoteRef(c, text)),
  };
}

/** What waits behind the turn has no turn to wait for any more: the lines the CLI was given and the
 *  chip are unsent texts again, in the order they were written, and the chip is gone. A message
 *  whose turn in the queue has not come (`queueMessage`) finds its entry taken and does nothing. */
function recallWaiting(chatId: ChatId) {
  const { queued, written } = useAgentStore.getState();
  const chip = queued[chatId];
  const lines = Object.entries(written).filter(([, line]) => line.chatId === chatId);
  const later = unsaved.take(chatId, neverSent).map((t) => t.draft);
  const earlier = [
    // the chip shows its own line whole
    ...lines.filter(([id]) => id !== chip?.id).map(([, line]) => line),
    ...(chip ? [chip] : []),
  ].map(draftOf);
  for (const draft of [...earlier, ...later]) unsaved.add(chatId, null, draft);
  if (!chip && lines.length === 0) return;
  useAgentStore.setState((s) => ({
    queued: omitKey(s.queued, chatId),
    written: Object.fromEntries(
      Object.entries(s.written).filter(([, line]) => line.chatId !== chatId),
    ),
  }));
}

/** The chat's tab goes: what waits behind its turn and what its composer holds are unsent texts, until
 *  the chat is in a tab again (`takeUpTexts`). */
function putTextsAside(chatId: ChatId) {
  recallWaiting(chatId);
  const draft = useAgentStore.getState().drafts[chatId];
  if (holdsDraft(draft)) unsaved.add(chatId, null, draft);
}

/** The tabs with unsent text, while the feature is off. Only reading the note when it is on again
 *  tells whether there is one to come back from: a tab with none comes back from here
 *  (`restoreChats`). The text itself is in `unsaved`. */
type AsideTab = {
  root: string | null;
  chat: Chat;
  note: NoteState;
  choice: ChatModelChoice | null;
};
let asideTabs: AsideTab[] = [];

/** The saves that turning the feature off began. Whoever reads a note after it is on again waits for
 *  them, or the chat would come back without its latest messages and save over them. */
let lastSaves: Promise<unknown> = Promise.resolve();

/** The texts the note will not get are in the composer again, in the order they were written, before
 *  what it holds. One that a save under way holds waits for that save's answer; those of a chat
 *  with no tab wait until it is opened (`loadOpeningChat`). A text the note does not hold (a stopped
 *  steer) was shown by its card alone, which goes with it. */
function giveBack(chatId: ChatId, wanted: (t: UnsavedText) => boolean = () => true) {
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat || chat.opening) return;
  const back = unsaved.take(chatId, (t) => !t.inSave && wanted(t));
  for (const { messageId, draft } of back.reverse()) {
    returnToDraft(chatId, draft);
    if (messageId === null) continue;
    useAgentStore.setState((s) =>
      holdsMessage(s.notes[chatId], messageId)
        ? s
        : withChat(s, chatId, takeBackMessage(s.chats[chatId]!, messageId)),
    );
  }
}

/** The pane shows the note `markdown`: the texts it holds are kept there. */
function dropWritten(chatId: ChatId, markdown: string) {
  unsaved.remove(
    chatId,
    writtenIn(
      markdown,
      unsaved.of(chatId).filter((t) => !t.inSave),
    ),
  );
}

/** A note filled the pane in (`opening` ended, or the chat came another way first): the texts it
 *  does not hold are in the composer. Whoever puts a note in a pane calls this. */
export function takeUpTexts(chatId: ChatId, markdown: string) {
  dropWritten(chatId, markdown);
  giveBack(chatId);
}

/** The note forgets a message that never went out and that the pane still shows: from here on its
 *  text is `unsaved`, whatever a save wrote before. Saved now, not after the debounce: once another
 *  device has the chat no save of ours lands, and the text would be there and here. */
function unsend(chatId: ChatId, messageId: MessageId, draft: SentDraft, at: number) {
  // (not in this note: the chat was read again since, and the composer has the text)
  if (!holdsMessage(useAgentStore.getState().notes[chatId], messageId)) return;
  unsaved.restore(chatId, messageId, draft, at);
  unrecord(chatId, messageId);
}

function unrecord(chatId: ChatId, messageId: MessageId) {
  useAgentStore.setState((s) =>
    s.notes[chatId]
      ? { notes: { ...s.notes, [chatId]: unrecordSend(s.notes[chatId]!, messageId) } }
      : s,
  );
  scheduleSave(chatId);
  void persistence.saver().flush(chatId);
}

/** A message that went nowhere is in the composer again, before what was typed since. */
function returnToDraft(chatId: ChatId, sent: SentDraft) {
  const { drafts, setDraft } = useAgentStore.getState();
  const now = drafts[chatId] ?? { ...EMPTY_DRAFT, activeNote: sent.activeNote ?? true };
  const refs = [...sent.mentions, ...now.mentions];
  setDraft(chatId, {
    activeNote: now.activeNote,
    text: [sent.text, now.text].filter((t) => t.trim()).join("\n\n"),
    mentions: [...new Map(refs.map((r) => [contextRefKey(r), r])).values()],
    removedSelections: [...(sent.removedSelections ?? []), ...(now.removedSelections ?? [])],
  });
}

const persistence = {
  history: chatHistoryClient as ChatHistoryClient,
  delayMs: 500,
  reload: reloadChatNoteIfOpen as (relativePath: string) => Promise<unknown>,
  instance: null as ChatSaver | null,
  /** Chats that already had their one automatic title attempt in this window. */
  titleAttempts: new Set<ChatId>(),
  saver(): ChatSaver {
    this.instance ??= createChatSaver({
      delayMs: this.delayMs,
      save: async (chatId, req) => {
        const held = writtenIn(req.markdown, unsaved.of(chatId));
        for (const text of held) text.inSave = true;
        // settled here and not in `onSaved` / `onError`: a chat that goes read-only cancels its
        // saver, and a cancelled save tells neither
        try {
          const summary = await this.history.save({
            chatId,
            markdown: req.markdown,
            titleHint: req.titleHint,
            owner: req.owner ?? null,
            epoch: req.epoch ?? null,
          });
          unsaved.remove(chatId, held);
          return summary;
        } catch (e) {
          for (const text of held) text.inSave = false;
          // no later save will write it: the chat is read-only, or its note was read again since
          const { chats, notes } = useAgentStore.getState();
          const note = notes[chatId];
          giveBack(
            chatId,
            (t) =>
              chats[chatId]?.ownershipRefused === true ||
              (held.includes(t) && !holdsMessage(note, t.messageId)),
          );
          throw e;
        }
      },
      onSaved: (chatId, summary) => {
        const wasRefused = useAgentStore.getState().chats[chatId]?.ownershipRefused === true;
        useAgentStore.setState((s) => {
          const chat = s.chats[chatId];
          if (!chat?.saveError && !chat?.ownershipRefused && !chat?.noteMissing) return s;
          return {
            chats: {
              ...s.chats,
              [chatId]: {
                ...chat,
                saveError: null,
                ...(chat.ownershipRefused ? { ownershipRefused: false } : {}),
                ...(chat.noteMissing ? { noteMissing: false } : {}),
              },
            },
          };
        });
        // the refusal marker cleared by a successful save reopens the saver for this chat
        if (wasRefused) persistence.saver().reopen(chatId);
        // what the save answers is the chat's summary: known by its id, no listing of the vault
        // (the relatives are listed on open, restore and branch only)
        adoptSummary(summary);
        // The watcher leaves out what Writer itself wrote: reload the note if an editor tab shows it.
        this.reload(summary.path).catch((e: unknown) =>
          logger.warn("agent", `could not reload the open chat note: ${String(e)}`),
        );
      },
      onError: (chatId, e) => onChatSaveError(chatId, e),
    });
    return this.instance;
  },
};

/** The one ownership-refusal test (spec 3.1): every path that answers a chat write/start with
 *  the shared refusal string routes through this and the read-only transition below. */
export function isOwnershipRefusal(message: string): boolean {
  return message.includes(CHAT_OWNERSHIP_REFUSED);
}

export const isHandoffInProgress = (message: string): boolean =>
  message.includes(CHAT_HANDOFF_IN_PROGRESS);

/** A chat this device may read and not write: another device owns it. No save failed, so it carries
 *  no `saveError`. What an earlier transition said ("Moved to server.") stays. */
export function readOnlyChat(chat: Chat, notice?: string): Chat {
  return {
    ...chat,
    state: "ended",
    ownershipRefused: true,
    localNotice:
      notice ?? (chat.ownershipRefused ? chat.localNotice : null) ?? CHAT_OWNERSHIP_REFUSED_NOTICE,
  };
}

/** This device stops saving and running the chat: its session is closed, and what waited behind the
 *  turn with it. */
function stopHere(chatId: ChatId) {
  persistence.saver().cancel(chatId);
  endSends(chatId, "left");
  void ensureRuntime()
    .then((r) => r.client.close({ chatId }))
    .catch(() => {});
  recallWaiting(chatId);
}

/** The one way an open pane becomes read-only: it stops saving and running a chat another device
 *  owns now (spec 3.1/3.2), and every text no save wrote is back in the composer. Idempotent. */
export function makeReadOnly(chatId: ChatId, notice?: string) {
  const current = useAgentStore.getState().chats[chatId];
  if (!current || current.ownershipRefused) return;
  stopHere(chatId);
  useAgentStore.setState((s) => withChat(s, chatId, readOnlyChat(s.chats[chatId]!, notice)));
  giveBack(chatId);
}

/** A save or a start was refused because another device owns the chat: read-only, with the refusal
 *  as the save's error, and the new owner's transcript when it can be followed. Repeated refusals
 *  close nothing twice. */
export function applyOwnershipRefusal(chatId: ChatId): void {
  const current = useAgentStore.getState().chats[chatId];
  if (!current) return;
  makeReadOnly(chatId);
  if (current.saveError !== CHAT_OWNERSHIP_REFUSED)
    useAgentStore.setState((s) =>
      withChat(s, chatId, { ...s.chats[chatId]!, saveError: CHAT_OWNERSHIP_REFUSED }),
    );
  if (!current.ownershipRefused) void followNewOwner(chatId);
}

/** The note of a chat that just went read-only names who took it: the pane follows that device. */
async function followNewOwner(chatId: ChatId) {
  try {
    const { markdown, readOnly } = await persistence.history.peek(chatId);
    if (readOnly) followOwner(chatId, parseChatNote(markdown));
  } catch (e) {
    logger.log("debug", "agent", `could not read who owns the chat: ${classifyStartError(e).kind}`);
  }
}

/** The pane holds the owner its note names, and attaches the live follow when a contributor serves
 *  that device (`remote-chat.ts` decides, and whether it is offline). */
function followOwner(chatId: ChatId, doc: ChatNoteDoc) {
  const { owner, ownerEpoch, ownerAt } = doc.meta;
  useAgentStore.setState((s) => {
    const note = s.notes[chatId];
    if (!note || (note.meta.owner === owner && note.meta.ownerEpoch === ownerEpoch)) return s;
    return {
      notes: {
        ...s.notes,
        [chatId]: { ...note, meta: { ...note.meta, owner, ownerEpoch, ownerAt } },
      },
    };
  });
  attachToOwner(chatId, owner ?? null);
}

function attachToOwner(chatId: ChatId, owner: string | null): void {
  if (owner) attachToOwners([{ chatId, owner }]);
}

/** Several chats at once: each owner is asked for once, however many of them it has. */
function attachToOwners(chats: { chatId: ChatId; owner: string }[]): void {
  if (chats.length === 0) return;
  void import("./remote-chat").then((m) => {
    const resolve = m.oncePerOwner();
    for (const { chatId, owner } of chats) m.ensureRemoteChatAttached(chatId, owner, resolve);
  });
}

/** The chat is this device's again (a take over, or a note on disk that names it): the pane shows
 *  that note, may write it, and saves again. The host's session is never resumed here: Rust took
 *  its id out of the note at the handoff. */
export function adoptOwnedNote(chatId: ChatId, markdown: string): void {
  const doc = parseChatNote(markdown);
  useAgentStore.setState((s) => {
    const existing = s.chats[chatId];
    if (!existing) return s;
    const base = chatFromNote(doc, { projectPath: existing.projectPath });
    const choice = savedModelChoice(doc.meta, base.backendId);
    const chatModels = omitKey(s.chatModels, chatId);
    return {
      chats: {
        ...s.chats,
        [chatId]: {
          ...base,
          session: null,
          resumeSessionId: doc.meta.sessionId ?? null,
          ownershipRefused: false,
          state: "idle",
          saveError: null,
          localNotice: null,
          remoteError: null,
        },
      },
      notes: { ...s.notes, [chatId]: noteStateFromDoc(doc) },
      chatModels: choice ? { ...chatModels, [chatId]: choice } : chatModels,
    };
  });
  // the refusal's cancel is sticky: without this no later save would be written
  persistence.saver().reopen(chatId);
  takeUpTexts(chatId, markdown);
}

/** Does an error text mean the chat note disappeared from disk (not an ownership handoff)? */
export function isChatMissing(message: string): boolean {
  return message.includes(CHAT_NOT_FOUND);
}

/** A chat whose note is not on disk: its transcript is all there is, and may be saved as a new note. */
const missingNoteChat = (chat: Chat): Chat => ({
  ...chat,
  state: "ended",
  noteMissing: true,
  ownershipRefused: false,
  saveError: CHAT_NOT_FOUND,
  localNotice: CHAT_NOTE_MISSING_NOTICE,
});

/** A saved note is missing: stop saving/running this pane and show the separate missing-note
 *  state offering to save the transcript as a new note. The messages sent are in that transcript;
 *  what was never sent is back in the composer. Idempotent. */
export function applyNoteMissing(chatId: ChatId): void {
  const current = useAgentStore.getState().chats[chatId];
  if (!current) return;
  stopHere(chatId);
  useAgentStore.setState((s) => {
    const chat = s.chats[chatId];
    if (!chat) return s;
    if (
      chat.state === "ended" &&
      chat.noteMissing === true &&
      chat.saveError === CHAT_NOT_FOUND &&
      chat.localNotice === CHAT_NOTE_MISSING_NOTICE
    )
      return s;
    return withChat(s, chatId, missingNoteChat(chat));
  });
  giveBack(chatId, neverSent);
}

/** A save failure: ownership refusal or a vanished note also stops this device's session for the
 *  chat and keeps the pane from saving it again (spec 3.1/3.2). Idempotent: one close per state. */
function onChatSaveError(chatId: ChatId, e: unknown) {
  logger.warn("agent", `chat save failed: ${String(e)}`);
  const message = classifyStartError(e).message;
  // ownership moved on: this pane must not keep saving or running the chat
  if (isOwnershipRefusal(message)) {
    applyOwnershipRefusal(chatId);
    return;
  }
  // the note disappeared (not a handoff): show the separate missing-note state
  if (isChatMissing(message)) {
    applyNoteMissing(chatId);
    return;
  }
  useAgentStore.setState((s) => {
    const chat = s.chats[chatId];
    if (!chat || chat.saveError === message) return s;
    return {
      chats: { ...s.chats, [chatId]: { ...chat, saveError: message } },
    };
  });
}

/** Close the tab of a chat the user just deleted (its note is gone; nothing is saved back). */
export function discardDeletedChat(chatId: ChatId): void {
  useAgentStore.getState().discardDeletedChat(chatId);
}

/** A host took the chat over (`ownership.request` accepted, Matrix `/take`): the pane goes
 *  read-only with the "Moved to server" notice instead of failing its next save, and follows it. */
export function applyMovedToServer(chatId: ChatId): void {
  makeReadOnly(chatId, "Moved to server.");
  void followNewOwner(chatId);
}

onChatMovedToServer(applyMovedToServer);

/** The server did not take the chat: the note names this device again, at a newer epoch, which
 *  the open pane must know before it saves. `message` null: another window says why. */
export async function applyChatReturned(chatId: ChatId, message: string | null): Promise<void> {
  try {
    const { markdown } = await persistence.history.load(chatId);
    void import("./remote-chat").then((m) => m.stopFollow(chatId));
    // a declined move never made the pane read-only: what the note lacks goes to the composer first
    makeReadOnly(chatId);
    adoptOwnedNote(chatId, markdown);
  } catch (e) {
    logger.warn("agent", `could not read a returned chat: ${classifyStartError(e).kind}`);
  }
  if (message === null) return;
  useAgentStore.setState((s) => {
    const chat = s.chats[chatId];
    if (!chat) return s;
    return { chats: { ...s.chats, [chatId]: { ...chat, localNotice: message } } };
  });
}

onChatReturned((chatId, message) => {
  if (!useAgentStore.getState().chats[chatId]) return false;
  void applyChatReturned(chatId, message);
  return true;
});

/** Test seam: drive the persistence failure handler (the same one the saver calls). */
export function notifyChatSaveErrorForTests(chatId: ChatId, e: unknown) {
  onChatSaveError(chatId, e);
}

/** Test seam: swap the history client, the debounce and the editor reload, dropping pending saves. */
export function configureChatPersistenceForTests(opts: {
  history?: ChatHistoryClient;
  delayMs?: number;
  reload?: (relativePath: string) => Promise<unknown>;
  chatsIo?: ChatsIo;
}) {
  attachAgentStoreForTests();
  chatRestore.reset(opts.chatsIo, opts.delayMs);
  lastProject.root = null;
  persistence.instance = null;
  persistence.titleAttempts = new Set();
  sending.clear();
  closed.clear();
  unsaved.clear();
  asideTabs = [];
  lastSaves = Promise.resolve();
  persistence.history = opts.history ?? chatHistoryClient;
  persistence.delayMs = opts.delayMs ?? 500;
  persistence.reload = opts.reload ?? reloadChatNoteIfOpen;
}

// ---------------------------------------------------------------------------------------------
// The last used project, per vault: the project of the chat the user last worked in. One rule:
// `currentProjectPath` follows the active chat's project (the subscription at the end of this
// file), and is saved under the vault's key from there. Picking a project, switching tabs and
// changing a chat's project all end in a change of the active chat, so no call site updates it.

const lastProject = {
  /** Vault whose value is loaded: writes are allowed. */
  root: null as string | null,
};

export const lastProjectPreferenceKey = (root: string) => `workspace:${root}:agent-last-project`;

async function loadLastProject(root: string) {
  lastProject.root = null;
  const saved = await getPreference<unknown>(lastProjectPreferenceKey(root), null);
  if (useWorkspaceStore.getState().root !== root) return;
  useAgentStore.setState({ currentProjectPath: typeof saved === "string" && saved ? saved : null });
  lastProject.root = root;
}

/** The project a new chat starts in: the last used one, unless the project list (once loaded for
 *  this vault) no longer has it (archived, deleted or moved): then the vault root. */
function defaultProjectPath(): string | null {
  const path = useAgentStore.getState().currentProjectPath;
  if (!path) return null;
  const projects = useProjectsStore.getState();
  const loaded =
    projects.loadedRoot !== null && projects.loadedRoot === useWorkspaceStore.getState().root;
  return loaded && !projects.projects.some((p) => p.path === path) ? null : path;
}

// ---------------------------------------------------------------------------------------------
// The open chats of the pane, saved with the editor session of the vault (`lib/session.ts`) and
// restored from their chat notes. Nothing is saved until the restore for the vault has finished,
// or the empty first chat would overwrite the saved list.

type ChatsIo = {
  load: (root: string) => Promise<AgentChatsSession | null>;
  save: (root: string, s: AgentChatsSession) => Promise<void>;
};

const chatRestore = {
  io: { load: loadAgentChats, save: saveAgentChats } as ChatsIo,
  delayMs: 500,
  /** Vault whose restore is running or done. */
  root: null as string | null,
  /** Restore finished for `root`: saving is allowed. */
  ready: false,
  lastKey: null as string | null,
  timer: null as ReturnType<typeof setTimeout> | null,
  reset(io?: ChatsIo, delayMs?: number) {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.root = null;
    this.ready = false;
    this.lastKey = null;
    this.io = io ?? { load: loadAgentChats, save: saveAgentChats };
    this.delayMs = delayMs ?? 500;
  },
};

/** The chats worth restoring (those with a message, so a note exists) in tab order. */
function openChatsSnapshot(s: AgentState): AgentChatsSession {
  const chats = s.order
    .filter((id) => (s.notes[id]?.messages.length ?? 0) > 0)
    .map((id) => ({
      chatId: id,
      sessionId:
        s.chats[id]?.session?.sessionId ??
        s.chats[id]?.resumeSessionId ??
        s.notes[id]?.meta.sessionId ??
        null,
    }));
  const active = s.activeChatId;
  return {
    chats,
    activeChatId: active && chats.some((c) => c.chatId === active) ? active : null,
  };
}

function flushOpenChats() {
  if (chatRestore.timer) clearTimeout(chatRestore.timer);
  chatRestore.timer = null;
  const root = useWorkspaceStore.getState().root;
  const state = useAgentStore.getState();
  if (!chatRestore.ready || !root || root !== chatRestore.root || state.backend !== "tauri") return;
  const snap = openChatsSnapshot(state);
  const key = JSON.stringify(snap);
  if (key === chatRestore.lastKey) return;
  chatRestore.lastKey = key;
  void chatRestore.io.save(root, snap);
}

/** The open-chats snapshot and every chat's pending note, written now (the window-close flusher). */
export async function flushAgentChats(): Promise<void> {
  flushOpenChats();
  await Promise.all(
    Object.keys(useAgentStore.getState().chats).map((id) => persistence.saver().flush(id)),
  );
}

/** One chat's pending note, written now (before a handoff reads the note). */
export async function flushAgentChat(chatId: ChatId): Promise<void> {
  await persistence.saver().flush(chatId);
}

function scheduleOpenChatsSave() {
  if (!chatRestore.ready) return;
  if (chatRestore.timer) clearTimeout(chatRestore.timer);
  chatRestore.timer = setTimeout(flushOpenChats, chatRestore.delayMs);
}

function scheduleSave(chatId: ChatId) {
  // a chat refused for another owner's ownership stays read-only: no saver slot for it (a
  // closed tab's note still saves: the close-time answers write to its `closed` entry)
  if (
    useAgentStore.getState().chats[chatId]?.ownershipRefused ||
    closed.get(chatId)?.chat.ownershipRefused
  )
    return;
  persistence.saver().schedule(chatId, () => {
    const { notes, chatModels } = useAgentStore.getState();
    let chat: Chat | undefined = loadedChat(chatId);
    let note: NoteState | undefined = notes[chatId];
    let model: string | null | undefined = chatModels[chatId]?.model;
    if (!chat) {
      // a closed tab, never written into another vault
      const entry = closed.get(chatId);
      if (entry && entry.root === useWorkspaceStore.getState().root)
        ({ chat, note, model } = entry);
    }
    if (!chat || !note) return null;
    if (savedMessages(note).length === 0) return null;
    return {
      ...buildNote(chat, note, Date.now(), model),
      owner: note.meta.owner ?? null,
      epoch: note.meta.ownerEpoch ?? null,
    };
  });
}

/** Automatic chat title (spec "Automatic chat titles"): at most one attempt per chat, started by
 *  a finished turn. A failure, a refusal or a chat closed meanwhile leaves the placeholder; the
 *  user's own rename always wins (Rust refuses to overwrite it and says so in the summary). */
async function maybeAutoTitle(chatId: ChatId) {
  const { chats, notes, chatModels } = useAgentStore.getState();
  const chat = chats[chatId];
  const note = notes[chatId];
  if (!chat || !note) return;
  const settings = useSettingsStore.getState().settings;
  const enabled = settings["agent.auto-title-chats"] !== false;
  const attempted = persistence.titleAttempts.has(chatId);
  if (!shouldAutoTitle({ enabled, meta: note.meta, messages: note.messages, attempted })) return;
  persistence.titleAttempts.add(chatId);
  try {
    // the note must be on disk: Rust reads the title input from it
    await persistence.saver().flush(chatId);
    const summary = await persistence.history.autoTitle({
      chatId,
      titleModel: titleModelSetting(chat.backendId),
      chatModel: chatModels[chatId]?.model ?? chat.reportedModel ?? null,
    });
    if (summary) adoptTitleSummary(chatId, summary);
  } catch (e) {
    logger.log("debug", "agent", `automatic title failed: ${String(e)}`);
  }
}

/** The title call runs on the cheap tier of the chat's backend (`keys.tiers.cheap`), `null` when
 *  blank (Rust then uses the tier's default, else the chat's own model). */
function titleModelSetting(backendId: string): string | null {
  const key = backendOrDefault(backendId).keys.tiers.cheap;
  const m = key ? useSettingsStore.getState().settings[key] : undefined;
  return typeof m === "string" ? m : null;
}

/** The effort a chat of `backendId` starts with: that backend's `effort` setting. */
function settingsEffortFor(backendId: string): ChatModelChoice["effort"] {
  return agentSettingsFrom(useSettingsStore.getState().settings, backendOrDefault(backendId))
    .effort;
}

/** The chat's saved model choice from its note: absent (the settings' default), an explicit
 *  Agent default (`model: null`, never the `agent.model` setting an absent choice uses), or a
 *  saved model id. */
export function savedModelChoice(
  meta: { model: string | null; modelDefault?: true },
  backendId: string,
): ChatModelChoice | null {
  if (meta.modelDefault) return { model: null, effort: settingsEffortFor(backendId) };
  return meta.model ? { model: meta.model, effort: settingsEffortFor(backendId) } : null;
}

/** "Reload session" for one chat: restarts its idle process with `--resume`. Resolves to the
 *  notice to show now (refused while a turn or permission card is open, nothing to reload yet, a
 *  failure), or `null` when it started: the `session-reloaded` event brings the notice. */
export async function reloadChatSession(chatId: ChatId): Promise<string | null> {
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat?.session || chat.state === "ended") return RELOAD_NOT_STARTED_TEXT;
  try {
    const { client } = await ensureRuntime();
    return reloadNoticeFor(await client.reload({ chatId }));
  } catch (e) {
    return `Could not reload the session: ${classifyStartError(e).message}`;
  }
}

/** A summary Rust answered with (a save, an action, a title), the one place that takes it in. The
 *  chat's note may have been renamed to its new title, so what holds the old path (the editor tab)
 *  follows, and the family store knows the new one. The old path is what that store last adopted,
 *  and `from`, the one the caller read. And Rust may have claimed the note for this device (a new or legacy note, a
 *  replaced device id): the note of the tab, open or just closed, takes the owner, so its next save
 *  sends the expectation that matches. */
export function adoptSummary(summary: ChatSummary, from?: string): void {
  const { chatId, owner, ownerEpoch } = summary;
  const family = useChatFamilyStore.getState();
  for (const old of new Set([from, family.byId[chatId]?.path]))
    if (old) followChatNoteRename(old, summary.path);
  family.adopt(summary);
  if (owner == null || ownerEpoch == null) return;
  const claimed = (note: NoteState): NoteState =>
    note.meta.owner === owner && note.meta.ownerEpoch === ownerEpoch
      ? note
      : { ...note, meta: { ...note.meta, owner, ownerEpoch } };
  const entry = closed.get(chatId);
  if (entry) entry.note = claimed(entry.note);
  useAgentStore.setState((s) => {
    const note = s.notes[chatId];
    const next = note && claimed(note);
    return !next || next === note ? s : { notes: { ...s.notes, [chatId]: next } };
  });
}

/** A chat note changed on disk without the pane writing it: the chat open in the pane takes it in
 *  (`syncChatFromNote`). `absPath` is the changed file as the watcher names it. Returns whether the
 *  chat took the note. */
export async function syncOpenChatFromDisk(absPath: string): Promise<boolean> {
  const root = useWorkspaceStore.getState().root;
  const prefix = root ? `${root.replace(/\/+$/, "")}/` : null;
  if (!prefix || !absPath.startsWith(prefix)) return false;
  const rel = absPath.slice(prefix.length);
  const byId = useChatFamilyStore.getState().byId;
  const chatId = Object.keys(useAgentStore.getState().chats).find((id) => byId[id]?.path === rel);
  return chatId ? syncChatFromNote(chatId) : false;
}

/** Reads the note of an open chat again and takes in what another program changed. Its owner: the
 *  pane goes read-only when another device has the chat now, and is editable again when this one
 *  has. Its messages (a rename of a note it links to rewrote a link in one): a quiet chat takes
 *  them, because its next save writes its own text over the body and would put the old link back. A
 *  chat that is running, or has a save pending, keeps its own text (its save wins). */
export async function syncChatFromNote(chatId: ChatId): Promise<boolean> {
  const refused = () => useAgentStore.getState().chats[chatId]?.ownershipRefused === true;
  const quiet = () => {
    const chat = useAgentStore.getState().chats[chatId];
    // a read-only chat has no turn or save of its own to protect
    return !!chat && (refused() || (!isBusy(chat) && !persistence.saver().pending(chatId)));
  };
  if (!quiet()) return false;
  // a peek: nothing is recorded as adopted until the pane has taken the text
  const { markdown, readOnly } = await persistence.history.peek(chatId);
  // the chat may have started a turn or a save while the note was read: then it wins
  if (!quiet()) return false;
  const doc = parseChatNote(markdown);
  if (readOnly === true) {
    makeReadOnly(chatId);
    followOwner(chatId, doc);
  } else if (readOnly === false && refused()) {
    void import("./remote-chat").then((m) => m.stopFollow(chatId));
    adoptOwnedNote(chatId, markdown);
    return true;
  }
  const disk = noteStateFromDoc(doc);
  const note = useAgentStore.getState().notes[chatId];
  // a message whose save failed is only in the pane: the disk's text would drop it
  if (unsaved.of(chatId).some((t) => !t.inSave && holdsMessage(note, t.messageId))) return false;
  if (!note || JSON.stringify(disk.messages) === JSON.stringify(savedMessages(note))) return false;
  useAgentStore.setState((s) =>
    s.notes[chatId]
      ? {
          notes: {
            ...s.notes,
            [chatId]: { ...s.notes[chatId]!, messages: disk.messages, steers: [] },
          },
        }
      : s,
  );
  dropWritten(chatId, markdown);
  // the pane holds that text now (no await since the check): tell Rust, the baseline of its next
  // carry. It arrives late if a turn started meanwhile, which can only make that carry's proof
  // fail (the pane's text stands), never retarget a wrong link.
  void persistence.history
    .adopt(chatId, markdown)
    .catch((e) => logger.warn("agent", `could not record the adopted chat note: ${String(e)}`));
  return true;
}

/** `syncChatFromNote` for a chat whose owner may have changed, where a note that cannot be read
 *  changes nothing. */
export async function refreshOwnership(chatId: ChatId): Promise<void> {
  await syncChatFromNote(chatId).catch((e: unknown) =>
    logger.warn("agent", `could not read the chat note again: ${classifyStartError(e).kind}`),
  );
}

/** Show a title Rust applied to the note: the tab title and the note's flags, with no focus
 *  change. A chat that is not open in the pane changes nothing here (its note is the truth). */
function adoptTitleSummary(chatId: ChatId, summary: ChatSummary) {
  adoptSummary(summary);
  useAgentStore.setState((s) => {
    const current = s.chats[chatId];
    const applied = current && applyTitleSummary(current, s.notes[chatId], summary);
    if (!applied) return s;
    return {
      chats: { ...s.chats, [chatId]: applied.chat },
      notes: applied.note ? { ...s.notes, [chatId]: applied.note } : s.notes,
    };
  });
}

/** History "Regenerate title" for any chat, open or not (`hint`: the user's guidance, from
 *  `/regenerate-title <hint>`; `null` none). An open chat's pending save is flushed
 *  first (the note is the input, and a stale save must not race the title); the result is adopted
 *  live. Never throws for a refusal: the outcome says why. */
export async function regenerateChatTitle(
  chatId: ChatId,
  hint: string | null = null,
): Promise<RegenerateOutcome> {
  await persistence.saver().flush(chatId);
  const backendId = useAgentStore.getState().chats[chatId]?.backendId;
  try {
    const outcome = await persistence.history.regenerateTitle(
      chatId,
      titleModelSetting(backendId ?? backendOrDefault(null).id),
      hint,
    );
    if (outcome.status === "done") adoptTitleSummary(chatId, outcome.summary);
    // an ownership refusal may also come back as a refusal outcome: take the pane read-only too
    else if (outcome.status === "refused" && isOwnershipRefusal(String(outcome.reason)))
      applyOwnershipRefusal(chatId);
    return outcome;
  } catch (e) {
    // the command refuses a chat owned by another device with the shared message: the pane
    // must stop here before the slash command turns the throw into a plain notice
    if (isOwnershipRefusal(classifyStartError(e).message) || isOwnershipRefusal(String(e))) {
      applyOwnershipRefusal(chatId);
    }
    throw e;
  }
}

// ---------------------------------------------------------------------------------------------
// The backend of a chat nothing has happened in

/** Chats whose backend the user picked (the new-chat picker): a later re-resolution leaves them. */
const pickedBackend = new Set<ChatId>();

/** A branched chat keeps what makes it a branch (its parent, the branch point)
 *  when its note starts over for another backend. */
function keepBranch(fresh: NoteState, old: NoteState): NoteState {
  const { parentId, branchMessage, branchedAt } = old.meta;
  if (!parentId) return fresh;
  return {
    ...fresh,
    meta: {
      ...fresh.meta,
      parentId,
      ...(branchMessage ? { branchMessage } : {}),
      ...(branchedAt !== undefined ? { branchedAt } : {}),
    },
    extraFrontmatter: old.extraFrontmatter,
  };
}

/** The transcript of a chat whose note was gone is saved again. The note may be back meanwhile (a
 *  sync, a Git checkout): then the chat goes on in it under the owner it names. */
async function saveAsNewNote(chatId: ChatId) {
  const back = await persistence.history.peek(chatId).catch(() => null);
  const s = useAgentStore.getState();
  if (!s.chats[chatId] || s.chats[chatId]!.noteMissing) return;
  if (back?.readOnly === true) {
    makeReadOnly(chatId);
    followOwner(chatId, parseChatNote(back.markdown));
    return;
  }
  if (back?.readOnly === false) {
    const { owner, ownerEpoch } = parseChatNote(back.markdown).meta;
    const note = s.notes[chatId]!;
    useAgentStore.setState({
      notes: { ...s.notes, [chatId]: { ...note, meta: { ...note.meta, owner, ownerEpoch } } },
    });
  }
  persistence.saver().reopen(chatId);
  scheduleSave(chatId);
}

/** The parent chats' summaries for the surfaces that draw relatives: what the pane lists now. */
export function refreshChatFamily(): Promise<void> {
  return useChatFamilyStore.getState().refresh(() =>
    persistence.history.list({
      projectPath: null,
      includeArchived: true,
      all: true,
      query: null,
    }),
  );
}

/** Gives an untouched chat another backend: its note and model choice start over. */
function applyChatBackend(chatId: ChatId, backendId: string) {
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat || chat.backendId === backendId) return;
  // a draft does not lock the backend: only a started chat does
  if (hasChatStarted(chat)) return;
  useAgentStore.setState((s) => {
    const note = s.notes[chatId];
    return {
      ...withChat(s, chatId, { ...chat, backendId }),
      notes: note
        ? {
            ...s.notes,
            [chatId]: keepBranch(
              newNoteState(chatId, chat.projectPath, note.meta.createdAt, backendId),
              note,
            ),
          }
        : s.notes,
      chatModels: omitKey(s.chatModels, chatId),
    };
  });
}

/** The default backend was resolved before detection finished (or a backend came or went): the
 *  untouched chats the user did not pick for take the resolution for their project now. Content
 *  never moves. */
export function reresolveUntouchedChats() {
  const { order, chats, drafts } = useAgentStore.getState();
  const setting = useSettingsStore.getState().settings["agent.default-backend"];
  const backends = listBackends();
  const usable = useBackendUsability.getState().usable;
  for (const id of order) {
    const chat = chats[id];
    if (chat && !pickedBackend.has(id) && isUntouchedChat(chat, drafts[id])) {
      const target = resolveNewChatBackend(
        null,
        projectAgentOf(chat.projectPath),
        setting,
        backends,
        usable,
      );
      applyChatBackend(id, target);
    }
  }
}

// ---------------------------------------------------------------------------------------------
// Store

export const useAgentStore = create<AgentState>((set, get) => {
  /** Answers an open card (permission or question) of the active chat. A refusal means it was
   *  already resolved elsewhere (cancelled by the CLI): the event clears the card, the error is
   *  shown. */
  async function answerOpenRequest(
    requestId: string,
    call: (client: AgentClient, chatId: ChatId) => Promise<void>,
  ): Promise<void> {
    const chatId = get().activeChatId;
    if (!chatId) return;
    try {
      const { client } = await ensureRuntime();
      await call(client, chatId);
    } catch (e) {
      const { message: m } = classifyStartError(e);
      if (isOwnershipRefusal(m)) applyOwnershipRefusal(chatId);
      // a card that closed meanwhile (resolved elsewhere) has nothing left to explain
      set((s) =>
        s.chats[chatId] && isRequestOpen(s.chats[chatId]!, requestId)
          ? withChat(s, chatId, {
              ...s.chats[chatId]!,
              error: {
                kind: "unknown",
                message: m,
                retryable: false,
                answering: requestId,
                at: Date.now(),
              },
            })
          : s,
      );
    }
  }

  /** Writes the user card and talks to the backend; the caller checked the chat is free.
   *  `replay`: start a fresh session seeded with the note's text (the CLI lost the old one).
   *  `steer`: the chat is mid-turn; the card joins that turn's timeline and the message goes into
   *  the running turn. `queue`: the chat is mid-turn and the message (this id) is written as a
   *  plain line the CLI takes at its next tool call: no card yet, the receipt places it. */
  async function deliver(
    chatId: ChatId,
    text: string,
    context: ContextRef[],
    opts: {
      replay?: boolean;
      steer?: boolean;
      queue?: string;
      /** Its files were taken for the chat's model when it was queued (`PendingText.accepted`). */
      accepted?: boolean;
      /** The message as it was typed, for the composer to show again (default: text and refs). */
      draft?: SentDraft;
      /** The message this one is sent instead of: the same text, which is never two (Retry, a
       *  replay). */
      replaces?: MessageId;
    } = {},
  ) {
    const before = get().chats[chatId];
    if (!before) return;
    if (before.ownershipRefused) {
      set((s) =>
        s.chats[chatId]
          ? withChat(s, chatId, {
              ...s.chats[chatId]!,
              localNotice: CHAT_OWNERSHIP_REFUSED_NOTICE,
            })
          : s,
      );
      if (opts.queue) dropChip(chatId);
      if (!opts.replaces) returnToDraft(chatId, opts.draft ?? draftOf({ text, context }));
      return;
    }
    const live = before.session !== null && before.state !== "ended" && before.state !== "error";
    const messageId = opts.queue ?? newId();
    const resumeSessionId = opts.replay
      ? null
      : (before.session?.sessionId ?? before.resumeSessionId);
    const now = Date.now();
    // a queued line has no card yet: the receipt places it (`message-received`)
    if (!opts.queue)
      set((s) => {
        const msg = { messageId, text, context };
        const chat = opts.steer
          ? appendSteer(s.chats[chatId]!, msg, now)
          : appendUserTurn(s.chats[chatId]!, msg, now, live);
        const note = s.notes[chatId];
        const record = opts.steer ? recordSteer : recordSend;
        return {
          ...withChat(s, chatId, chat),
          notes: note ? { ...s.notes, [chatId]: record(note, { ...msg, ts: now }) } : s.notes,
          resuming: { ...s.resuming, [chatId]: !live && resumeSessionId !== null },
        };
      });
    const flight: Sending = {
      chatId,
      dropped: false,
      taken: false,
      stopMissed: false,
      ended: null,
    };
    sending.set(messageId, flight);
    const replaced = opts.replaces && unsaved.resend(chatId, opts.replaces, messageId);
    const draft = (replaced && replaced.draft) || opts.draft || draftOf({ text, context });
    // (a queued line is the chip's, and a replaced message without an entry is in the saved note)
    const entry =
      replaced ||
      (!opts.queue && !opts.replaces ? unsaved.add(chatId, messageId, draft) : undefined);
    // where the text stands among the others, for a save may take its entry before a Stop
    const at = entry?.at ?? unsaved.place();
    // the note has it at once, marked `unsent` until the backend takes it
    if (!opts.queue) scheduleSave(chatId);
    // one line per await: a send that never reaches the backend is told from the log alone
    const began = performance.now();
    // Stop came while this send waited, or its chat was left: it is not sent (the pane was settled
    // by whoever ended it)
    const stopped = () => flight.ended !== null || !get().chats[chatId];
    // a stopped or closed send ends here; a queued line goes back to waiting in Writer
    const bail = () => {
      lap("stopped, not sent");
      if (!get().chats[chatId]) return;
      if (opts.queue) revertLine(chatId, messageId);
      // the steer card was shown as sent: it says it was not, as when the backend refuses it
      if (opts.steer) {
        dropped(chatId, [messageId]);
        // the user stopped it: the card and its Retry have it until the chat is closed or moves
        if (flight.ended === "stopped") unsend(chatId, messageId, draft, at);
      }
    };
    const lap = (what: string) =>
      logger.log(
        "info",
        "agent-send",
        `send ${shortId(chatId)}: ${what} +${Math.round(performance.now() - began)}ms`,
      );
    lap(
      `start (live=${live}, resume=${resumeSessionId !== null}, ${opts.steer ? "steer" : opts.queue ? "queue" : opts.replay ? "replay" : "send"})`,
    );
    try {
      // The open note is on disk before the message goes out: the lines of a selection ref (and
      // the path the agent reads) then match what a later Read sees (spec 5). A failed save
      // never blocks the send.
      await saveActiveNoteBeforeSend();
      lap("note saved");
      if (stopped()) return bail();
      const { client } = await ensureRuntime();
      lap("runtime ready");
      if (stopped()) return bail();
      // a live switch resolves the model then calls `setModel`: this prompt waits for that, so it
      // cannot go out on the model the switch replaced
      await waitForModelChange(chatId);
      lap("model change settled");
      if (stopped()) return bail();
      if (!live) {
        const settings = agentSettingsFrom(
          useSettingsStore.getState().settings,
          backendOrDefault(before.backendId),
        );
        const chosen = { ...settings, ...get().chatModels[chatId] };
        // a blank model of a live backend becomes its first enabled one, before the start
        const resolved = await resolveStartModel(backendOrDefault(before.backendId), chosen);
        lap("model resolved");
        if (stopped()) return bail();
        await client.start({
          chatId,
          projectPath: before.projectPath,
          backend: before.backendId,
          resumeSessionId,
          settings: {
            ...settings,
            permissionMode: get().modes[chatId] ?? settings.permissionMode,
            model: resolved.model,
            effort: resolved.effort as AgentSettings["effort"],
          },
          appendSystemPrompt: null,
        });
        lap("process started");
        if (stopped()) {
          // closed while it started: the session the start made has no tab to serve
          if (!get().chats[chatId]) void client.close({ chatId }).catch(() => {});
          return bail();
        }
      }
      const { refs, prompt, tabsBlock } = await composePrompt(
        before,
        text,
        context,
        opts.replay === true,
      );
      lap("refs resolved");
      if (stopped()) return bail();
      let sendText = prompt;
      if (tabsBlock === null) lastOpenTabsSent.delete(chatId);
      if (opts.replay) {
        const seed = await persistence.history.replay(chatId);
        sendText = `${seed.text}\n\n${sendText}`;
      }
      const accepted = opts.accepted === true;
      const message = { chatId, messageId, text: sendText, context: refs, accepted };
      if (stopped()) return bail();
      lap("calling the backend");
      const reply = opts.steer
        ? await client.steer(message)
        : opts.queue
          ? await client.queue(message)
          : await client.send(message);
      dropped(chatId, reply.dropped);
      if (flight.dropped) {
        lap("backend dropped the message");
        return;
      }
      lap("backend took the message");
      flight.taken = true;
      if (opts.queue)
        set((s) => {
          const line = s.written[messageId];
          return line ? { written: { ...s.written, [messageId]: { ...line, accepted: true } } } : s;
        });
      updateNote(chatId, (note) => markDelivered(note, messageId));
      // a tab closed and reopened meanwhile read the message as not sent
      set((s) => {
        const chat = s.chats[chatId];
        if (!chat || chat.opening) return s;
        const taken = markTaken(chat, messageId);
        return taken === chat ? s : withChat(s, chatId, taken);
      });
      if (tabsBlock !== null && sendText.includes(tabsBlock))
        lastOpenTabsSent.set(chatId, tabsBlock);
      repeatStop(messageId, flight);
    } catch (e) {
      const { kind, message } = classifyStartError(e);
      lap(`failed (${kind})`);
      if (stopped()) return bail();
      if (isOwnershipRefusal(message)) {
        if (opts.queue) revertLine(chatId, messageId);
        applyOwnershipRefusal(chatId);
        return;
      }
      if (opts.queue) {
        // the running turn is fine: the message goes back to waiting in Writer
        revertLine(chatId, messageId);
        return;
      }
      if (isHandoffInProgress(message)) {
        // the chat is on its way to a server and takes no message: this one was never sent
        set((s) => {
          const chat = takeBackMessage(s.chats[chatId]!, messageId);
          return {
            // (the turn a steer was for still runs)
            ...withChat(s, chatId, {
              ...chat,
              ...(opts.steer ? {} : { state: "idle" as const }),
              localNotice: CHAT_MOVING_NOTICE,
            }),
          };
        });
        // also when a save wrote it meanwhile: the next one takes it out of the note again
        unsaved.take(chatId, (t) => t.messageId === messageId);
        returnToDraft(chatId, draft);
        unrecord(chatId, messageId);
        return;
      }
      if (!opts.replay && !live && resumeSessionId !== null && isSessionMissing(message)) {
        await recoverMissingSession(chatId);
        return;
      }
      set((s) =>
        s.chats[chatId]
          ? withChat(s, chatId, failSend(s.chats[chatId]!, message, kind, Date.now()))
          : s,
      );
    } finally {
      sending.delete(messageId);
      // a send that failed or was stopped keeps its message in the note, still marked `unsent`
      if (get().chats[chatId]) scheduleSave(chatId);
      forgetClosed(chatId);
    }
  }

  /** Changes a chat's note, its tab open or just closed, and saves it. */
  function updateNote(chatId: ChatId, f: (note: NoteState) => NoteState) {
    const open = loadedChat(chatId) && get().notes[chatId];
    const entry = open ? undefined : closed.get(chatId);
    if (open) set((s) => ({ notes: { ...s.notes, [chatId]: f(s.notes[chatId]!) } }));
    else if (entry) entry.note = f(entry.note);
    else return;
    scheduleSave(chatId);
  }

  /** The backend will never write these messages (`HandOff.dropped`): the one thing that follows,
   *  whichever command said so. An open chat hears it as the event a later drop would send. */
  function dropped(chatId: ChatId, ids: readonly MessageId[]) {
    if (ids.length === 0) return;
    const chat = loadedChat(chatId);
    if (chat) {
      get().ingest(
        chatId,
        ids.map((messageId) => ({ type: "steer-undelivered", messageId }) as AgentEvent),
        chat.lastSeq,
      );
      return;
    }
    for (const id of ids) {
      const flight = sending.get(id);
      if (flight) flight.dropped = true;
      updateNote(chatId, (note) => markUndelivered(note, id));
    }
  }

  /** A Stop found nothing while this message was on its way, and the backend then took it: stop
   *  again, unless a later message is the chat's turn by now. */
  function repeatStop(messageId: MessageId, flight: Sending) {
    if (!flight.taken || !flight.stopMissed) return;
    const { chatId } = flight;
    const chat = get().chats[chatId];
    if (!chat || chat.turns[chat.turns.length - 1]?.user?.messageId !== messageId) return;
    flight.stopMissed = false;
    set((s) => withChat(s, chatId, reopenStopped(s.chats[chatId]!)));
    void cancelTurn(chatId);
  }

  /** Asks the backend to stop the chat's turn and settles what the pane shows with its answer. */
  async function cancelTurn(chatId: ChatId): Promise<boolean | null> {
    try {
      const { client } = await ensureRuntime();
      const reply = await client.cancel({ chatId });
      logger.log(
        "info",
        "agent-send",
        `stop ${shortId(chatId)}: backend found a turn: ${reply.stopped}, dropped ${reply.dropped.length}`,
      );
      dropped(chatId, reply.dropped);
      if (!reply.stopped) set((s) => settleStopWithNothing(s, chatId));
      return reply.stopped;
    } catch (e) {
      const { kind, message } = classifyStartError(e);
      logger.log("info", "agent-send", `stop ${shortId(chatId)}: failed (${kind})`);
      set((s) => {
        if (!s.chats[chatId]) return s;
        // a turn the backend never took is "Not sent", whatever the stop answered
        // (a delivered one whose cancel failed keeps running, Stop and the error shown)
        const settled = settleStopWithNothing(s, chatId);
        const after = (settled.chats ?? s.chats)[chatId]!;
        if (after.state === "error") return settled;
        // the state the settle left (a turn with events is still running: Stop stays available)
        return withChat(s, chatId, {
          ...s.chats[chatId]!,
          state: after.state === "cancelling" ? "idle" : after.state,
          error: { kind: "unknown", message, retryable: true, at: Date.now() },
        });
      });
      return null;
    }
  }

  /** The CLI no longer has this chat's session: forget the failed exchange and send the same
   *  message to a new session, prefixed with the capped replay of the note (spec section 9). */
  async function recoverMissingSession(chatId: ChatId) {
    const chat = get().chats[chatId];
    const last = chat?.turns[chat.turns.length - 1];
    if (!chat || !last?.user) return;
    const { text, context, messageId } = last.user;
    // what was sent into the exchange goes with it: only its first message is sent again
    const sentInto = last.blocks.flatMap((b) => (b.kind === "steer" ? [b.message] : []));
    const texts = sentInto.map((m) => {
      const [entry] = unsaved.take(chatId, (t) => t.messageId === m.messageId);
      return entry?.draft ?? draftOf(m);
    });
    set((s) => {
      const c = s.chats[chatId]!;
      const now = s.notes[chatId];
      const note = now && sentInto.reduce((n, m) => unrecordSend(n, m.messageId), now);
      return {
        ...withChat(s, chatId, {
          ...c,
          turns: c.turns.slice(0, -1),
          error: null,
          state: "idle",
          session: null,
          resumeSessionId: null,
        }),
        notes: note ? { ...s.notes, [chatId]: dropLastExchange(note) } : s.notes,
        resuming: { ...s.resuming, [chatId]: false },
      };
    });
    for (const sent of texts.reverse()) returnToDraft(chatId, sent);
    await deliver(chatId, text, context, { replay: true, replaces: messageId });
  }

  // ---- messages sent while a turn runs (Enter): the chip, and the line written to the CLI ----

  /** The chip, and the written line behind it (when `id` names one): gone. */
  function dropChip(chatId: ChatId) {
    set((s) => {
      const { [chatId]: chip, ...queued } = s.queued;
      if (!chip) return s;
      return { queued, written: chip.id === null ? s.written : omitKey(s.written, chip.id) };
    });
  }

  /** A written line the CLI no longer holds (its write failed, it was lost or stopped): the chip
   *  waits in Writer again, and goes out as an ordinary message once the chat is idle. A line that
   *  is not the chip's any more (a later message is) goes back to the composer. */
  function revertLine(chatId: ChatId, messageId: string) {
    const line = get().written[messageId];
    const chip = get().queued[chatId];
    set((s) => ({
      written: omitKey(s.written, messageId),
      queued:
        chip?.id === messageId ? withHeld(s.queued, chatId, messagesOf(chip, line)) : s.queued,
    }));
    if (line && chip?.id !== messageId) returnToDraft(chatId, draftOf(line));
    flushHeld(chatId);
  }

  /** The first message of the chip held in Writer, taken off it. */
  function takeHeld(chatId: ChatId): PendingText | null {
    const chip = get().queued[chatId];
    if (!chip || chip.id !== null) return null;
    const [first, ...rest] = messagesOf(chip);
    set((s) => ({ queued: withHeld(s.queued, chatId, rest) }));
    return first ?? null;
  }

  /** The chip held in Writer goes out as an ordinary message once the chat is idle: one message a
   *  turn, where it is more than one. */
  function flushHeld(chatId: ChatId) {
    if (get().chats[chatId]?.state !== "idle") return;
    const next = takeHeld(chatId);
    if (next) void deliver(chatId, next.text, next.context, { accepted: next.accepted });
  }

  async function unqueueLine(chatId: ChatId, messageId: string): Promise<boolean> {
    const { client } = await ensureRuntime();
    return client.unqueue({ chatId, messageId });
  }

  /** Writes the message to the CLI now and shows it, and `tail` behind it, as the chip until the
   *  receipt. */
  async function writeLine(chatId: ChatId, line: PendingText, tail: PendingText[] = []) {
    const id = newId();
    set((s) => ({
      queued: { ...s.queued, [chatId]: writtenChip(id, line, tail) },
      written: { ...s.written, [id]: { ...line, chatId } },
    }));
    await deliver(chatId, line.text, line.context, { queue: id, accepted: line.accepted });
  }

  /** Bumped by every removal of the chip: a merge started before it must not write anything. */
  const removals = new Map<ChatId, number>();

  /** One chip operation at a time per chat: a second Enter waits for the answer of the first. */
  const { run: inOrder } = keyedQueue<ChatId>();

  /** Enter while a turn runs (or a message already waits). Several messages become one, unless both
   *  bring files (`queued-message.ts`; the later one then waits until the CLI took the first): the chip
   *  shows the merged text at once (`appendTail`), then `reconcileLine` takes the line still
   *  waiting in the CLI back and writes it again joined; one the CLI took in the meantime stays
   *  what it is (its card) and the new text waits as its own chip. */
  function queueMessage(
    chatId: ChatId,
    text: string,
    context: ContextRef[],
    draft: SentDraft,
  ): Promise<void> {
    const gen = removals.get(chatId) ?? 0;
    if (get().queued[chatId]?.id) {
      appendTail(chatId, { text, context });
      return inOrder(chatId, () => reconcileLine(chatId, gen));
    }
    // nothing shows it until its turn comes
    const waiting = unsaved.add(chatId, null, draft);
    return inOrder(chatId, async () => {
      // the composer has it again: the chat went away meanwhile
      if (unsaved.take(chatId, (t) => t === waiting).length === 0) return;
      const chat = get().chats[chatId];
      const chip = get().queued[chatId];
      if (!chat) return;
      // the composer let its files through for the model of now (`useModelRefusal`)
      const held: PendingText = { text, context, accepted: true };
      if (chip?.id === null) {
        // held in Writer (the chat was starting or stopping): the same merge as ever
        appendTail(chatId, held);
      } else if (chip) {
        appendTail(chatId, { text, context });
        await reconcileLine(chatId, gen);
      } else if (canSteer(chat)) await writeLine(chatId, { text, context });
      else if (isBusy(chat)) {
        set((s) => ({ queued: withHeld(s.queued, chatId, [held]) }));
      } else await deliver(chatId, text, context, { draft });
    });
  }

  /** The chip shows `more` after its text right now, before the CLI has been asked anything. */
  function appendTail(chatId: ChatId, more: PendingText) {
    set((s) => {
      const chip = s.queued[chatId];
      return chip ? { queued: { ...s.queued, [chatId]: withMore(chip, more) } } : s;
    });
  }

  /** Writes what the chip shows but the CLI does not have yet. The line waiting there is taken
   *  back first: gone, the whole text is written as one line; already taken (its receipt is on
   *  its way), it keeps its own card and only the tail is written, as the new chip. A tail that is no
   *  part of that line waits for its receipt. The chip never shows less than what will be
   *  delivered. */
  async function reconcileLine(chatId: ChatId, gen: number) {
    const chip = get().queued[chatId];
    if (!chip?.tail || chip.id === null || (removals.get(chatId) ?? 0) !== gen) return;
    const id = chip.id;
    const line = get().written[id];
    if (line && !fitsBehind(line, chip.tail)) {
      // the composer let their files through for the model of now (`useModelRefusal`)
      const tail = chip.tail.map((m) => ({ ...m, accepted: true }));
      set((s) => ({ queued: { ...s.queued, [chatId]: { ...chip, tail } } }));
      return;
    }
    let gone = false;
    try {
      gone = await unqueueLine(chatId, id);
    } catch {
      // no answer: it stays where it is, the tail waits on its own
    }
    // the receipt may have come while waiting: the chip is then the tail alone, held in Writer
    const now = get().queued[chatId];
    if (!now || now.id !== id || !now.tail) return;
    if ((removals.get(chatId) ?? 0) !== gen) {
      // the user removed the chip meanwhile: nothing is written or shown again; a line the CLI
      // gave up is gone for good, one it took keeps its card (the removal settles the chip)
      if (gone) dropChip(chatId);
      return;
    }
    const held = get().written[id];
    if (gone) set((s) => ({ written: omitKey(s.written, id) }));
    const next = nextLine(held ?? now, now.tail, gone);
    if (next) await writeLine(chatId, next.line, next.tail);
  }

  return {
    chats: {},
    order: [],
    activeChatId: null,
    drafts: {},
    queued: {},
    written: {},
    modes: {},
    chatModels: {},
    modelPending: {},
    notes: {},
    resuming: {},
    movingToServer: {},
    historyError: null,
    branching: null,
    skills: {},
    cliCatalog: null,
    view: "chat",
    backend: "tauri",
    binaries: {},
    currentProjectPath: null,
    focusComposerTick: 0,
    newProjectDialog: { open: false, folder: null },

    openPane: () => {
      if (get().order.length === 0) get().newChat();
      set((s) => ({ view: "chat", focusComposerTick: s.focusComposerTick + 1 }));
      usePaneStore.getState().setOpen(true);
    },
    closePane: () => usePaneStore.getState().setOpen(false),
    togglePane: () => (usePaneStore.getState().open ? get().closePane() : get().openPane()),
    setView: (view) => set({ view }),
    setBackend: (backend) => {
      if (get().backend === backend) return;
      teardownRuntime();
      set({
        backend,
        chats: {},
        order: [],
        activeChatId: null,
        queued: {},
        written: {},
        drafts: {},
        modes: {},
        chatModels: {},
        modelPending: {},
        notes: {},
        resuming: {},
        skills: {},
        cliCatalog: null,
        binaries: {},
      });
      get().newChat();
    },

    retargetUnstartedChat: (chatId, path) => {
      const chat = get().chats[chatId];
      if (!chat || hasChatStarted(chat)) return false;
      const target = resolveNewChatBackend(
        null,
        projectAgentOf(path),
        useSettingsStore.getState().settings["agent.default-backend"],
        listBackends(),
        useBackendUsability.getState().usable,
      );
      const switchBackend = !pickedBackend.has(chatId) && target !== chat.backendId;
      set((s) => {
        const note = s.notes[chatId];
        return {
          chats: {
            ...s.chats,
            [chatId]: {
              ...chat,
              projectPath: path,
              ...(switchBackend ? { backendId: target } : {}),
            },
          },
          notes: note
            ? {
                ...s.notes,
                [chatId]: switchBackend
                  ? keepBranch(newNoteState(chatId, path, note.meta.createdAt, target), note)
                  : { ...note, meta: { ...note.meta, projectPath: path } },
              }
            : s.notes,
          chatModels: switchBackend ? omitKey(s.chatModels, chatId) : s.chatModels,
          view: "chat",
          focusComposerTick: s.focusComposerTick + 1,
        };
      });
      return true;
    },

    newChat: (projectPath, wantedBackend) => {
      // Switching project while the active chat is untouched reuses it instead of stacking
      // another empty "New chat": only its project changes (nothing to carry over). A plain
      // new chat (no project given) always adds a tab.
      const activeId = get().activeChatId;
      const active = activeId ? get().chats[activeId] : undefined;
      if (
        projectPath !== undefined &&
        !wantedBackend &&
        active &&
        isUntouchedChat(active, get().drafts[active.chatId])
      ) {
        get().retargetUnstartedChat(active.chatId, projectPath ?? defaultProjectPath());
        return active.chatId;
      }
      const targetProject = projectPath ?? defaultProjectPath();
      const chatId = newId();
      const backendId = resolveNewChatBackend(
        wantedBackend,
        projectAgentOf(targetProject),
        useSettingsStore.getState().settings["agent.default-backend"],
        listBackends(),
        useBackendUsability.getState().usable,
      );
      if (wantedBackend) pickedBackend.add(chatId);
      const chat = createChat(chatId, {
        projectPath: targetProject,
        backendId,
      });
      set((s) => ({
        chats: { ...s.chats, [chatId]: chat },
        notes: {
          ...s.notes,
          [chatId]: newNoteState(chatId, chat.projectPath, Date.now(), backendId),
        },
        order: [...s.order, chatId],
        activeChatId: chatId,
        view: "chat",
        focusComposerTick: s.focusComposerTick + 1,
      }));
      return chatId;
    },
    closeChat: (chatId) => {
      const chat = get().chats[chatId];
      if (!chat) return;
      void import("./remote-chat").then((m) => m.stopFollow(chatId));
      releaseBranchLoad(chatId);
      endSends(chatId, "left");
      // the answers of a send in flight and of the close still have this note to write to
      const note = get().notes[chatId];
      // (a tab still loading holds a placeholder: the entry of the tab closed before it stands)
      const kept = chat.opening ? closed.get(chatId) : undefined;
      const entry: Closed | null =
        kept ??
        (note
          ? {
              root: useWorkspaceStore.getState().root,
              chat,
              note,
              model: get().chatModels[chatId]?.model,
              closing: false,
            }
          : null);
      if (entry) closed.set(chatId, entry);
      // (a chat that sent a message has a backend session even when no event ever came back)
      // (a chat still loading has no turns, yet its send may have started a session)
      if (hasChatStarted(chat) || chat.opening) {
        if (entry) entry.closing = true;
        void ensureRuntime()
          .then((r) => r.client.close({ chatId }))
          .then((reply) => dropped(chatId, reply.dropped))
          .catch(() => {})
          .finally(() => {
            if (entry) entry.closing = false;
            forgetClosed(chatId);
          });
      }
      runtime?.pump.forget(chatId);
      useCardAnswers.getState().forgetChat(chatId);
      void persistence.saver().flush(chatId);
      // what is in no note waits for the tab to be opened again (a chat that never started is in no
      // list to open it from: the user closed its draft with it)
      if (hasChatStarted(chat)) putTextsAside(chatId);
      set((s) => {
        const order = s.order.filter((id) => id !== chatId);
        const { [chatId]: _c, ...chats } = s.chats;
        const { [chatId]: _d, ...drafts } = s.drafts;
        const { [chatId]: _m, ...modes } = s.modes;
        const { [chatId]: _cm, ...chatModels } = s.chatModels;
        const { [chatId]: _mp, ...modelPending } = s.modelPending;
        const { [chatId]: _n, ...notes } = s.notes;
        const { [chatId]: _r, ...resuming } = s.resuming;
        const idx = s.order.indexOf(chatId);
        const activeChatId =
          s.activeChatId === chatId
            ? (order[Math.min(idx, order.length - 1)] ?? null)
            : s.activeChatId;
        return {
          chats,
          order,
          drafts,
          modes,
          chatModels,
          modelPending,
          notes,
          resuming,
          activeChatId,
        };
      });
      forgetClosed(chatId);
      if (get().order.length === 0) get().newChat();
    },
    discardDeletedChat: (chatId) => {
      // a tab closed before left its note and its texts here
      closed.delete(chatId);
      persistence.saver().cancel(chatId);
      recallWaiting(chatId);
      unsaved.clear(chatId);
      const chat = get().chats[chatId];
      if (!chat) return;
      void import("./remote-chat").then((m) => m.stopFollow(chatId));
      releaseBranchLoad(chatId);
      endSends(chatId, "left");
      if (hasChatStarted(chat) || chat.opening) {
        void ensureRuntime()
          .then((r) => r.client.close({ chatId }))
          .catch(() => {});
      }
      runtime?.pump.forget(chatId);
      useCardAnswers.getState().forgetChat(chatId);
      set((s) => {
        const order = s.order.filter((id) => id !== chatId);
        const { [chatId]: _c, ...chats } = s.chats;
        const { [chatId]: _d, ...drafts } = s.drafts;
        const { [chatId]: _m, ...modes } = s.modes;
        const { [chatId]: _cm, ...chatModels } = s.chatModels;
        const { [chatId]: _mp, ...modelPending } = s.modelPending;
        const { [chatId]: _n, ...notes } = s.notes;
        const { [chatId]: _r, ...resuming } = s.resuming;
        const idx = s.order.indexOf(chatId);
        const activeChatId =
          s.activeChatId === chatId
            ? (order[Math.min(idx, order.length - 1)] ?? null)
            : s.activeChatId;
        return {
          chats,
          order,
          drafts,
          modes,
          chatModels,
          modelPending,
          notes,
          resuming,
          activeChatId,
        };
      });
      forgetClosed(chatId);
      if (get().order.length === 0) get().newChat();
    },
    saveMissingChatAsNewNote: (chatId) => {
      if (!get().notes[chatId] || !get().chats[chatId]) return;
      set((s) => {
        const current = s.chats[chatId]!;
        const currentNote = s.notes[chatId]!;
        return {
          chats: {
            ...s.chats,
            [chatId]: {
              ...current,
              // its session was closed when the note went missing: the next message starts one that
              // goes on from it
              session: null,
              resumeSessionId: current.session?.sessionId ?? current.resumeSessionId,
              noteMissing: false,
              saveError: null,
              localNotice: null,
              ...(current.state === "ended" ? { state: "idle" as const } : {}),
            },
          },
          notes: {
            ...s.notes,
            [chatId]: {
              ...currentNote,
              meta: { ...currentNote.meta, owner: null, ownerEpoch: null },
            },
          },
        };
      });
      void saveAsNewNote(chatId);
    },
    selectChat: (chatId) => {
      if (!get().chats[chatId]) return;
      // a switch to another tab is traced to its first paint (`open-trace.ts`)
      // (a chat still being opened keeps the trace of its first click)
      if (!get().chats[chatId]!.opening && (get().activeChatId !== chatId || get().view !== "chat"))
        beginOpenTrace(chatId, "switch");
      set((s) => ({
        activeChatId: chatId,
        view: "chat",
        focusComposerTick: s.focusComposerTick + 1,
      }));
      forgetClosed(chatId);
      markOpen(chatId, "store");
    },
    cycleChat: (delta) => {
      const { order, activeChatId } = get();
      if (order.length < 2 || !activeChatId) return;
      const i = order.indexOf(activeChatId);
      get().selectChat(order[(i + delta + order.length) % order.length]!);
    },
    setDraft: (chatId, patch) =>
      set((s) => {
        const next = { ...(s.drafts[chatId] ?? EMPTY_DRAFT), ...patch };
        // Refs follow the text: the one place a text change attaches or detaches a ref.
        if ("text" in patch) {
          const refs = reconcileRefs(next.text, next.mentions, next.parked ?? []);
          next.mentions = refs.mentions;
          next.parked = refs.parked;
        }
        return { drafts: { ...s.drafts, [chatId]: next } };
      }),

    addDraftImages: (chatId, refs) =>
      set((s) => {
        const draft = s.drafts[chatId] ?? EMPTY_DRAFT;
        const has = (r: ContextRef) =>
          draft.mentions.some(
            (m) => m.kind === r.kind && "path" in m && "path" in r && m.path === r.path,
          );
        const fresh = refs.filter((r) => !has(r));
        if (fresh.length === 0) return s;
        return {
          drafts: { ...s.drafts, [chatId]: { ...draft, mentions: [...draft.mentions, ...fresh] } },
        };
      }),

    sendMessage: async (rawText, opts = {}) => {
      const chatId = get().activeChatId;
      const chat = chatId ? get().chats[chatId] : null;
      const text = rawText.trim();
      if (!chatId || !chat || !text || isComposerDisabled(chat)) return;
      if (takesRemoteMessage(chat)) {
        const draft = { ...(get().drafts[chatId] ?? EMPTY_DRAFT), text: rawText };
        return (await import("./remote-send")).sendRemoteMessage(chatId, draft);
      }
      // a branched chat sends once its summary exists (the composer says so; this is the rule)
      const wait = useBranchLoadStore.getState().loads[chatId];
      if (wait?.status === "loading") return;
      // a failed wait does not linger once the user goes on without the summary
      if (wait) releaseBranchLoad(chatId);
      const writer = parseWriterCommand(text);
      if (writer) {
        // Writer's own command: runs here, never reaches Claude, adds no user turn or note entry.
        get().setDraft(chatId, { text: "", mentions: [], parked: [] });
        const notice = await writer.command.run({
          chatId,
          chat,
          args: writer.args,
          regenerateTitle: regenerateChatTitle,
          reloadSession: reloadChatSession,
        });
        // `null`: the command's own event shows the notice. A refusal applied while the command
        // ran (an ownership refusal) already set the shared read-only notice: it stands.
        if (notice !== null && !get().chats[chatId]?.ownershipRefused) {
          set((s) =>
            s.chats[chatId] ? withChat(s, chatId, { ...s.chats[chatId]!, localNotice: notice }) : s,
          );
        }
        return;
      }
      const draftNow = get().drafts[chatId] ?? EMPTY_DRAFT;
      const context = contextForSend(draftNow, text);
      if (selectionsOverCap(draftNow, text)) showSelectionLimitNotice();
      // Clear the draft now; the mentions and the selection flag are consumed, the active-note
      // choice persists.
      get().setDraft(chatId, { text: "", mentions: [], parked: [], removedSelections: [] });
      const draft: SentDraft = { ...draftNow, text };
      if (opts.steer && canSteer(chat)) {
        await deliver(chatId, text, context, { steer: true, draft });
        return;
      }
      // a message already waiting, or a turn that runs: the chip (see `queueMessage`)
      if (isBusy(chat) || get().queued[chatId]) {
        await queueMessage(chatId, text, context, draft);
        return;
      }
      await deliver(chatId, text, context, { draft });
    },
    sendNow: async (rawText) => {
      if (rawText.trim()) return get().sendMessage(rawText, { steer: true });
      const chatId = get().activeChatId;
      const chat = chatId ? get().chats[chatId] : null;
      const queued = chatId ? get().queued[chatId] : undefined;
      if (!chatId || !chat || !queued || !(canSteer(chat) || !isBusy(chat))) return;
      if (chat.remotePending) return;
      if (chat.ownershipRefused) {
        set((s) =>
          s.chats[chatId]
            ? withChat(s, chatId, {
                ...s.chats[chatId]!,
                localNotice: CHAT_OWNERSHIP_REFUSED_NOTICE,
              })
            : s,
        );
        return;
      }
      if (queued.id !== null) {
        // written to the CLI: take it back first; one the CLI already took is on its way anyway
        let gone = false;
        try {
          gone = await unqueueLine(chatId, queued.id);
        } catch {
          return;
        }
        if (!gone) return;
      }
      // what the chip holds now: more was added to it, or it was given back, while the CLI was asked
      const chip = get().queued[chatId];
      const now = get().chats[chatId];
      if (!now || !chip || chip.id !== queued.id) return;
      const line = chip.id === null ? undefined : get().written[chip.id];
      set((s) => ({
        queued: withHeld(s.queued, chatId, messagesOf(chip, line)),
        written: chip.id === null ? s.written : omitKey(s.written, chip.id),
      }));
      // each message of the chip goes into the running turn; without one, the first starts it and
      // the rest follows it
      let steer = canSteer(now);
      do {
        const next = takeHeld(chatId);
        if (!next) return;
        await deliver(chatId, next.text, next.context, { steer, accepted: next.accepted });
        const after = get().chats[chatId];
        steer = steer && after !== undefined && canSteer(after);
      } while (steer);
    },
    hideSessionChanges: (chatId) =>
      set((s) => {
        const chat = s.chats[chatId];
        if (!chat?.sessionChanges) return s;
        return withChat(s, chatId, {
          ...chat,
          sessionChanges: hideSessionChanges(chat.sessionChanges),
        });
      }),
    removeQueued: async (chatId) => {
      if (!get().queued[chatId]) return;
      // a removal wins over a merge in flight (`reconcileLine` checks it), and waits its turn
      removals.set(chatId, (removals.get(chatId) ?? 0) + 1);
      await inOrder(chatId, async () => {
        const chip = get().queued[chatId];
        if (!chip) return;
        if (chip.id !== null) {
          try {
            // false: the CLI took it already; its card follows with the receipt
            if (!(await unqueueLine(chatId, chip.id))) {
              // what the CLI took is what the chip keeps showing until then, nothing else
              const taken = get().written[chip.id];
              if (taken && get().queued[chatId]?.id === chip.id) {
                set((s) => ({
                  queued: {
                    ...s.queued,
                    [chatId]: { text: taken.text, context: taken.context, id: chip.id },
                  },
                }));
              }
              return;
            }
          } catch {
            return;
          }
        }
        if (get().queued[chatId]?.id === chip.id) dropChip(chatId);
      });
    },
    stop: async () => {
      const chatId = get().activeChatId;
      const chat = chatId ? get().chats[chatId] : null;
      if (
        !chatId ||
        !chat ||
        !canStop(chat, selectRemoteWaits(chatId)(useRemoteCards.getState())) ||
        chat.state === "cancelling"
      )
        return;
      if (chat.ownershipRefused) return (await import("./remote-chat")).stopRemoteChat(chatId);
      // an idle chat whose run goes on has no turn to mark as cancelling: the cancel alone stops
      // the run, and the session's count says when it is gone
      endSends(chatId, "stopped");
      // the sends in flight now: one the backend turns out to have taken after finding nothing to
      // stop is stopped again
      const inFlight = [...sending].filter(([, flight]) => flight.chatId === chatId);
      if (isBusy(chat)) set((s) => withChat(s, chatId, markCancelling(s.chats[chatId]!)));
      if ((await cancelTurn(chatId)) !== false) return;
      for (const [messageId, flight] of inFlight) {
        flight.stopMissed = true;
        repeatStop(messageId, flight);
      }
    },
    decidePermission: async (requestId, decision, persist, message, rules) => {
      await answerOpenRequest(requestId, (client, chatId) =>
        client.permission({ chatId, requestId, decision, persist, message, rules }),
      );
    },
    answerSecret: async (requestId, answer, name) =>
      onActiveChat((client, chatId) => client.answerSecret({ chatId, requestId, answer, name })),
    openSecretEntry: async (requestId, name) =>
      onActiveChat((client, chatId) => client.openSecretEntry({ chatId, requestId, name })),
    openSecretEntryWithValue: async (projectPath, suggestedName, value) => {
      try {
        const { client } = await ensureRuntime();
        await client.openSecretEntryWithValue({ projectPath, suggestedName, value });
        return null;
      } catch (e) {
        return secretErrorText(classifyStartError(e).message);
      }
    },
    answerSecretRun: async (requestId, answer, readOnly = []) =>
      onActiveChat((client, chatId) =>
        client.answerSecretRun({ chatId, requestId, answer, readOnly }),
      ),
    revokeChatAllow: async (allowId) =>
      onActiveChat((client, chatId) => client.revokeChatAllow({ chatId, allowId })),
    answerQuestion: async (requestId, answers) => {
      await answerOpenRequest(requestId, (client, chatId) =>
        client.answerQuestion({ chatId, requestId, answers }),
      );
    },
    reloadSession: async () => {
      const chatId = get().activeChatId;
      if (!chatId) return;
      const notice = await reloadChatSession(chatId);
      if (notice !== null) {
        set((s) =>
          s.chats[chatId] ? withChat(s, chatId, { ...s.chats[chatId]!, localNotice: notice }) : s,
        );
      }
    },
    setPermissionMode: async (mode) => {
      const chatId = get().activeChatId;
      if (!chatId) return;
      const chat = get().chats[chatId];
      if (chat?.session && chat.state !== "ended") {
        try {
          const { client } = await ensureRuntime();
          await client.setPermissionMode({ chatId, mode });
        } catch (e) {
          const { message } = classifyStartError(e);
          set((s) =>
            s.chats[chatId]
              ? withChat(s, chatId, {
                  ...s.chats[chatId]!,
                  error: { kind: "unknown", message, retryable: true, at: Date.now() },
                })
              : s,
          );
          return;
        }
      }
      set((s) => ({ modes: { ...s.modes, [chatId]: mode } }));
    },
    setChatModel: async (model, effort) => {
      const chatId = get().activeChatId;
      if (!chatId) return;
      const prev = get().chatModels[chatId];
      const chat = get().chats[chatId];
      const choice: ChatModelChoice = {
        model,
        effort:
          effort === undefined
            ? (prev?.effort ?? settingsEffortFor(chat?.backendId ?? ""))
            : effort,
      };
      const prevReported = chat?.reportedModel ?? null;
      const live = !!chat?.session && chat.state !== "ended";
      // Optimistic: the chip shows the selection at once; a live session confirms it later. The
      // CLI's earlier report described the old model: dropped, so it can never outvote the pick
      // (only a report arriving after it, a fallback, shows).
      set((s) => ({
        chatModels: { ...s.chatModels, [chatId]: choice },
        modelPending: live ? { ...s.modelPending, [chatId]: true } : s.modelPending,
        ...(s.chats[chatId]
          ? withChat(s, chatId, { ...s.chats[chatId]!, reportedModel: null })
          : {}),
      }));
      if (live) {
        const pending = (async (): Promise<boolean> => {
          try {
            const { client } = await ensureRuntime();
            // A blank model of a live backend is resolved by the one resolver before the live
            // switch too (A22), so it matches the next start: the first enabled model, skipping
            // the switched-off models and providers. Rust never picks a model.
            const resolved = await resolveStartModel(backendOrDefault(chat?.backendId), choice);
            // a newer selection owns the chat's choice now: leave it alone
            if (get().chatModels[chatId] !== choice) return false;
            await client.setModel({
              chatId,
              model: resolved.model,
              effort: resolved.effort as ChatModelChoice["effort"],
            });
            // the session runs this one from now on, whatever it said at its start
            set((s) => {
              const now = s.chats[chatId];
              if (!now?.session) return s;
              return withChat(s, chatId, {
                ...now,
                session: { ...now.session, model: resolved.model },
              });
            });
            return true;
          } catch (e) {
            const { message } = classifyStartError(e);
            set((s) => {
              // a newer selection owns the chat's choice now: leave it alone
              const superseded = s.chatModels[chatId] !== choice;
              const reverted = {
                chatModels: prev
                  ? { ...s.chatModels, [chatId]: prev }
                  : omitKey(s.chatModels, chatId),
                modelPending: omitKey(s.modelPending, chatId),
              };
              const error = {
                kind: "unknown",
                message,
                retryable: true,
                at: Date.now(),
              } as const;
              const chats = s.chats[chatId]
                ? withChat(s, chatId, {
                    ...s.chats[chatId]!,
                    error,
                    ...(superseded
                      ? {}
                      : { reportedModel: s.chats[chatId]!.reportedModel ?? prevReported }),
                  })
                : s;
              return superseded ? chats : { ...chats, ...reverted };
            });
            return false;
          }
        })();
        const settled = pending.then(() => undefined);
        modelChanges.set(chatId, settled);
        try {
          if (!(await pending)) return;
        } finally {
          if (modelChanges.get(chatId) === settled) modelChanges.delete(chatId);
        }
      }
      scheduleSave(chatId);
    },
    retry: async (steerId) => {
      const chatId = get().activeChatId;
      const chat = chatId ? get().chats[chatId] : null;
      // (a chat that takes no message keeps the one it shows)
      if (!chatId || !chat || takesNoMessage(chat)) return;
      const steer = steerId !== undefined && canSteer(chat);
      if (isBusy(chat) && !steer) return;
      const message =
        steerId === undefined
          ? [...chat.turns].reverse().find((t) => t.user)?.user
          : undeliveredSteer(chat, steerId);
      if (!message) return;
      const { messageId: id, text, context } = message;
      const note = get().notes[chatId];
      // a send the backend never took is in the note, marked: the new send replaces it, and its
      // card in the pane
      const recorded = isUnsent(note, id);
      // (a steer the user stopped is in no note: `deliver` takes its text over)
      if (steerId !== undefined && !recorded)
        unsaved.restore(chatId, id, draftOf({ text, context }));
      set((s) => {
        const now = s.chats[chatId]!;
        // (a steer leaves the turn, and an error that is not its own, to `deliver`)
        const open = steerId === undefined ? { ...now, error: null, state: "idle" as const } : now;
        return {
          ...withChat(
            s,
            chatId,
            recorded || steerId !== undefined ? takeBackMessage(open, id) : open,
          ),
          ...(note && recorded ? { notes: { ...s.notes, [chatId]: unrecordSend(note, id) } } : {}),
        };
      });
      await deliver(chatId, text, context, { steer, replaces: id });
    },
    detectBinary: async (backendId, override) => {
      const backend = backendOrDefault(backendId);
      try {
        const { client } = await ensureRuntime();
        const binary = await detectBackend(
          backend,
          override ?? agentSettingsFrom(useSettingsStore.getState().settings, backend).binaryPath,
          client,
        );
        set((s) => ({ binaries: { ...s.binaries, [backendId]: binary } }));
        return binary;
      } catch {
        set((s) => ({ binaries: { ...s.binaries, [backendId]: null } }));
        return null;
      }
    },
    setChatBackend: (chatId, backendId) => {
      pickedBackend.add(chatId);
      applyChatBackend(chatId, backendId);
    },
    openNewProjectDialog: (opts) =>
      set({ newProjectDialog: { open: true, folder: opts?.folder ?? null } }),
    closeNewProjectDialog: () => set({ newProjectDialog: { open: false, folder: null } }),

    ingest: (chatId, incoming, lastSeq) => {
      const current = get().chats[chatId];
      if (!current) return;
      // another device owns the chat now: its events are not folded into this read-only pane
      if (current.ownershipRefused) return;
      // `agent.show-turn-changes` off: the card (and its note summary) and the changed-notes
      // row never appear
      const showChanges = useSettingsStore.getState().settings["agent.show-turn-changes"] !== false;
      const events = showChanges
        ? incoming
        : incoming.filter((e) => e.type !== "turn-changes" && e.type !== "session-changes");
      const now = Date.now();
      let finished = false;
      const received: [MessageId, WrittenLine][] = [];
      const lost: WrittenLine[] = [];
      const refused = refusedModelFrom(events);
      set((s) => {
        const chat = s.chats[chatId];
        if (!chat) return s;
        const note = s.notes[chatId];
        // a receipt turns the message written earlier into a card (and a note entry) right where
        // the CLI took it; a line that is gone (lost, stopped) goes back to waiting in Writer
        const line = (id: string) => (s.written[id]?.chatId === chatId ? s.written[id] : undefined);
        const folded = note ? recordEvents(note, events, now, line) : null;
        finished = folded?.finished ?? false;
        // `session-started` applies to the note state too: record the session fields and clear
        // any handoff comment once (idempotent; the event repeats every turn)
        let noteNext = folded?.note;
        if (noteNext)
          for (const e of events)
            if (e.type === "session-started")
              noteNext = applySessionStarted(noteNext, {
                chatId,
                sessionId: e.sessionId,
                cliVersion: e.cliVersion ?? null,
                model: e.model ?? null,
              });
        let written = s.written;
        let queued = s.queued;
        for (const e of events) {
          if (e.type !== "message-received" && e.type !== "steer-undelivered") continue;
          const gone = line(e.messageId);
          if (!gone) continue;
          written = omitKey(written, e.messageId);
          if (e.type === "message-received") received.push([e.messageId, gone]);
          const chip = queued[chatId];
          if (chip?.id !== e.messageId) {
            // a later message is the chip: nothing else shows this one
            if (e.type === "steer-undelivered") lost.push(gone);
            continue;
          }
          // the tail not written yet (a merge was under way) is all that is left waiting
          if (e.type === "message-received") {
            queued = withHeld(queued, chatId, chip.tail ?? []);
          } else queued = withHeld(queued, chatId, messagesOf(chip, gone));
        }
        return {
          ...withChat(s, chatId, { ...reduceEvents(chat, events, now, line), lastSeq }),
          written,
          queued,
          notes: noteNext ? { ...s.notes, [chatId]: noteNext } : s.notes,
          cliCatalog: catalogFrom(events) ?? s.cliCatalog,
          modelPending:
            // a process that ended can no longer confirm the pick: the next one starts with it
            s.modelPending[chatId] &&
            (events.some((e) => e.type === "session-ended") ||
              confirmsModel(events, s.chatModels[chatId], chat.backendId))
              ? omitKey(s.modelPending, chatId)
              : s.modelPending,
          chatModels: refused
            ? {
                ...s.chatModels,
                [chatId]: { model: refused.using, effort: s.chatModels[chatId]?.effort ?? null },
              }
            : s.chatModels,
        };
      });
      // Side effects after set(): tell the send in flight, recover a lost CLI session, save, send
      // the queued message.
      // a line the CLI took is a message of the note, and no save has written it
      for (const [id, text] of received) unsaved.add(chatId, id, draftOf(text));
      for (const text of lost) returnToDraft(chatId, draftOf(text));
      // a closed session takes nothing back and runs nothing: what waited in it is the user's again
      if (
        events.some((e) => e.type === "session-ended") &&
        get().chats[chatId]?.state === "ended"
      ) {
        recallWaiting(chatId);
        giveBack(chatId, neverSent);
      }
      for (const e of events) {
        const flight = e.type === "steer-undelivered" ? sending.get(e.messageId) : undefined;
        if (flight) flight.dropped = true;
      }
      if (get().resuming[chatId]) {
        if (eventErrorTexts(events).some(isSessionMissing)) {
          void recoverMissingSession(chatId);
          return;
        }
        if (
          events.some(
            (e) =>
              e.type === "text-delta" ||
              e.type === "text" ||
              e.type === "tool-call-started" ||
              (e.type === "turn-finished" && !e.isError),
          )
        )
          set((s) => ({ resuming: { ...s.resuming, [chatId]: false } }));
      }
      if (finished) {
        scheduleSave(chatId);
        void maybeAutoTitle(chatId);
      } else if (received.length > 0) scheduleSave(chatId);
      flushHeld(chatId);
    },

    loadSkills: async (projectPath, backendId) => {
      const key = skillsKey(projectPath, backendId);
      set((s) => ({
        skills: {
          ...s.skills,
          [key]: { status: "loading", items: s.skills[key]?.items ?? [], error: null },
        },
      }));
      try {
        const { client } = await ensureRuntime();
        const items = await client.listSkills({ projectPath, backend: backendId });
        set((s) => ({ skills: { ...s.skills, [key]: { status: "ready", items, error: null } } }));
      } catch (e) {
        set((s) => ({
          skills: {
            ...s.skills,
            [key]: {
              status: "error",
              items: s.skills[key]?.items ?? [],
              error: classifyStartError(e).message,
            },
          },
        }));
      }
    },

    restoreChats: async (root) => {
      if (chatRestore.root === root) return;
      chatRestore.root = root;
      chatRestore.ready = false;
      chatRestore.lastKey = null;
      // The vault's own last project first, so nothing made below starts in another one.
      await loadLastProject(root);
      if (chatRestore.root !== root || useWorkspaceStore.getState().root !== root) return;
      const saved = await chatRestore.io.load(root);
      await lastSaves;
      const restored: {
        chat: Chat;
        note: NoteState;
        /** The note as it was read; null for a tab that has none on disk. */
        markdown: string | null;
        choice: ChatModelChoice | null;
        owner: string | null;
      }[] = [];
      const aside = asideTabs.filter((t) => t.root === root);
      // its note cannot be read: the tab as it was when the feature went off
      const bringBack = ({ chat, note, choice }: AsideTab) =>
        restored.push({
          // (without a message it never had a note)
          chat: savedMessages(note).length > 0 ? missingNoteChat(chat) : chat,
          note,
          markdown: null,
          choice,
          owner: null,
        });
      const has = (id: ChatId) => !!get().chats[id] || restored.some((r) => r.chat.chatId === id);
      for (const ref of saved?.chats ?? []) {
        if (has(ref.chatId)) continue;
        try {
          const { summary, markdown, readOnly } = await persistence.history.load(ref.chatId);
          const doc = parseChatNote(markdown);
          const own = chatFromNote(doc, summary);
          const chat = readOnly ? readOnlyChat(own) : own;
          if (!doc.meta.sessionId && ref.sessionId) chat.resumeSessionId = ref.sessionId;
          restored.push({
            chat,
            note: noteStateFromDoc(doc),
            markdown,
            choice: savedModelChoice(doc.meta, chat.backendId),
            owner: summary.owner ?? null,
          });
        } catch (e) {
          const kept = aside.find((t) => t.chat.chatId === ref.chatId);
          if (kept) {
            bringBack(kept);
            continue;
          }
          // the note is gone (or unreadable): the chat drops out of the saved list
          logger.log("debug", "agent", `skipping a chat to restore: ${String(e)}`);
        }
      }
      for (const kept of aside) {
        if (has(kept.chat.chatId)) continue;
        // not among the chats to restore: with a note it waits in History, and its text with it
        const there = await persistence.history.peek(kept.chat.chatId).catch(() => null);
        if (!there) bringBack(kept);
      }
      // the vault changed while the notes loaded: this restore is stale
      if (chatRestore.root !== root || useWorkspaceStore.getState().root !== root) return;
      asideTabs = asideTabs.filter((t) => !aside.includes(t));
      if (restored.length > 0) {
        let installedIds: ChatId[] = [];
        set((s) => {
          // a chat the user opened while the notes loaded is theirs (its own read fills it in)
          const installed = restored.filter((r) => !s.chats[r.chat.chatId]);
          if (installed.length === 0) return s;
          installedIds = installed.map((r) => r.chat.chatId);
          const chats = { ...s.chats };
          const notes = { ...s.notes };
          const chatModels = { ...s.chatModels };
          // untouched empty tabs make room, like opening a saved chat
          const keep = s.order.filter((id) => {
            const c = s.chats[id];
            const empty = c && isUntouchedChat(c, s.drafts[id]);
            if (empty) {
              delete chats[id];
              delete notes[id];
            }
            return !empty;
          });
          for (const r of installed) {
            chats[r.chat.chatId] = r.chat;
            notes[r.chat.chatId] = r.note;
            if (r.choice) chatModels[r.chat.chatId] = r.choice;
          }
          const order = [...installed.map((r) => r.chat.chatId), ...keep];
          const current = s.activeChatId && keep.includes(s.activeChatId) ? s.activeChatId : null;
          const wanted =
            saved?.activeChatId && installed.some((r) => r.chat.chatId === saved.activeChatId)
              ? saved.activeChatId
              : installed[installed.length - 1]!.chat.chatId;
          return { chats, notes, chatModels, order, activeChatId: current ?? wanted };
        });
        // a restored chat is opened again on this device: no old refusal's sticky cancel stays
        for (const id of installedIds) persistence.saver().reopen(id);
        for (const { chat, note, markdown } of restored) {
          if (!installedIds.includes(chat.chatId)) continue;
          if (markdown !== null) takeUpTexts(chat.chatId, markdown);
          else giveBack(chat.chatId, (t) => !holdsMessage(note, t.messageId));
        }
        attachToOwners(
          installedIds.flatMap((chatId) => {
            const owner = restored.find((r) => r.chat.chatId === chatId)?.owner;
            return owner && get().chats[chatId]?.ownershipRefused ? [{ chatId, owner }] : [];
          }),
        );
      }
      // No chat came back and the first tab is still empty: it starts in the remembered project.
      const first = get().activeChatId ? get().chats[get().activeChatId!] : undefined;
      if (restored.length === 0 && first && isUntouchedChat(first, get().drafts[first.chatId]))
        get().newChat(defaultProjectPath());
      chatRestore.ready = true;
      if (restored.length > 0) void refreshChatFamily();
      // what is saved may have lost chats whose notes are gone
      const now = openChatsSnapshot(get());
      if (saved && JSON.stringify(now) !== JSON.stringify(saved)) scheduleOpenChatsSave();
      else chatRestore.lastKey = JSON.stringify(now);
    },

    openSavedChat: (chatId) => {
      const known = get().chats[chatId];
      if (known && !known.opening) {
        usePaneStore.getState().setOpen(true);
        get().selectChat(chatId);
        return known.ownershipRefused ? reopenReadOnly(chatId) : Promise.resolve();
      }
      // one open per chat: a repeat click shows the tab again and waits for the same read
      const pending = openingChats.get(chatId);
      if (pending) {
        logger.log("info", OPEN_SOURCE, `open ${shortId(chatId)}: already opening, repeat click`);
        usePaneStore.getState().setOpen(true);
        // the tab was closed while it loaded: it comes back, and the read fills it
        if (!get().chats[chatId]) showOpeningChat(chatId);
        else get().selectChat(chatId);
        return pending;
      }
      beginOpenTrace(chatId, "open");
      const began = performance.now();
      logger.log("info", OPEN_SOURCE, `open ${shortId(chatId)}: click, tab shown`);
      showOpeningChat(chatId);
      const run = loadOpeningChat(chatId, began).finally(() => openingChats.delete(chatId));
      openingChats.set(chatId, run);
      return run;
    },

    branchChat: async (chatId, opts = {}) => {
      if (get().branching) return null;
      const parent = get().chats[chatId];
      const parentBackend = parent?.backendId ?? opts.parentBackend ?? backendOrDefault(null).id;
      // the tab opens at once, with the card waiting for the summary
      const childId = openBranch({
        parentId: chatId,
        upTo: opts.upTo ?? null,
        // a parent not open here (History) is unknown: the summary's own answer fixes it
        projectPath: parent?.projectPath,
        backendId: opts.backendId ?? parentBackend,
      });
      await runBranch(childId, { parentId: chatId, upTo: opts.upTo ?? null, parentBackend });
      return childId;
    },
    cancelBranch: async (childId) => {
      const load = useBranchLoadStore.getState().loads[childId];
      if (load?.status !== "loading") return;
      // The agent's call cannot be stopped (it answers at its own pace): its result is dropped
      // when it lands (`seq`), and the replay of the parent, which asks nobody, stands in.
      releaseBranchLoad(childId);
      await runBranch(childId, load.request, true);
    },
    dropBranch: (childId) => releaseBranchLoad(childId),
    retryBranch: async (childId) => {
      const load = useBranchLoadStore.getState().loads[childId];
      if (load?.status !== "failed" || get().branching) return;
      await runBranch(childId, load.request);
    },
  };

  /** Forgets the wait of `childId` (a tab closed, a Cancel, the failed card's x). The parent's
   *  "summarizing" state ends only when it is THIS call's: another branch's stays. */
  function releaseBranchLoad(childId: ChatId) {
    const load = useBranchLoadStore.getState().loads[childId];
    if (!load) return;
    useBranchLoadStore.getState().clear(childId, load.seq);
    if (activeBranchSeq === load.seq) {
      activeBranchSeq = 0;
      set({ branching: null });
    }
  }

  /** One summary call for the new chat `childId`: the card shows it loading, then the summary
   *  lands in the draft (or the card shows the error). A result that is no longer wanted (the
   *  call was cancelled or retried, the tab closed) is dropped. `replayOnly`: Cancel's fast path,
   *  which never asks the agent. */
  async function runBranch(childId: ChatId, request: BranchRequest, replayOnly = false) {
    const loads = useBranchLoadStore.getState();
    const seq = ++branchSeq;
    loads.set(childId, {
      seq,
      status: "loading",
      startedAt: Date.now(),
      request,
      ...(replayOnly ? { replaying: true } : {}),
    });
    if (!replayOnly) {
      activeBranchSeq = seq;
      set({ branching: { chatId: request.parentId } });
    }
    const wanted = () =>
      !!get().chats[childId] && useBranchLoadStore.getState().loads[childId]?.seq === seq;
    try {
      // the note on disk is what the agent reads: a pending save goes first
      await persistence.saver().flush(request.parentId);
      // the parent's title is what the new chat's header names
      void refreshChatFamily();
      const title = titleModelSetting(request.parentBackend);
      const summary = replayOnly
        ? await persistence.history.branchSummary(request.parentId, request.upTo, title, true)
        : await persistence.history.branchSummary(request.parentId, request.upTo, title);
      if (wanted()) landSummary(childId, summary);
      else useBranchLoadStore.getState().clear(childId, seq);
      void refreshChatFamily();
    } catch (e) {
      if (wanted()) {
        useBranchLoadStore.getState().set(childId, {
          seq,
          status: "failed",
          startedAt: Date.now(),
          request,
          error: classifyStartError(e).message,
        });
      }
    } finally {
      if (activeBranchSeq === seq) {
        activeBranchSeq = 0;
        set({ branching: null });
      }
    }
  }

  /** The summary arrives: it becomes the draft's `branch-summary` ref (the card shows it, the
   *  send carries it), and the branch point and the parent's project are recorded. */
  function landSummary(childId: ChatId, summary: BranchSummary) {
    set((s) => {
      const chat = s.chats[childId];
      const note = s.notes[childId];
      if (!chat || !note) return s;
      const projectPath = summary.projectPath ?? null;
      const ref: ContextRef = {
        kind: "branch-summary",
        chatId: summary.chatId,
        title: summary.title,
        text: summary.text,
        replay: summary.source === "replay",
      };
      const draft = s.drafts[childId] ?? EMPTY_DRAFT;
      return {
        // a vault chat has no project, and `newChat(null)` would take the default one
        chats:
          chat.projectPath === projectPath || hasChatStarted(chat)
            ? s.chats
            : { ...s.chats, [childId]: { ...chat, projectPath } },
        notes: {
          ...s.notes,
          [childId]: {
            ...note,
            meta: {
              ...note.meta,
              ...(note.meta.projectPath !== projectPath && !hasChatStarted(chat)
                ? { projectPath }
                : {}),
              ...(summary.lastMessage ? { branchMessage: summary.lastMessage } : {}),
            },
          },
        },
        drafts: {
          ...s.drafts,
          [childId]: {
            ...draft,
            mentions: [ref, ...draft.mentions.filter((m) => m.kind !== "branch-summary")],
          },
        },
      };
    });
    useBranchLoadStore.getState().clear(childId, useBranchLoadStore.getState().loads[childId]!.seq);
  }

  /** The tab of a saved chat, shown the moment it is clicked: its title (from the vault's chat
   *  list), the chat view and "Loading…" under it, until `loadOpeningChat` fills it in. */
  function showOpeningChat(chatId: ChatId) {
    const summary = useChatFamilyStore.getState().byId[chatId];
    const backendId = summary?.backend ?? backendOrDefault(null).id;
    const chat = {
      ...createChat(chatId, { projectPath: summary?.projectPath ?? null, backendId }),
      title: summary?.title || "Chat",
      opening: true,
    };
    // a chat opened fresh again on this device is no longer under an old refusal's cancel
    persistence.saver().reopen(chatId);
    set((s) => {
      // An untouched empty tab makes room instead of piling up.
      const active = s.activeChatId ? s.chats[s.activeChatId] : null;
      const drop =
        active && isUntouchedChat(active, s.drafts[active.chatId]) ? active.chatId : null;
      const chats = { ...s.chats, [chatId]: chat };
      const notes = { ...s.notes, [chatId]: newNoteState(chatId, chat.projectPath, Date.now()) };
      if (drop) {
        delete chats[drop];
        delete notes[drop];
      }
      return {
        chats,
        notes,
        order: [...s.order.filter((id) => id !== drop && id !== chatId), chatId],
        activeChatId: chatId,
        view: "chat",
        historyError: null,
      };
    });
    usePaneStore.getState().setOpen(true);
  }

  /** A read-only tab opened again from History: its note says who owns the chat now, and the follow
   *  is attached if it is not live. */
  async function reopenReadOnly(chatId: ChatId): Promise<void> {
    await refreshOwnership(chatId);
    const chat = get().chats[chatId];
    if (chat?.ownershipRefused)
      attachToOwner(
        chatId,
        get().notes[chatId]?.meta.owner ?? chat.remoteInfo?.ownerDeviceId ?? null,
      );
  }

  /** Reads the note of the tab `showOpeningChat` opened and fills the tab in; a read that fails
   *  removes the tab again and says why (`historyError`). */
  async function loadOpeningChat(chatId: ChatId, began: number): Promise<void> {
    const id = shortId(chatId);
    try {
      // closed a moment ago: the note is read once the save that closing started has landed, or
      // the chat would come back without its latest messages and save over them
      await persistence.saver().flush(chatId);
      await lastSaves;
      const { summary, markdown, readOnly } = await traceIpc(
        "load chat",
        persistence.history.load(chatId),
      );
      logger.log(
        "info",
        OPEN_SOURCE,
        `open ${id}: note read, ${Math.round(performance.now() - began)}ms after the click`,
      );
      markOpen(chatId, "read");
      let doc = parseChatNote(markdown);
      // closed and reopened while a send or a close is in flight: what they answered is newer
      // than the file (nothing is awaited from here to the `set`)
      const entry = closed.get(chatId);
      if (entry && entry.root === useWorkspaceStore.getState().root) {
        doc = { ...doc, messages: adoptDelivery(noteStateFromDoc(doc), entry.note).messages };
      }
      const own = chatFromNote(doc, summary);
      const chat = readOnly ? readOnlyChat(own) : own;
      markOpen(chatId, "parse", chat.turns.length);
      const savedChoice = savedModelChoice(doc.meta, chat.backendId);
      let filled = false;
      set((s) => {
        // the tab was closed while it loaded, or the chat came another way: nothing to fill in
        if (!s.chats[chatId]?.opening) return s;
        filled = true;
        return {
          chats: {
            ...s.chats,
            [chatId]: s.movingToServer[chatId]
              ? { ...chat, remotePending: "moving-to-server" as const }
              : chat,
          },
          notes: { ...s.notes, [chatId]: noteStateFromDoc(doc) },
          chatModels: savedChoice ? { ...s.chatModels, [chatId]: savedChoice } : s.chatModels,
          historyError: null,
          focusComposerTick:
            s.activeChatId === chatId ? s.focusComposerTick + 1 : s.focusComposerTick,
        };
      });
      // (not filled: whoever put the chat there took them up)
      if (filled) takeUpTexts(chatId, markdown);
      if (readOnly) {
        attachToOwner(chatId, summary.owner ?? null);
      }
      markOpen(chatId, "store");
      logger.log(
        "info",
        OPEN_SOURCE,
        `open ${id}: filled in, ${chat.turns.length} turn(s), ${Math.round(performance.now() - began)}ms after the click`,
      );
      // its relatives (the "Branched" lines) come from the chats the vault lists
      void traceIpc("list chats", refreshChatFamily());
    } catch (e) {
      const why = classifyStartError(e);
      logger.warn(
        OPEN_SOURCE,
        `open ${id}: failed after ${Math.round(performance.now() - began)}ms (${why.kind})`,
      );
      // the tab is the user's wait: while they still look at it, the error shows in the list
      // they came from (the chat view has no place for it); once they left or closed it, the
      // failure is only logged
      const s = get();
      const waiting = s.chats[chatId]?.opening && s.activeChatId === chatId && s.view === "chat";
      if (s.chats[chatId]?.opening) s.closeChat(chatId);
      if (waiting)
        set({ view: "history", historyError: `Could not open this chat: ${why.message}` });
    }
  }

  /** The new chat of a branch, opened before its summary exists: its backend, its project (the
   *  parent's, vault chats included) and the parent in its note (the link property is Rust's, set
   *  at its first save). */
  function openBranch(o: {
    parentId: ChatId;
    upTo: string | null;
    projectPath: string | null | undefined;
    backendId: string;
  }): ChatId {
    const childId = get().newChat(o.projectPath, o.backendId);
    set((s) => {
      const chat = s.chats[childId]!;
      const note = s.notes[childId]!;
      return {
        chats:
          o.projectPath === null
            ? { ...s.chats, [childId]: { ...chat, projectPath: null } }
            : s.chats,
        notes: {
          ...s.notes,
          [childId]: {
            ...note,
            meta: {
              ...note.meta,
              ...(o.projectPath === null ? { projectPath: null } : {}),
              parentId: o.parentId,
              ...(o.upTo ? { branchMessage: o.upTo } : {}),
              branchedAt: Date.now(),
            },
          },
        },
        view: "chat",
      };
    });
    usePaneStore.getState().setOpen(true);
    return childId;
  }
});

// An open pane always has a chat tab, however it opened (a command, the saved state, or the
// Settings page: the pane store holds the visibility, this store the tabs). Restored chats make
// room for the empty tab.
const ensureChatTab = (open: boolean) => {
  const s = useAgentStore.getState();
  if (open && s.order.length === 0) s.newChat();
};

// The store's own subscriptions live on the feature's `ctx` (`lib/store-lifecycle.ts`): wired
// while the feature is active, released when it deactivates.
function wireAgentStore(ctx: FeatureContext) {
  ensureChatTab(usePaneStore.getState().open);

  // Untouched chats follow the default backend as it becomes known: when detection finishes or a
  // backend's feature is turned on or off.
  ctx.subscribe(useBackendUsability, (s, prev) => {
    if (s.usable !== prev.usable) reresolveUntouchedChats();
  });
  ctx.onDispose(agentBackendContributions.subscribe(reresolveUntouchedChats));
  // ... or when the projects load or one gets another default agent
  ctx.subscribe(useProjectsStore, (s, prev) => {
    if (s.projects !== prev.projects || s.archived !== prev.archived) reresolveUntouchedChats();
  });
  // A program path changed (Settings, Locate, Choose binary): look again, for the not-found card
  // and for which backends are usable.
  ctx.subscribe(useSettingsStore, (s, prev) => {
    const moved = listBackends().filter(
      (b) =>
        b.status === "available" &&
        s.settings[b.keys.binaryPath] !== prev.settings[b.keys.binaryPath],
    );
    if (moved.length === 0) return;
    const { binaries } = useAgentStore.getState();
    for (const b of moved) if (b.id in binaries) void useAgentStore.getState().detectBinary(b.id);
    void detectUsableBackends({ force: true });
  });
  ctx.subscribe(usePaneStore, (s, prev) => {
    if (s.open !== prev.open) ensureChatTab(s.open);
  });

  // Save the open chats on every change to the tab strip or its transcripts (debounced), and on
  // window close, like the editor session.
  ctx.subscribe(useAgentStore, (s, prev) => {
    if (
      s.order !== prev.order ||
      s.activeChatId !== prev.activeChatId ||
      s.notes !== prev.notes ||
      s.chats !== prev.chats
    )
      scheduleOpenChatsSave();
  });
  // the window's close (and its unload) saves the open-chats snapshot and every chat's note
  ctx.onDispose(registerBeforeWindowClose("agent.chats", flushAgentChats, ownerOf(ctx.id)));

  // The last used project follows the active chat (a tab switch, a new chat, a changed project)
  // and is saved per vault once that vault's value was loaded.
  ctx.subscribe(useAgentStore, (s, prev) => {
    const chat = s.activeChatId ? s.chats[s.activeChatId] : undefined;
    const before = prev.activeChatId ? prev.chats[prev.activeChatId] : undefined;
    if (chat && (s.activeChatId !== prev.activeChatId || chat.projectPath !== before?.projectPath))
      if (chat.projectPath !== s.currentProjectPath)
        useAgentStore.setState({ currentProjectPath: chat.projectPath });
    if (s.currentProjectPath !== prev.currentProjectPath) {
      const root = useWorkspaceStore.getState().root;
      if (root && root === lastProject.root)
        void setPreference(lastProjectPreferenceKey(root), s.currentProjectPath);
    }
  });
}

/** The agent feature turns off: what the chats hold is saved, and what the user wrote that no note
 *  holds (an unsent text, a stopped steer, a draft) waits in `unsaved` for the chats to come back
 *  when it is turned on (`restoreChats`, `loadOpeningChat`). The `agent:event` listener and the pump
 *  go, the pending timers are cleared and the store is empty again. Rust has already killed every
 *  chat's process. */
function resetAgentStore() {
  flushOpenChats();
  const { order, chats, notes, chatModels } = useAgentStore.getState();
  // a send under way would go out once its chat is in a tab again
  for (const id of order) endSends(id, "left");
  const { root } = useWorkspaceStore.getState();
  // (the off/on cycle starts clean: no sticky cancel from a refusal outlives the feature)
  const saves = persistence.saver().finish(
    // never into another vault
    () => useWorkspaceStore.getState().root === root,
  );
  lastSaves = Promise.all([lastSaves, saves]);
  for (const id of order) {
    putTextsAside(id);
    const [chat, note] = [chats[id], notes[id]];
    if (!chat || !note || unsaved.of(id).length === 0) continue;
    const { projectPath, backendId } = chat;
    asideTabs = asideTabs.filter((t) => t.root !== root || t.chat.chatId !== id);
    asideTabs.push({
      root,
      // without a message (or still opening) it is a new chat; else its process is gone, and no
      // event will say so
      chat:
        savedMessages(note).length > 0
          ? reduceEvents(
              chat,
              [{ type: "session-ended", reason: "closed", exitCode: null, signal: null }],
              Date.now(),
            )
          : createChat(id, { projectPath, backendId }),
      note,
      choice: chatModels[id] ?? null,
    });
  }
  teardownRuntime();
  runtimeStarting = null;
  chatRestore.reset(chatRestore.io, chatRestore.delayMs);
  useAgentStore.setState(useAgentStore.getInitialState(), true);
}

/** Test seam: the feature-off reset (`resetAgentStore`), as its dispose hook runs it. */
export function resetAgentStoreForTests(): void {
  resetAgentStore();
}

registerAgentStore({ wire: wireAgentStore, reset: resetAgentStore });
registerChatNoteSync(syncOpenChatFromDisk);
