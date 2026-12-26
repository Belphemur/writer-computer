// Desktop follow and handoff for chats owned by another device (`SPECs/server-mode-spec.md`
// §3.4, §3.6): resolves the `agentRemoteChats` contribution for a chat, streams its follow
// events into the existing transcript reducer read-only, resyncs from the note on resync/gap,
// and runs Take over / Move to server / routed chat actions. Follow never writes the note and
// never triggers a chat save.
import {
  agentRemoteChatContributions,
  onRemoteHostsChanged,
  type AgentRemoteChat,
  type RemoteFollowEvent,
  type RemoteFollowSnapshot,
} from "@/lib/features/remote-chats";
import {
  CHAT_OWNERSHIP_REFUSED,
  CHAT_OWNERSHIP_REFUSED_NOTICE,
  flushAgentChat,
  savedModelChoice,
  useAgentStore,
} from "./agent-store";
import { reduceEvent } from "../lib/reduce";
import { parseChatNote } from "../lib/chat-note";
import { noteStateFromDoc } from "../lib/chat-persist";
import { chatFromNote } from "../lib/chat-from-note";
import type { AgentEvent, ChatSummary } from "../lib/events";
import type { Chat, RemoteChatInfo } from "../lib/transcript";

type EventTarget = AgentRemoteChat<AgentEvent>;
type FollowSnapshot = RemoteFollowSnapshot<AgentEvent>;

type Session = {
  chatId: string;
  target: EventTarget;
  stop: (() => void) | null;
  lastSeq: number;
  counter: number;
  /** Subscribed without `afterSeq` (attach or Move to server): the note on disk is the base, so
   *  the initial snapshot's ring events are already in the transcript and must not be replayed. */
  fromNow: boolean;
  /** A resync read a note that may lag the host (mid-turn or before the debounced save): re-read
   *  the note when the next turn finishes. */
  needsNoteRefresh: boolean;
};

const sessions = new Map<string, Session>();
const pendingTokens = new Map<string, number>();
/** The cancellation key of each in-flight Take over (`ownership.take` / `.take_cancel`). */
const pendingRequests = new Map<string, string>();
const cancelling = new Set<string>();
const attaching = new Set<string>();
let availabilityWatch: (() => void) | null = null;

type MoveState = { pending: boolean; error: string | null };
export type MoveOutcome = { ok: true } | { ok: false; error: string };
const moveStates = new Map<string, MoveState>();
const moveInFlight = new Map<string, Promise<MoveOutcome>>();

/** The per-chat Move to server operation state (independent of whether its tab is open). */
export function moveStateOf(chatId: string): MoveState | undefined {
  return moveStates.get(chatId);
}

export function isChatOwnedRemotely(chat: Chat): boolean {
  return chat.remoteInfo !== undefined;
}

