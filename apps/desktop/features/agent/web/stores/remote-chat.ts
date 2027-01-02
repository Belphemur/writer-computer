// Desktop follow and handoff for chats owned by another device (`SPECs/server-mode-spec.md`
// §3.4, §3.6): resolves the `agentRemoteChats` contribution for a chat, shows the host's note and
// folds its follow events into the existing transcript reducer read-only, and runs Take over /
// Move to server / routed chat actions. Follow never writes the note and never triggers a save.
//
// What the pane shows is one of two things and their seam is a rule. The host's note holds every
// finished turn and each message the user sent, never the running reply; the events carry the
// running reply, never what the user wrote. So a note is read once the subscription is live, the
// events that come meanwhile wait (`Session.held`), and they go on top of it.
import { reportOwnerFailure } from "@/lib/features/health";
import { newestQuestion } from "@/lib/newest";
import {
  agentRemoteChatContributions,
  onRemoteHostDisconnected,
  onRemoteHostsChanged,
  type AgentRemoteChat,
  type OwnedAgentRemoteChat,
  type RemoteFollowCursor,
  type RemoteFollowEvent,
  type RemoteFollowSnapshot,
} from "@/lib/features/remote-chats";
import {
  adoptOwnedNote,
  CHAT_OWNERSHIP_REFUSED_NOTICE,
  flushAgentChat,
  isOwnershipRefusal,
  makeReadOnly,
  readOnlyChat,
  refreshOwnership,
  takeUpTexts,
  useAgentStore,
} from "./agent-store";
import { cardEvent, cardList, dropCards, followCards } from "./remote-cards";
import { reduceEvent } from "../lib/reduce";
import { parseChatNote } from "../lib/chat-note";
import { chatFromNote } from "../lib/chat-from-note";
import type { AgentEvent, ChatSummary } from "../lib/events";
import type { Chat, RemoteChatInfo } from "../lib/transcript";

type EventTarget = AgentRemoteChat<AgentEvent>;
type FollowSnapshot = RemoteFollowSnapshot<AgentEvent>;

type Envelope = { seq: number; event: AgentEvent };

type Session = {
  chatId: string;
  target: EventTarget;
  stop: (() => void) | null;
  /** The last event seen, and its stream. */
  cursor: RemoteFollowCursor;
  /** The events that came before the host's answer to the subscription; null once it is here. */
  early: Envelope[] | null;
  /** The events that came while the note is being read, in order; null while none is read. */
  held: Envelope[] | null;
  /** The transcript lacks the start of the running turn: read the note when the turn ends. */
  refreshAtTurnEnd: boolean;
  /** The subscription or the last note read failed: what shows is not live. */
  failed: boolean;
};

const sessions = new Map<string, Session>();
/** The cancellation key of each in-flight Take over (`ownership.take` / `.take_cancel`), and what
 *  says that an answer belongs to the take that is pending now. */
const pendingRequests = new Map<string, string>();
const cancelling = new Set<string>();
/** The owner each chat's host is being asked for now. */
const asking = new Map<string, string>();
const newestProbe = newestQuestion<string>();
let availabilityWatch: (() => void) | null = null;

export type MoveOutcome = { ok: true } | { ok: false; error: string };
const moveInFlight = new Map<string, Promise<MoveOutcome>>();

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

/** The first answer a contributor gives. One that throws is reported under its feature and the next
 *  one is asked: a broken contributor never breaks the pane, and never fails without a trace. */
async function firstFrom<T>(
  ask: (contribution: OwnedAgentRemoteChat) => Promise<T | null> | T | null,
): Promise<T | null> {
  for (const contribution of agentRemoteChatContributions.list()) {
    try {
      const answer = await ask(contribution);
      if (answer) return answer;
    } catch (e) {
      reportOwnerFailure(contribution.owner, "agentRemoteChats", e);
    }
  }
  return null;
}

/** The remote chat target serving `ownerDeviceId` for `chatId`, or null (local-only UI);
 *  `unavailable` when nobody could say whether it is served. */
