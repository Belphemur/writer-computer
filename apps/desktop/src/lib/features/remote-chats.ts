// Remote chats contributed by features (`agentRemoteChats`, SPECs/server-mode-spec.md §3.6): a
// chat owned by another device (a host) is followed live and can be taken over or moved here.
// The `server` feature contributes the entry when it is on and a host is configured; the agent
// pane reads this registry and names no feature (docs/consolidation.md: registry over per-case
// branches). This file is core and imports no feature.
import { logger } from "@/lib/logger";
import { OwnedRegistry } from "@/lib/owned-registry";

/** One control event as the follow stream carries it (the agent pane narrows it to its AgentEvent). */
export type RemoteFollowEvent = { type: string } & Record<string, unknown>;

/** One follow event envelope from the host snapshot or push. */
export interface RemoteEventEnvelope<E = RemoteFollowEvent> {
  chatId: string;
  seq: number;
  event: E;
}

/** The host's follow snapshot (`control/protocol.rs` `FollowSnapshot`). */
export interface RemoteFollowSnapshot<E = RemoteFollowEvent> {
  chatId: string;
  ownerDeviceId: string;
  ownerEpoch: number;
  summary?: unknown;
  state: string;
  sessionId?: string | null;
  afterSeq: number;
  /** The run of the host's session `afterSeq` counts in: a number of another run means nothing. */
  stream?: string | null;
  events: RemoteEventEnvelope<E>[];
  resync: boolean;
  /** The events that opened the cards open now, read after `events`. Null: the host does not say. */
  openCards?: E[] | null;
  /** What can be sent to the chat from here. Null: the host takes no message from here. */
  takes?: RemoteChatTakes | null;
}

/** What the chat's model does not read, each as the sentence the user gets. Absent: it reads it, or
 *  nobody knows (the file is offered, and a refusal shown). */
export interface RemoteChatTakes {
  /** Set: the owner takes no message at all now, and why. */
  noMessages?: string | null;
  noImages?: string | null;
  noPdfs?: string | null;
}

/** A message to a chat its owner runs. */
export interface RemoteChatMessage {
  chatId: string;
  /** A UUID: the same one again never sends twice and gets the first answer. */
  messageId: string;
  text: string;
  /** What the agent reads, when that is more than `text`. */
  prompt?: string | null;
  /** The context refs of the message, its pictures and PDFs aside. */
  context: unknown[];
  /** The vault paths of its pictures and PDFs. */
  files: string[];
  /** The answer to this same message was lost before. */
  again: boolean;
}

/** What a card of the chat shows (`agent/cards.rs` `CardView`): the pane draws it as it is told. */
export interface RemoteCardView {
  title: string;
  blocks: RemoteCardBlock[];
  offers: { choice: RemoteCardChoice; label: string }[];
  /** Names of secrets the card needs a value for. */
  wants: string[];
}
export type RemoteCardBlock =
  | { type: "text" | "agent-says"; text: string }
  | { type: "code"; lang: string; text: string };
export type RemoteCardChoice =
  | "yes"
  | "yes-stricter"
  | "for-chat"
  | "always"
  | "no"
  | "mute"
  | { option: number };
/** One choice, or the picked options of each question, from 0. */
export type RemoteCardReply = { chose: RemoteCardChoice } | { picked: number[][] };

/** What became of something the user sent to the owner: the answer to a card (how the card ended
 *  comes with the chat's events), or a message. */
export type RemoteAnswer =
  | { state: "taken" }
  /** The user said no to the app's own question, or took the message back: nothing was sent. */
  | { state: "cancelled" }
  | { state: "refused"; message: string }
  /** No answer came back: whether it counts is not known. */
  | { state: "unknown"; message: string };

/** Where a follow stands: the last event seen and the stream it is in. */
export type RemoteFollowCursor = Pick<RemoteFollowSnapshot, "afterSeq" | "stream">;

export interface RemoteFollowHandlers<E = RemoteFollowEvent> {
  onSnapshot: (snapshot: RemoteFollowSnapshot<E>) => void;
  onEvent: (envelope: RemoteEventEnvelope<E>) => void;
  onResync: (snapshot: RemoteFollowSnapshot<E>) => void;
}

export interface RemoteReadResult {
  markdown: string;
  summary: unknown;
}

export interface RemoteActionReply {
  summary?: unknown;
}

export interface RemoteTakeoverResult {
  markdown: string;
  epoch: number;
}