function adapt(target: AgentRemoteChat<RemoteFollowEvent>): EventTarget {
  return target as unknown as EventTarget;
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function infoOf(target: EventTarget, snapshot?: FollowSnapshot): RemoteChatInfo {
  return {
    ownerDeviceId: target.ownerDeviceId,
    ...(target.ownerName ? { ownerName: target.ownerName } : {}),
    ...(target.hostName ? { hostName: target.hostName } : {}),
    state: snapshot ? "remote-online" : target.state,
  };
}

/** The remote chat target serving `ownerDeviceId` for `chatId`, or null (local-only UI). A
 *  throwing contributor is contained and the next one is asked. */
export async function resolveRemoteTarget(
  chatId: string,
  ownerDeviceId: string | null,
): Promise<EventTarget | null> {
  if (!ownerDeviceId) return null;
  for (const contribution of agentRemoteChatContributions.list()) {
    try {
      const target = await contribution.remoteChat({ chatId, ownerDeviceId });
      if (target) return adapt(target);
    } catch {
      // a broken contributor never breaks the pane: try the next one
    }
  }
  return null;
}

/** The configured target that can take a local chat (Move to server), or null. */
export async function resolveMoveTarget(): Promise<EventTarget | null> {
  for (const contribution of agentRemoteChatContributions.list()) {
    if (!contribution.moveTarget) continue;
    try {
      const target = await contribution.moveTarget();
      if (target) return adapt(target);
    } catch {
      // contained, like resolveRemoteTarget
    }
  }
  return null;
}

/** Whether a configured host can take a local chat (Move to server), resolving only the cheap
 *  contribution predicate; a throwing contributor is contained. */
export async function canMoveToServer(): Promise<boolean> {
  for (const contribution of agentRemoteChatContributions.list()) {
    if (typeof contribution.moveTarget !== "function") continue;
    try {
      if (contribution.hasHost ? await contribution.hasHost() : true) return true;
    } catch {
      // contained, like resolveMoveTarget
    }
  }
  return false;
}

/** Whether one specific chat can be moved to a configured host: a contributor offering a move
 *  target must also accept this chat's owner (a chat owned by another device/host cannot be
 *  handed off from here). A throwing contributor is contained. */
export async function canMoveChatToServer(
  chat: Pick<ChatSummary, "chatId" | "owner">,
): Promise<boolean> {
  for (const contribution of agentRemoteChatContributions.list()) {
    if (typeof contribution.moveTarget !== "function") continue;
    try {
      if (contribution.hasHost && !(await contribution.hasHost())) continue;
      if (
        contribution.canMoveChat &&
        !(await contribution.canMoveChat({ chatId: chat.chatId, owner: chat.owner ?? null }))
      ) {
        continue;
      }
      return true;
    } catch {
      // contained, like resolveMoveTarget
    }
  }
  return false;
}

/** Subscribe to anything that can change `canMoveToServer()`: a remote-chat contribution being
 *  registered/unregistered, or the configured host list changing. */
export function onMoveAvailabilityChanged(fn: () => void): () => void {
  const offRegistry = agentRemoteChatContributions.subscribe(fn);
  const offHosts = onRemoteHostsChanged(fn);
  return () => {
    offRegistry();
    offHosts();
  };
}

function setChat(chatId: string, patch: (chat: Chat) => Chat) {
  useAgentStore.setState((s) => {
    const chat = s.chats[chatId];
    if (!chat) return s;
    return { chats: { ...s.chats, [chatId]: patch(chat) } };
  });
}

/** Follower cards are muted and never answerable (spec §3.4): pending questions and permission
 *  rows in the transcript become cancelled summaries; no answer control is rendered. */
function muteFollowerCards(chat: Chat): Chat {
  let changed = false;
  const turns = chat.turns.map((turn) => {
    let turnChanged = false;
    const blocks = turn.blocks.map((b) => {
      if (b.kind !== "tool") return b;
      const qPending = b.question?.status === "pending";
      const pPending = b.permission === "pending";
      const waiting = b.status === "waiting";
      if (!qPending && !pPending && !waiting) return b;
      changed = true;
      turnChanged = true;
      return {
        ...b,
        ...(pPending ? { permission: "cancelled" as const } : {}),
        ...(qPending ? { question: { ...b.question!, status: "cancelled" as const } } : {}),
        ...(waiting ? { status: "interrupted" as const } : {}),
      };
    });
    return turnChanged ? { ...turn, blocks } : turn;
  });
  if (!changed) return chat;
  return {
    ...chat,
    turns,
    pendingPermissions: [],
    state: chat.state === "awaiting-permission" ? "running" : chat.state,
  };
}

function applyEvents(chatId: string, events: readonly AgentEvent[]) {
  if (events.length === 0) return;
  useAgentStore.setState((s) => {
    const chat = s.chats[chatId];
    if (!chat) return s;
    const now = Date.now();
    let next = chat;
    for (const event of events) next = reduceEvent(next, event, now);
    // follower cards are muted and never answerable; follow never writes the note
    next = muteFollowerCards({
      ...next,
      pendingPermissions: [],
      secretRequest: null,
      secretRun: null,
    });
    return { chats: { ...s.chats, [chatId]: next } };
  });
  const session = sessions.get(chatId);
  if (session?.needsNoteRefresh && events.some((e) => e.type === "turn-finished")) {
    session.needsNoteRefresh = false;
    void resyncFromNote(chatId, session.target, session.lastSeq, false);
  }
}

function replaceTranscript(chatId: string, markdown: string, target: EventTarget) {
  const doc = parseChatNote(markdown);
  useAgentStore.setState((s) => {
    const existing = s.chats[chatId];
    if (!existing) return s;
    const base = chatFromNote(doc, { projectPath: existing.projectPath });
    const next: Chat = {
      ...base,
      ...(existing.remotePending ? { remotePending: existing.remotePending } : {}),
      remoteInfo: infoOf(target),
      remoteFollowing: true,
      remoteError: null,
      ownershipRefused: true,
      state: "ended",
      saveError: CHAT_OWNERSHIP_REFUSED,
      localNotice: CHAT_OWNERSHIP_REFUSED_NOTICE,
    };
    return { chats: { ...s.chats, [chatId]: next } };
  });
}

/** Fold a follow snapshot: update the chip/live state and apply the tail (or read the note when
 *  the host asks for a resync). */
function applySnapshot(chatId: string, target: EventTarget, snapshot: FollowSnapshot) {
  const session = sessions.get(chatId);
  if (!session) return;
  session.lastSeq = snapshot.afterSeq;
  const info = infoOf(target, snapshot);
  setChat(chatId, (chat) => ({
    ...chat,
    remoteInfo: info,
    remoteFollowing: true,
    remoteError: null,
  }));
  if (snapshot.resync) {
    session.fromNow = false;
    void resyncFromNote(chatId, target, snapshot.afterSeq);
    return;
  }
  if (session.fromNow) {
    // "subscribe from now on": the ring behind the head belongs to the note already loaded
    session.fromNow = false;
    return;
  }
  applyEvents(
    chatId,
    snapshot.events.map((e) => e.event),
  );
}

function applySingleEvent(
  chatId: string,
  target: EventTarget,
  envelope: { seq: number; event: AgentEvent },
) {
  const session = sessions.get(chatId);
  if (!session) return;
  if (envelope.seq !== session.lastSeq + 1) {
    void resyncOnGap(chatId, target);
    return;
  }
  session.lastSeq = envelope.seq;
  applyEvents(chatId, [envelope.event]);
}

async function resyncFromNote(
  chatId: string,
  target: EventTarget,
  afterSeq: number,
  markRefresh = true,
) {
  const session = sessions.get(chatId);
  try {
    const { markdown } = await target.read(chatId);
    if (sessions.get(chatId) !== session) return;
    replaceTranscript(chatId, markdown, target);
    setChat(chatId, (chat) => ({ ...chat, remoteFollowing: true, remoteError: null }));
    startFollow(chatId, target, afterSeq);
    if (markRefresh) {
      const next = sessions.get(chatId);
      if (next) next.needsNoteRefresh = true;
    }
  } catch (e) {
    // a follow that was replaced or stopped meanwhile has nothing to say here
    if (sessions.get(chatId) !== session) return;
    setChat(chatId, (chat) => ({ ...chat, remoteError: errorText(e) }));
  }
}

async function resyncOnGap(chatId: string, target: EventTarget) {
  const session = sessions.get(chatId);
  const afterSeq = session?.lastSeq ?? 0;
  await resyncFromNote(chatId, target, afterSeq);
}

/** Subscribe `chatId` to `target`'s follow stream; replaces any existing subscription. */
export function startFollow(chatId: string, target: EventTarget, afterSeq?: number): void {
  stopFollow(chatId, true);
  const session: Session = {
    chatId,
    target,
    stop: null,
    lastSeq: afterSeq ?? 0,
    counter: 0,
    fromNow: afterSeq === undefined,
    needsNoteRefresh: false,
  };
  sessions.set(chatId, session);
  const handlers = {
    onSnapshot: (snapshot: FollowSnapshot) => {
      if (sessions.get(chatId) !== session) return;
      applySnapshot(chatId, target, snapshot);
    },
    onEvent: (envelope: { chatId: string; seq: number; event: AgentEvent }) => {
      if (sessions.get(chatId) !== session) return;
      if (envelope.chatId && envelope.chatId !== chatId) return;
      applySingleEvent(chatId, target, envelope);
    },
    onResync: (snapshot: FollowSnapshot) => {
      if (sessions.get(chatId) !== session) return;
      session.lastSeq = snapshot.afterSeq;
      setChat(chatId, (chat) => ({
        ...chat,
        remoteInfo: infoOf(target, snapshot),
        remoteFollowing: true,
        remoteError: null,
      }));
      if (snapshot.resync) {
        void resyncFromNote(chatId, target, snapshot.afterSeq);
      } else {
        applyEvents(
          chatId,
          snapshot.events.map((e) => e.event),
        );
      }
    },
  };
  void target
    .follow({ chatId, ...(afterSeq !== undefined ? { afterSeq } : {}) }, handlers)
    .then((stop) => {
      if (sessions.get(chatId) !== session) {
        // superseded while connecting: stop the late subscription at once
        try {
          stop();
        } catch {
          // ignore
        }
        return;
      }
      session.stop = stop;
    })
    .catch((e) => {
      if (sessions.get(chatId) !== session) return;
      setChat(chatId, (chat) => ({
        ...chat,
        remoteFollowing: false,
        remoteError: errorText(e),
      }));
    });
}

export function stopFollow(chatId: string, keepPending = false): void {
  const session = sessions.get(chatId);
  if (!session) return;
  sessions.delete(chatId);
  try {
    session.stop?.();
  } catch {
    // ignore teardown errors
  }
  if (!keepPending) {
    setChat(chatId, (chat) => ({ ...chat, remoteFollowing: false }));
  }
}

/** Re-probe offline followed chats when the host list or a connection status changes (the host
 *  came online): one subscription for the store's lifetime, torn down in tests. */
function watchRemoteAvailability() {
  if (availabilityWatch) return;
  availabilityWatch = onRemoteHostsChanged(() => {
    void reattachOfflineChats();
  });
}

async function reattachOfflineChats() {
  const chats = useAgentStore.getState().chats;
  for (const chat of Object.values(chats)) {
    if (sessions.has(chat.chatId)) continue;
    const info = chat.remoteInfo;
    if (!info || info.state !== "remote-offline") continue;
    await attachRemoteChat(chat.chatId, info.ownerDeviceId);
  }
}

/** Resolve the chat's remote owner and start following it read-only (pane load path). An
 *  offline owner keeps the read-only history and chip with no subscription and no error; the
 *  availability watcher re-probes when the host comes online. */
export async function attachRemoteChat(
  chatId: string,
  ownerDeviceId: string | null,
): Promise<EventTarget | null> {
  const target = await resolveRemoteTarget(chatId, ownerDeviceId);
  if (!target) return null;
  watchRemoteAvailability();
  setChat(chatId, (chat) => ({
    ...chat,
    remoteInfo: infoOf(target),
    ownershipRefused: true,
    state: "ended",
    saveError: CHAT_OWNERSHIP_REFUSED,
    localNotice: CHAT_OWNERSHIP_REFUSED_NOTICE,
    remoteError: null,
  }));
  if (target.state === "remote-online") startFollow(chatId, target);
  return target;
}

/** Attach a read-only chat with an owner when its live follow is not active (restore, opening a
 *  known saved tab): an online target subscribes fresh, an offline one only gets the chip and
 *  the watcher re-probes when the host comes online. */
export function ensureRemoteChatAttached(chatId: string, ownerDeviceId: string | null): void {
  if (!ownerDeviceId || attaching.has(chatId)) return;
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat) return;
  if (chat.remoteInfo && sessions.has(chatId)) return;
  attaching.add(chatId);
  void attachRemoteChat(chatId, ownerDeviceId).finally(() => attaching.delete(chatId));
}