export async function resolveRemoteTarget(
  chatId: string,
  ownerDeviceId: string | null,
): Promise<EventTarget | { unavailable: string } | null> {
  if (!ownerDeviceId) return null;
  let unknown: { unavailable: string } | null = null;
  const target = await firstFrom(async (c) => {
    const answer = await c.remoteChat({ chatId, ownerDeviceId });
    if (!answer || !("unavailable" in answer)) return answer;
    unknown ??= answer;
    return null;
  });
  return target ? adapt(target) : unknown;
}

type ResolveOwner = typeof resolveRemoteTarget;

/** `resolveRemoteTarget` for one pass over many chats: each owner is asked for once, however many of
 *  the chats it has (an unreachable host takes up to 25 seconds to say so). A target serves every
 *  chat of its owner. Made anew for each pass, so no answer outlives it. */
export function oncePerOwner(): ResolveOwner {
  const asked = new Map<string | null, ReturnType<ResolveOwner>>();
  return (chatId, ownerDeviceId) => {
    const known = asked.get(ownerDeviceId);
    if (known) return known;
    const answer = resolveRemoteTarget(chatId, ownerDeviceId);
    asked.set(ownerDeviceId, answer);
    return answer;
  };
}

/** Asks the host of a chat again; null when a newer question about the chat was asked meanwhile, or
 *  when nobody could say who serves it: what the pane shows stays. The
 *  one way a chat's host is asked, so a slow "offline" never replaces a newer "online". */
async function askOwner(
  chatId: string,
  ownerDeviceId: string,
  resolve: ResolveOwner,
): Promise<{ target: EventTarget | null } | null> {
  const isNewest = newestProbe(chatId);
  asking.set(chatId, ownerDeviceId);
  try {
    const target = await resolve(chatId, ownerDeviceId);
    if (!isNewest() || (target && "unavailable" in target)) return null;
    return { target };
  } finally {
    if (isNewest()) asking.delete(chatId);
  }
}

/** The configured target that can take a local chat (Move to server), or why there is none. */
async function resolveMoveTarget(): Promise<{ target: EventTarget } | { reason: string }> {
  let reason: string | null = null;
  const target = await firstFrom(async (c) => {
    const answer = await c.moveTarget?.();
    if (!answer) return null;
    if (!("unavailable" in answer)) return answer;
    reason ??= answer.unavailable;
    return null;
  });
  if (target) return { target: adapt(target) };
  if (reason) return { reason };
  return {
    reason: (await hasMoveHost())
      ? "The server cannot take chats right now."
      : "No server is configured.",
  };
}

const offersHost = async (c: OwnedAgentRemoteChat): Promise<boolean> =>
  c.moveTarget !== undefined && (c.hasHost ? await c.hasHost() : true);

/** Whether any host is configured that chats could move to (no host is contacted). */
export async function hasMoveHost(): Promise<boolean> {
  return (await firstFrom(offersHost)) ?? false;
}

/** Whether one specific chat can be moved to a configured host: a chat owned by another device or
 *  host cannot be handed off from here. */
export async function canMoveChatToServer(
  chat: Pick<ChatSummary, "chatId" | "owner">,
): Promise<boolean> {
  const can = await firstFrom(
    async (c) =>
      (await offersHost(c)) &&
      (!c.canMoveChat || (await c.canMoveChat({ chatId: chat.chatId, owner: chat.owner ?? null }))),
  );
  return can ?? false;
}

/** Subscribe to anything that can change `hasMoveHost()` or who serves a followed chat: a
 *  remote-chat contribution being registered/unregistered, or the configured host list changing. */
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

/** The transcript of a followed chat has no answer controls: pending questions and permission rows
 *  in it are cancelled summaries. Its open cards are the pinned ones (`remote-cards.ts`). */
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

/** What the transcript shows after these events; the cards are kept apart (`remote-cards.ts`). */
function folded(chat: Chat, events: readonly AgentEvent[]): Chat {
  const now = Date.now();
  let next = chat;
  for (const event of events) next = reduceEvent(next, event, now);
  return muteFollowerCards({
    ...next,
    pendingPermissions: [],
    secretRequest: null,
    secretRun: null,
    cardWaits: {},
  });
}