/** One reachable owner of a chat: its follow stream, routed actions and handoff operations. */
export interface AgentRemoteChat<E = RemoteFollowEvent> {
  ownerDeviceId: string;
  ownerName?: string;
  hostName?: string;
  state: "remote-online" | "remote-offline";
  /** Subscribe to the live follow; the returned disposer stops it. */
  follow(
    opts: { chatId: string } & Partial<RemoteFollowCursor>,
    handlers: RemoteFollowHandlers<E>,
  ): Promise<() => void>;
  /** Read the note bytes for a follow resync. */
  read(chatId: string): Promise<RemoteReadResult>;
  /** What an open card shows; null for one that waits for nobody any more. */
  viewCard(chatId: string, cardId: string): Promise<RemoteCardView | null>;
  /** The user's answer to an open card. One that lasts is confirmed by the app first. */
  answerCard(chatId: string, cardId: string, reply: RemoteCardReply): Promise<RemoteAnswer>;
  /** Sends a message with its files; `onProgress` says how many of their bytes are there. A
   *  rejection: it never went. */
  send(
    message: RemoteChatMessage,
    onProgress: (sent: number, total: number) => void,
  ): Promise<RemoteAnswer>;
  /** Takes a message back: `true` when it will not go, `false` when it may have. */
  cancelSend(messageId: string): Promise<boolean>;
  /** What tells each of these vault files from a changed one at the same path; null: not known. */
  fileStamps(paths: string[]): Promise<(string | null)[]>;
  /** A picture that the chat's note names, as the owner has it: a `data:` URL. Null: this vault has
   *  the same one. */
  picture(chatId: string, path: string): Promise<string | null>;
  /** Open the window where the user types the value of a secret a card wants. */
  enterSecret(name: string): Promise<void>;
  /** Show where the owner's agents are signed in to their MCP servers. Absent: not from here. */
  signInToMcp?(): void;
  /** Route a chat action (rename, pin, unpin, archive, unarchive, delete, stop) to the owner. */
  action(chatId: string, action: string, title?: string): Promise<RemoteActionReply>;
  /** Take the chat over from its owner (becomes editable here); `requestId` is the host
   *  cancellation key (`cancelTakeOver`). */
  takeOver(chatId: string, requestId: string): Promise<RemoteTakeoverResult>;
  /** Cancel an in-flight Take over by its request id: `true` when the host aborted it before
   *  ownership moved, `false` when it was already committing. */
  cancelTakeOver(chatId: string, requestId: string): Promise<boolean>;
  /** Hand a locally-owned chat to the owner (Move to server). */
  moveToServer(chatId: string): Promise<RemoteTakeoverResult>;
}

/** The owner asked for; `unavailable` when there is one that cannot serve, or whether there is one is
 *  not known now, with the sentence that tells the user why; null when there is none. */
export type RemoteChatAnswer<E = RemoteFollowEvent> =
  | AgentRemoteChat<E>
  | { unavailable: string }
  | null;

export interface AgentRemoteChatContribution<E = RemoteFollowEvent> {
  /** `<feature id>.<name>`. */
  id: string;
  /** The remote owner of `chatId` when `ownerDeviceId` is one this feature serves; null otherwise.
   *  `unavailable` when that could not be found out: what a pane shows then stays. */
  remoteChat(args: {
    chatId: string;
    ownerDeviceId: string | null;
  }): Promise<RemoteChatAnswer<E>> | RemoteChatAnswer<E>;
  /** A configured owner that can take a locally-owned chat (Move to server). */
  moveTarget?(): Promise<RemoteChatAnswer<E>> | RemoteChatAnswer<E>;
  /** Cheap check whether any owner is configured (no host probe or connection). */
  hasHost?(): Promise<boolean> | boolean;
  /** Whether this chat can be moved to a configured owner: false when it is owned by another
   *  device/host (a desktop handoff requires this device to own the note). */
  canMoveChat?(args: { chatId: string; owner: string | null }): Promise<boolean> | boolean;
}

export type OwnedAgentRemoteChat = AgentRemoteChatContribution & { owner: string };

export const agentRemoteChatContributions = new OwnedRegistry<OwnedAgentRemoteChat>();

/** One notification of the core bus: the server feature publishes, the agent store listens, and
 *  neither imports the other. */
function bus<A extends unknown[], R = void>() {
  const listeners = new Set<(...args: A) => R>();
  /** What each listener answers. */
  const ask = (...args: A): R[] => {
    const answers: R[] = [];
    for (const fn of listeners) {
      try {
        answers.push(fn(...args));
      } catch (e) {
        // a broken listener never breaks the notification
        logger.warn("app", `a remote-chats listener failed: ${String(e)}`);
      }
    }
    return answers;
  };
  return {
    on(fn: (...args: A) => R): () => void {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    ask,
    notify(...args: A): void {
      ask(...args);
    },
  };
}

/** A chat the host took over from this desktop (`ownership.request` accepted, Matrix `/take`):
 *  the open pane goes read-only with a "Moved to server" notice. */
const chatMoved = bus<[chatId: string]>();
export const onChatMovedToServer = chatMoved.on;
export const notifyChatMovedToServer = chatMoved.notify;

/** The configured-server list changed (a host was added, paired, updated or removed) or a host
 *  came online: "Move to server" and the chats that are not live are looked at again. */
const hostsChanged = bus<[]>();
export const onRemoteHostsChanged = hostsChanged.on;
export const notifyRemoteHostsChanged = hostsChanged.notify;

/** A chat given to a host is this desktop's again: the host did not take it. A listener answers
 *  whether it shows `message`: where the chat is open, or where its move was asked for. Null: another
 *  window says it. */
const chatReturned = bus<[chatId: string, message: string | null], boolean>();
export const onChatReturned = chatReturned.on;
/** Whether someone shows the message; the caller tells the user otherwise. */
export const notifyChatReturned = (chatId: string, message: string | null): boolean =>
  chatReturned.ask(chatId, message).includes(true);

/** The connection to the host with this device id (a chat note's owner) is lost. */
const hostDisconnected = bus<[ownerDeviceId: string]>();
export const onRemoteHostDisconnected = hostDisconnected.on;
export const notifyRemoteHostDisconnected = hostDisconnected.notify;