/** The chip facts for a chat, or null when it is a local chat (no chip). */
export function remoteChipInfo(chat: Chat): RemoteChatInfo | null {
  return chat.remoteInfo ?? null;
}

/** Take over: one pending label, duplicate calls no-op, cancel before the finish leaves ownership
 *  unchanged. On success the pane becomes editable and the chat note holds this device's keys. */
export async function takeOverRemoteChat(chatId: string): Promise<void> {
  const session = sessions.get(chatId);
  const target = session?.target;
  const current = useAgentStore.getState().chats[chatId];
  if (
    !target ||
    !current ||
    current.remotePending === "taking-over" ||
    current.remotePending === "cancelling-take-over"
  )
    return;
  const token = (pendingTokens.get(chatId) ?? 0) + 1;
  const requestId = crypto.randomUUID();
  pendingTokens.set(chatId, token);
  pendingRequests.set(chatId, requestId);
  setChat(chatId, (chat) => ({ ...chat, remotePending: "taking-over", remoteError: null }));
  try {
    const done = await target.takeOver(chatId, requestId);
    if (pendingTokens.get(chatId) !== token) return; // cancelled before the answer
    pendingTokens.delete(chatId);
    pendingRequests.delete(chatId);
    cancelling.delete(chatId);
    stopFollow(chatId);
    sessions.delete(chatId);
    const doc = parseChatNote(done.markdown);
    useAgentStore.setState((s) => {
      const existing = s.chats[chatId];
      if (!existing) return s;
      const base = chatFromNote(doc, { projectPath: existing.projectPath });
      const next: Chat = {
        ...base,
        session: null,
        resumeSessionId: null,
        ownershipRefused: false,
        state: "idle",
        saveError: null,
        localNotice: null,
        remoteError: null,
      };
      const choice = savedModelChoice(doc.meta, base.backendId);
      const { [chatId]: _oldModel, ...chatModels } = s.chatModels;
      return {
        chats: { ...s.chats, [chatId]: next },
        notes: { ...s.notes, [chatId]: noteStateFromDoc(doc) },
        chatModels: choice ? { ...chatModels, [chatId]: choice } : chatModels,
      };
    });
  } catch (e) {
    if (pendingTokens.get(chatId) !== token) return;
    pendingTokens.delete(chatId);
    pendingRequests.delete(chatId);
    cancelling.delete(chatId);
    setChat(chatId, (chat) => ({
      ...chat,
      remotePending: undefined,
      remoteError: errorText(e),
    }));
  }
}