/** The chat with what its owner takes from here. One that can be written to is not called read-only. */
function taking(chat: Chat, takes: FollowSnapshot["takes"]): Chat {
  const { remoteTakes: _was, ...rest } = chat;
  if (!takes) return rest;
  const readOnly = !takes.noMessages && chat.localNotice === CHAT_OWNERSHIP_REFUSED_NOTICE;
  return { ...rest, remoteTakes: takes, localNotice: readOnly ? null : chat.localNotice };
}

/** The host's note as this pane's transcript, not live by itself: the follow says when it is.
 *  `running`: the host is in a turn, so the last message of the note with no answer is the one being
 *  answered (a note reads it as finished). */
function followedChat(
  existing: Chat,
  markdown: string,
  target: EventTarget,
  running: boolean,
): Chat {
  const base = chatFromNote(parseChatNote(markdown), { projectPath: existing.projectPath });
  const last = base.turns[base.turns.length - 1];
  const waiting = running && last?.user && !last.user.unsent && last.status === "completed";
  const answered = last?.blocks.some((b) => b.kind !== "steer");
  const goesOn = last?.blocks[last.blocks.length - 1]?.kind === "steer";
  const turns =
    waiting && (!answered || goesOn)
      ? [
          ...base.turns.slice(0, -1),
          { ...last, status: "running" as const, startedAt: last.startedAt, finishedAt: null },
        ]
      : base.turns;
  const chat = readOnlyChat({
    ...base,
    turns,
    ownershipRefused: existing.ownershipRefused,
    localNotice: existing.localNotice,
  });
  return {
    ...taking(chat, existing.remoteTakes),
    ...(existing.remotePending ? { remotePending: existing.remotePending } : {}),
    remoteInfo: infoOf(target),
    remoteFollowing: false,
    remoteError: null,
  };
}

/** The session still serves its chat: not replaced, the tab open, the chat still another device's. */
const isCurrent = (session: Session) =>
  sessions.get(session.chatId) === session &&
  useAgentStore.getState().chats[session.chatId]?.ownershipRefused === true;

const midTurn = (state: string) => !["idle", "ended", "error"].includes(state);

/** An event after which the host's note holds what came before it: a turn that ended, or a message
 *  the agent took (the part of the reply before it is written then). */
const settlesNote = (event: AgentEvent) =>
  event.type === "turn-finished" || event.type === "message-received";

/** What shows is not live any more; the session is tried again at the next turn's end or when the
 *  host comes back. */
function fail(session: Session, e: unknown) {
  if (!isCurrent(session)) return;
  session.failed = true;
  setChat(session.chatId, (chat) => ({
    ...chat,
    remoteFollowing: false,
    remoteError: errorText(e),
  }));
}

/** Reads the host's note and shows it with the events that came meanwhile on top: one read at a
 *  time per session. `held` are the events it starts with. */
async function readNote(session: Session, held: Envelope[] = []): Promise<void> {
  const { chatId, target } = session;
  session.held = held;
  // what the read must cover: the events already waiting are newer than any note (`held`)
  let running = held.length > 0 || session.refreshAtTurnEnd;
  try {
    for (;;) {
      const { markdown } = await target.read(chatId);
      if (!isCurrent(session)) return;
      const settled = session.held.map((e) => settlesNote(e.event)).lastIndexOf(true);
      if (settled >= 0) {
        // whether this note was written before or after that event is unknown: one read after it
        // is sure to hold everything up to it
        running = session.held[settled]!.event.type === "message-received";
        session.held = session.held.slice(settled + 1);
        session.refreshAtTurnEnd = false;
        continue;
      }
      const events = session.held.map((e) => e.event);
      session.held = null;
      session.failed = false;
      setChat(chatId, (chat) => ({
        ...folded(followedChat(chat, markdown, target, running || events.length > 0), events),
        // the host has just answered over a live subscription
        remoteInfo: { ...infoOf(target), state: "remote-online" },
        remoteFollowing: true,
      }));
      takeUpTexts(chatId, markdown);
      return;
    }
  } catch (e) {
    session.held = null;
    fail(session, e);
  }
}

