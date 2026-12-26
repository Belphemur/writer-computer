// Remote chats contributed by features (`agentRemoteChats`, SPECs/server-mode-spec.md §3.6): a
// chat owned by another device (a host) is followed live and can be taken over or moved here.
// The `server` feature contributes the entry when it is on and a host is configured; the agent
// pane reads this registry and names no feature (docs/consolidation.md: registry over per-case
// branches). This file is core and imports no feature.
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
  events: RemoteEventEnvelope<E>[];
  resync: boolean;
}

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
    opts: { chatId: string; afterSeq?: number },
    handlers: RemoteFollowHandlers<E>,
  ): Promise<() => void>;
  /** Read the note bytes for a follow resync. */
  read(chatId: string): Promise<RemoteReadResult>;
  /** Route a chat action (rename, pin, unpin, archive, unarchive, delete) to the owner. */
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

export interface AgentRemoteChatContribution<E = RemoteFollowEvent> {
  /** `<feature id>.<name>`. */
  id: string;
  /** The remote owner of `chatId` when `ownerDeviceId` is one this feature serves; null otherwise. */
  remoteChat(args: {
    chatId: string;
    ownerDeviceId: string | null;
  }): Promise<AgentRemoteChat<E> | null> | AgentRemoteChat<E> | null;
  /** A configured owner that can take a locally-owned chat (Move to server), if any. */
  moveTarget?(): Promise<AgentRemoteChat<E> | null> | AgentRemoteChat<E> | null;
  /** Cheap check whether any owner is configured (no host probe or connection). */
  hasHost?(): Promise<boolean> | boolean;
  /** Whether this chat can be moved to a configured owner: false when it is owned by another
   *  device/host (a desktop handoff requires this device to own the note). */
  canMoveChat?(args: { chatId: string; owner: string | null }): Promise<boolean> | boolean;
}

export type OwnedAgentRemoteChat = AgentRemoteChatContribution & { owner: string };

export const agentRemoteChatContributions = new OwnedRegistry<OwnedAgentRemoteChat>();

/** A chat the host took over from this desktop (`ownership.request` accepted, Matrix `/take`):
 *  the open pane goes read-only with a "Moved to server" notice. Published by the server
 *  feature's `chat-moved` event listener; the agent store listens (core bus, no cross-feature
 *  import). */
type ChatMovedListener = (chatId: string) => void;
const chatMovedListeners = new Set<ChatMovedListener>();

export function onChatMovedToServer(fn: ChatMovedListener): () => void {
  chatMovedListeners.add(fn);
  return () => chatMovedListeners.delete(fn);
}

export function notifyChatMovedToServer(chatId: string): void {
  for (const fn of chatMovedListeners) {
    try {
      fn(chatId);
    } catch {
      // a broken listener never breaks the notification
    }
  }
}

/** A chat given to a host is this desktop's again: the host did not take it. A listener answers
 *  whether it shows `message` where the chat is open. */
type ChatReturnedListener = (chatId: string, message: string) => boolean;
const chatReturnedListeners = new Set<ChatReturnedListener>();

export function onChatReturned(fn: ChatReturnedListener): () => void {
  chatReturnedListeners.add(fn);
  return () => chatReturnedListeners.delete(fn);
}

/** Whether an open chat shows the message; the caller tells the user otherwise. */
export function notifyChatReturned(chatId: string, message: string): boolean {
  let shown = false;
  for (const fn of chatReturnedListeners) {
    try {
      shown = fn(chatId, message) || shown;
    } catch {
      // a broken listener never breaks the notification
    }
  }
  return shown;
}

/** The configured-server list changed (a host was added, paired, updated or removed): the
 *  history list re-evaluates whether "Move to server" is available. Published by the server
 *  feature's `hosts-changed` event listener (core bus, no cross-feature import). */
type HostsChangedListener = () => void;
const hostsChangedListeners = new Set<HostsChangedListener>();

export function onRemoteHostsChanged(fn: HostsChangedListener): () => void {
  hostsChangedListeners.add(fn);
  return () => hostsChangedListeners.delete(fn);
}

export function notifyRemoteHostsChanged(): void {
  for (const fn of hostsChangedListeners) {
    try {
      fn();
    } catch {
      // a broken listener never breaks the notification
    }
  }
}