/** Cancel a pending Take over on the host before it writes ownership; the Cancel control stays
 *  busy until the host acknowledges. A host that was already committing answers false and the
 *  take's own reply lands normally. */
export async function cancelPendingRemote(chatId: string): Promise<void> {
  const token = pendingTokens.get(chatId);
  const requestId = pendingRequests.get(chatId);
  const target = sessions.get(chatId)?.target;
  if (token === undefined || !requestId || !target || cancelling.has(chatId)) return;
  cancelling.add(chatId);
  setChat(chatId, (chat) => ({ ...chat, remotePending: "cancelling-take-over" }));
  try {
    const cancelled = await target.cancelTakeOver(chatId, requestId);
    if (pendingTokens.get(chatId) !== token) return;
    if (cancelled) {
      pendingTokens.set(chatId, token + 1);
      pendingTokens.delete(chatId);
      pendingRequests.delete(chatId);
      setChat(chatId, (chat) => ({ ...chat, remotePending: undefined, remoteError: null }));
    } else {
      setChat(chatId, (chat) => ({ ...chat, remotePending: "taking-over" }));
    }
  } catch (e) {
    if (pendingTokens.get(chatId) !== token) return;
    setChat(chatId, (chat) => ({
      ...chat,
      remotePending: "taking-over",
      remoteError: errorText(e),
    }));
  } finally {
    cancelling.delete(chatId);
  }
}