/** One event of the live follow, in order: a repeated one is dropped, a missed one is asked for. */
function onFollowEvent(session: Session, envelope: Envelope) {
  if (!isCurrent(session)) return;
  if (session.early) {
    session.early.push(envelope);
    return;
  }
  if (envelope.seq <= session.cursor.afterSeq) return;
  if (envelope.seq > session.cursor.afterSeq + 1) {
    // While a note is read the events that wait would be lost with the session: start over. Else
    // the host replays what was missed, or says that it cannot.
    startFollow(session.chatId, session.target, session.held ? undefined : session.cursor);
    return;
  }
  session.cursor = { ...session.cursor, afterSeq: envelope.seq };
  // at once, whatever the transcript waits for: a card holds the agent up
  cardEvent(session.chatId, envelope.event);
  if (session.held) {
    session.held.push(envelope);
    return;
  }
  const { event } = envelope;
  if (session.failed) {
    if (settlesNote(event)) void readNote(session);
    return;
  }
  // the text of the message is only in the note
  if (event.type === "message-received") {
    session.refreshAtTurnEnd = true;
    void readNote(session);
    return;
  }
  const chat = useAgentStore.getState().chats[session.chatId];
  if (!chat) return;
  const next = folded(chat, [event]);
  const opened = next.turns.length > chat.turns.length;
  if (opened && !next.turns[next.turns.length - 1]!.user) {
    // a turn began and no event says what the user asked: the note does, since the send
    void readNote(session, [envelope]);
    return;
  }
  setChat(session.chatId, () => next);
  if (event.type === "turn-finished" && session.refreshAtTurnEnd) {
    session.refreshAtTurnEnd = false;
    void readNote(session);
  }
}

/** Subscribe `chatId` to `target`'s follow stream; replaces any existing subscription. Without
 *  `after` it follows from now and shows the host's note; with it the host sends what came after
 *  that event. `noteInHand`: the transcript already is the host's note (Move to server). */
export function startFollow(
  chatId: string,
  target: EventTarget,
  after?: RemoteFollowCursor,
  noteInHand = false,
): void {
  const refreshAtTurnEnd = sessions.get(chatId)?.refreshAtTurnEnd ?? false;
  stopFollow(chatId, true);
  const session: Session = {
    chatId,
    target,
    stop: null,
    cursor: after ?? { afterSeq: 0 },
    early: [],
    held: null,
    refreshAtTurnEnd,
    failed: false,
  };
  sessions.set(chatId, session);
  followCards(chatId, target);
  const handlers = {
    onSnapshot: (snapshot: FollowSnapshot) => {
      if (!isCurrent(session)) return;
      setChat(chatId, (chat) => ({
        ...taking(chat, snapshot.takes),
        remoteInfo: infoOf(target, snapshot),
        remoteFollowing: true,
        remoteError: null,
      }));
      const early = session.early ?? [];
      session.early = null;
      if (after && !snapshot.resync) {
        session.cursor = { ...session.cursor, stream: snapshot.stream };
        for (const envelope of snapshot.events) onFollowEvent(session, envelope);
      } else {
        session.cursor = { afterSeq: snapshot.afterSeq, stream: snapshot.stream };
        // what the running turn did before this moment is neither in the note nor in an event to
        // come
        session.refreshAtTurnEnd = midTurn(snapshot.state);
        if (!noteInHand || snapshot.resync) void readNote(session);
      }
      // (a gap in the events above started another subscription: its own snapshot has the list)
      if (sessions.get(chatId) === session) cardList(chatId, snapshot.openCards);
      for (const envelope of early) onFollowEvent(session, envelope);
    },
    onEvent: (envelope: { chatId: string; seq: number; event: AgentEvent }) => {
      if (envelope.chatId && envelope.chatId !== chatId) return;
      onFollowEvent(session, envelope);
    },
    onResync: (snapshot: FollowSnapshot) => {
      if (!isCurrent(session)) return;
      if (snapshot.resync) {
        // the host dropped this subscription, or is past what it can replay: start over
        startFollow(chatId, target);
        return;
      }
      setChat(chatId, (chat) => ({
        ...taking(chat, snapshot.takes),
        remoteInfo: infoOf(target, snapshot),
        remoteFollowing: !session.failed,
      }));
      for (const envelope of snapshot.events) onFollowEvent(session, envelope);
      if (sessions.get(chatId) === session) cardList(chatId, snapshot.openCards);
    },
  };
  void target
    .follow({ chatId, ...after }, handlers)
    .then((stop) => {
      if (isCurrent(session)) {
        session.stop = stop;
        return;
      }
      // superseded or closed while connecting: stop the late subscription at once
      if (sessions.get(chatId) === session) sessions.delete(chatId);
      try {
        stop();
      } catch {
        // ignore
      }
    })
    .catch((e) => fail(session, e));
}

/** Shows where the owner of a followed chat is signed in to its MCP servers; null where it cannot be. */
export function remoteMcpSignIn(chatId: string): (() => void) | null {
  const target = sessions.get(chatId)?.target;
  return target?.signInToMcp ? () => target.signInToMcp?.() : null;
}

export function stopFollow(chatId: string, keepPending = false): void {
  const session = sessions.get(chatId);
  if (!session) return;
  sessions.delete(chatId);
  if (!keepPending) dropCards(chatId);
  try {
    session.stop?.();
  } catch {
    // ignore teardown errors
  }
  if (!keepPending) {
    setChat(chatId, (chat) => ({ ...chat, remoteFollowing: false }));
  }
}

/** Follow the hosts' connections and who offers hosts (the Server feature going off, or on again):
 *  one subscription for the store's lifetime, torn down in tests. */
function watchRemoteAvailability() {
  if (availabilityWatch) return;
  const offChanged = onMoveAvailabilityChanged(() => {
    void reattachRemoteChats();
  });
  const offLost = onRemoteHostDisconnected(markHostOffline);
  availabilityWatch = () => {
    offChanged();
    offLost();
  };
}

/** The connection to a host is gone. Its chats keep their subscription: the server feature asks for
 *  it again when the host is back, from the last event. */
function markHostOffline(ownerDeviceId: string) {
  for (const { chatId, remoteInfo } of Object.values(useAgentStore.getState().chats)) {
    if (remoteInfo?.ownerDeviceId === ownerDeviceId) markOffline(chatId);
  }
}

/** The owner's name stays, so the chat is followed again when its host is back. */
function markOffline(chatId: string) {
  setChat(chatId, (chat) =>
    chat.remoteInfo
      ? {
          ...chat,
          remoteInfo: { ...chat.remoteInfo, state: "remote-offline" },
          remoteFollowing: false,
        }
      : chat,
  );
}

/** Nobody serves the chat's owner any more (the server was forgotten, the Server feature is off):
 *  what its last follow failed with says nothing now. */
function notServed(chatId: string) {
  stopFollow(chatId);
  markOffline(chatId);
  setChat(chatId, (chat) => (chat.remoteError ? { ...chat, remoteError: null } : chat));
}

/** The host list or a connection changed: the hosts of the open chats are asked for again, also one
 *  that has not answered its first question yet. A chat
 *  that is not live is followed when its host answers, and one whose host nobody serves any more
 *  (the server was forgotten) stops being live. */
async function reattachRemoteChats() {
  const resolve = oncePerOwner();
  const { chats, notes } = useAgentStore.getState();
  await Promise.all(
    Object.values(chats).map(async ({ chatId, remoteInfo, ownershipRefused }) => {
      // (nobody could say who serves it when it was opened: its note still names the owner)
      const named = ownershipRefused ? notes[chatId]?.meta.owner : null;
      const owner = asking.get(chatId) ?? remoteInfo?.ownerDeviceId ?? named;
      if (!owner) return;
      const session = sessions.get(chatId);
      if (!session || session.failed) {
        await attachRemoteChat(chatId, owner, resolve);
        return;
      }
      const answer = await askOwner(chatId, owner, resolve);
      if (!answer || !isCurrent(session)) return;
      const { target } = answer;
      if (!target) notServed(chatId);
      else if (target.state === "remote-online") {
        // (a subscription the host has not answered yet says itself when it is live)
        const live = !session.failed && session.early === null;
        setChat(chatId, (chat) =>
          chat.remoteInfo?.state === "remote-online"
            ? chat
            : { ...chat, remoteInfo: infoOf(target), remoteFollowing: live },
        );
      }
    }),
  );
}