function finishMove(chatId: string, error: string | null) {
  moveStates.set(chatId, { pending: false, error });
  setChat(chatId, (chat) => ({
    ...chat,
    remotePending: undefined,
    remoteError: error,
  }));
}

/** Move a locally-owned chat to the configured host: one pending label, then follow. The move
 *  runs for a closed chat too (the history list's entry point); its tab picks up the followed
 *  transcript on open. */
export function moveRemoteChatToServer(chatId: string): Promise<MoveOutcome> {
  const existing = moveInFlight.get(chatId);
  if (existing) return existing;
  const run = (async (): Promise<MoveOutcome> => {
    moveStates.set(chatId, { pending: true, error: null });
    setChat(chatId, (chat) => ({ ...chat, remotePending: "moving-to-server", remoteError: null }));
    try {
      const target = await resolveMoveTarget();
      if (!target) {
        const error = "No server is configured.";
        finishMove(chatId, error);
        return { ok: false, error };
      }
      // the open pane's debounced saver must land before the handoff reads the note
      await flushAgentChat(chatId);
      const done = await target.moveToServer(chatId);
      if (useAgentStore.getState().chats[chatId]) {
        replaceTranscript(chatId, done.markdown, target);
        setChat(chatId, (chat) => ({ ...chat, remotePending: undefined, remoteError: null }));
        if (target.state === "remote-online") startFollow(chatId, target);
      }
      finishMove(chatId, null);
      return { ok: true };
    } catch (e) {
      const error = errorText(e);
      finishMove(chatId, error);
      return { ok: false, error };
    } finally {
      moveInFlight.delete(chatId);
    }
  })();
  moveInFlight.set(chatId, run);
  return run;
}

/** Route a chat action (rename, pin, unpin, archive, unarchive, delete) to the chat's remote
 *  owner; `handled: false` means the chat is local and the caller uses its own path. */
export async function routeRemoteChatAction(
  chat: Pick<ChatSummary, "chatId" | "owner">,
  action: string,
  title?: string,
): Promise<{ handled: boolean; summary?: unknown; reason?: string }> {
  const target = await resolveRemoteTarget(chat.chatId, chat.owner ?? null);
  if (!target) return { handled: false };
  if (target.state !== "remote-online") {
    return { handled: true, reason: "Owner is offline — actions are unavailable." };
  }
  try {
    const reply = await target.action(chat.chatId, action, title);
    return { handled: true, summary: reply.summary };
  } catch (e) {
    return { handled: true, reason: errorText(e) };
  }
}

/** Test seam: clear every session and pending token. */
export function resetRemoteChatsForTests(): void {
  for (const id of Array.from(sessions.keys())) stopFollow(id);
  sessions.clear();
  pendingTokens.clear();
  pendingRequests.clear();
  cancelling.clear();
  attaching.clear();
  availabilityWatch?.();
  availabilityWatch = null;
  moveStates.clear();
  moveInFlight.clear();
}