/** Resolve the chat's remote owner and start following it read-only (pane load path). An
 *  offline owner keeps the read-only history and chip with no subscription and no error; the
 *  availability watcher re-probes when the host comes online. */
export async function attachRemoteChat(
  chatId: string,
  ownerDeviceId: string | null,
  resolve: ResolveOwner = resolveRemoteTarget,
): Promise<EventTarget | null> {
  if (!ownerDeviceId) return null;
  // before the first answer: a host that comes up meanwhile is asked again
  watchRemoteAvailability();
  const answer = await askOwner(chatId, ownerDeviceId, resolve);
  // the tab was closed, or the chat came back to this device, while its host was asked
  if (!answer || !useAgentStore.getState().chats[chatId]?.ownershipRefused) return null;
  const { target } = answer;
  if (!target) {
    notServed(chatId);
    return null;
  }
  setChat(chatId, (chat) => ({
    ...chat,
    remoteInfo: infoOf(target),
    remoteError: null,
  }));
  if (target.state === "remote-online") startFollow(chatId, target);
  return target;
}

/** Attach a read-only chat to its owner when it is not followed there yet (restore, opening a known
 *  saved tab, a chat another device took): an online target subscribes fresh, an offline one only
 *  gets the chip and the watcher re-probes when the host comes online. */
export function ensureRemoteChatAttached(
  chatId: string,
  ownerDeviceId: string | null,
  resolve?: ResolveOwner,
): void {
  if (!ownerDeviceId || asking.get(chatId) === ownerDeviceId) return;
  const chat = useAgentStore.getState().chats[chatId];
  if (!chat) return;
  const session = sessions.get(chatId);
  if (chat.remoteInfo?.ownerDeviceId === ownerDeviceId && session && !session.failed) return;
  void attachRemoteChat(chatId, ownerDeviceId, resolve);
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
  const requestId = crypto.randomUUID();
  pendingRequests.set(chatId, requestId);
  setChat(chatId, (chat) => ({ ...chat, remotePending: "taking-over", remoteError: null }));
  try {
    const done = await target.takeOver(chatId, requestId);
    if (pendingRequests.get(chatId) !== requestId) return; // cancelled before the answer
    pendingRequests.delete(chatId);
    cancelling.delete(chatId);
    stopFollow(chatId);
    // the note on disk may have said it first, and the user may have gone on since
    if (useAgentStore.getState().chats[chatId]?.ownershipRefused)
      adoptOwnedNote(chatId, done.markdown);
  } catch (e) {
    if (pendingRequests.get(chatId) !== requestId) return;
    pendingRequests.delete(chatId);
    cancelling.delete(chatId);
    setChat(chatId, (chat) => ({
      ...chat,
      remotePending: undefined,
      remoteError: errorText(e),
    }));
    // only the answer may have been lost: when the note here names this device, the chat is its own
    void refreshOwnership(chatId);
  }
}

/** Cancel a pending Take over on the host before it writes ownership; the Cancel control stays
 *  busy until the host acknowledges. A host that was already committing answers false and the
 *  take's own reply lands normally. */
export async function cancelPendingRemote(chatId: string): Promise<void> {
  const requestId = pendingRequests.get(chatId);
  const target = sessions.get(chatId)?.target;
  if (!requestId || !target || cancelling.has(chatId)) return;
  cancelling.add(chatId);
  setChat(chatId, (chat) => ({ ...chat, remotePending: "cancelling-take-over" }));
  try {
    const cancelled = await target.cancelTakeOver(chatId, requestId);
    if (pendingRequests.get(chatId) !== requestId) return;
    if (cancelled) {
      pendingRequests.delete(chatId);
      setChat(chatId, (chat) => ({ ...chat, remotePending: undefined, remoteError: null }));
    } else {
      setChat(chatId, (chat) => ({ ...chat, remotePending: "taking-over" }));
    }
  } catch (e) {
    if (pendingRequests.get(chatId) !== requestId) return;
    setChat(chatId, (chat) => ({
      ...chat,
      remotePending: "taking-over",
      remoteError: errorText(e),
    }));
  } finally {
    cancelling.delete(chatId);
  }
}

/** The one record of a move: the history list and a tab opened meanwhile read it. */
function setMoving(chatId: string, moving: boolean, error: string | null) {
  useAgentStore.setState((s) => {
    const { [chatId]: _was, ...others } = s.movingToServer;
    return { movingToServer: moving ? { ...others, [chatId]: true } : others };
  });
  setChat(chatId, (chat) => ({
    ...chat,
    remotePending: moving ? "moving-to-server" : undefined,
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
    setMoving(chatId, true, null);
    try {
      const found = await resolveMoveTarget();
      if (!("target" in found)) throw new Error(found.reason);
      const { target } = found;
      // the open pane's debounced saver must land before the handoff reads the note
      await flushAgentChat(chatId);
      const done = await target.moveToServer(chatId);
      if (useAgentStore.getState().chats[chatId]) {
        watchRemoteAvailability();
        makeReadOnly(chatId);
        setChat(chatId, (chat) => followedChat(chat, done.markdown, target, false));
        takeUpTexts(chatId, done.markdown);
        if (target.state === "remote-online") startFollow(chatId, target, undefined, true);
      }
      setMoving(chatId, false, null);
      return { ok: true };
    } catch (e) {
      const error = errorText(e);
      setMoving(chatId, false, error);
      return { ok: false, error };
    } finally {
      moveInFlight.delete(chatId);
    }
  })();
  moveInFlight.set(chatId, run);
  return run;
}

/** Route a chat action (rename, pin, unpin, archive, unarchive, delete) to the chat's remote
 *  owner; `handled: false` means the chat is local and the caller uses its own path. `reason`: the
 *  chat stays as it is because of who owns it (the owner is away, or it is another one by now). Any
 *  other failure throws, as it does for a local chat. `resolve`: `oncePerOwner()` for a pass over
 *  many chats. */
export async function routeRemoteChatAction(
  chat: Pick<ChatSummary, "chatId" | "owner">,
  action: string,
  title?: string,
  resolve: ResolveOwner = resolveRemoteTarget,
): Promise<{ handled: boolean; summary?: unknown; reason?: string }> {
  const target = await resolve(chat.chatId, chat.owner ?? null);
  if (!target) return { handled: false };
  if ("unavailable" in target) return { handled: true, reason: target.unavailable };
  if (target.state !== "remote-online") {
    return { handled: true, reason: "Owner is offline — actions are unavailable." };
  }
  try {
    const reply = await target.action(chat.chatId, action, title);
    return { handled: true, summary: reply.summary };
  } catch (e) {
    const reason = errorText(e);
    if (!isOwnershipRefusal(reason)) throw e;
    return { handled: true, reason };
  }
}

/** Who runs the chat, while it is followed. */
export const followedTarget = (chatId: string): EventTarget | null =>
  sessions.get(chatId)?.target ?? null;

/** Stops the turn its host runs. What the pane shows follows from the host's events. */
export async function stopRemoteChat(chatId: string): Promise<void> {
  const target = sessions.get(chatId)?.target;
  if (!target) return;
  const was = useAgentStore.getState().chats[chatId]?.state ?? "ended";
  setChat(chatId, (chat) => ({ ...chat, state: "cancelling", remoteError: null }));
  try {
    await target.action(chatId, "stop");
  } catch (e) {
    setChat(chatId, (chat) => ({ ...chat, remoteError: errorText(e) }));
  }
  // the turn's end comes as an event; "Stopping" never waits for one that may not come
  setChat(chatId, (chat) => (chat.state === "cancelling" ? { ...chat, state: was } : chat));
}

/** Test seam: clear every session and pending token. */
export function resetRemoteChatsForTests(): void {
  for (const id of Array.from(sessions.keys())) stopFollow(id);
  sessions.clear();
  pendingRequests.clear();
  cancelling.clear();
  asking.clear();
  availabilityWatch?.();
  availabilityWatch = null;
  moveInFlight.clear();
}
