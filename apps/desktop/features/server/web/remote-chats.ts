// The `server` feature's `agentRemoteChats` entry (SPECs/server-mode-spec.md §3.6): a chat owned
// by a configured host resolves to a remote chat target whose follow/read/action/handoff methods
// run over the persistent control connection. Off or with no matching host configured it returns
// null (the pane stays local-only).
import { openSettings } from "@/hooks/editor-api";
import { logger } from "@/lib/logger";
import { notifyRemoteHostDisconnected } from "@/lib/features/remote-chats";
import type {
  AgentRemoteChat,
  AgentRemoteChatContribution,
  RemoteActionReply,
  RemoteAnswer,
  RemoteCardReply,
  RemoteCardView,
  RemoteChatMessage,
  RemoteEventEnvelope,
  RemoteFollowCursor,
  RemoteFollowEvent,
  RemoteFollowHandlers,
  RemoteFollowSnapshot,
  RemoteReadResult,
  RemoteTakeoverResult,
} from "@/lib/features/remote-chats";
import { SERVER_SECTION_ID } from "./index";
import * as ipc from "./ipc";
import { askForMcp } from "./stores/asked-step-store";

type ServerRemoteChat = AgentRemoteChat<RemoteFollowEvent>;

const snapshotOf = (raw: ipc.FollowSnapshot): RemoteFollowSnapshot => ({
  chatId: raw.chatId,
  ownerDeviceId: raw.ownerDeviceId,
  ownerEpoch: raw.ownerEpoch,
  ...(raw.summary ? { summary: raw.summary } : {}),
  state: raw.state,
  ...(raw.sessionId ? { sessionId: raw.sessionId } : {}),
  afterSeq: raw.afterSeq,
  ...(raw.stream ? { stream: raw.stream } : {}),
  events: raw.events.map((e) => ({
    chatId: e.chatId,
    seq: e.seq,
    event: e.event as unknown as RemoteFollowEvent,
  })),
  resync: raw.resync,
  openCards: (raw.openCards as unknown as RemoteFollowEvent[] | null | undefined) ?? null,
  takes: raw.takes ?? null,
});

const targetFor = (
  host: ipc.HostRecord,
  state: "remote-online" | "remote-offline",
  hostName: string,
): ServerRemoteChat => ({
  ownerDeviceId: host.deviceId,
  ownerName: hostName,
  hostName: host.name,
  state,
  async follow(
    opts: { chatId: string } & Partial<RemoteFollowCursor>,
    handlers: RemoteFollowHandlers<RemoteFollowEvent>,
  ): Promise<() => void> {
    let subscriptionId: number | null = null;
    const pendingEvents: ipc.FollowEventPayload[] = [];
    const pendingResyncs: ipc.FollowResyncPayload[] = [];
    const deliverEvent = (p: ipc.FollowEventPayload) => {
      if (p.hostId !== host.id) return;
      if (subscriptionId === null) {
        pendingEvents.push(p);
        return;
      }
      if (p.subscriptionId !== subscriptionId) return;
      const envelope: RemoteEventEnvelope = {
        chatId: opts.chatId,
        seq: p.seq,
        event: p.event as unknown as RemoteFollowEvent,
      };
      handlers.onEvent(envelope);
    };
    const deliverResync = (p: ipc.FollowResyncPayload) => {
      if (p.hostId !== host.id) return;
      if (subscriptionId === null) {
        pendingResyncs.push(p);
        return;
      }
      if (p.subscriptionId !== subscriptionId) return;
      handlers.onResync(snapshotOf(p.snapshot));
    };
    const offEvent = await ipc.listenFollowEvent(deliverEvent);
    const offResync = await ipc.listenFollowResync(deliverResync);
    let reply: ipc.FollowSubscribeReply;
    try {
      reply = await ipc.followSubscribe(
        host.id,
        opts.chatId,
        opts.afterSeq ?? null,
        opts.stream ?? null,
      );
    } catch (e) {
      offEvent();
      offResync();
      throw e;
    }
    subscriptionId = reply.subscriptionId;
    handlers.onSnapshot(snapshotOf(reply.snapshot));
    for (const p of pendingEvents) deliverEvent(p);
    for (const p of pendingResyncs) deliverResync(p);
    let stopped = false;
    return () => {
      if (stopped) return;
      stopped = true;
      offEvent();
      offResync();
      if (subscriptionId !== null) {
        void ipc.followUnsubscribe(host.id, subscriptionId).catch(() => {});
      }
    };
  },
  async read(chatId: string): Promise<RemoteReadResult> {
    const reply = await ipc.chatRead(host.id, chatId);
    return { markdown: reply.markdown, summary: reply.summary };
  },
  async action(chatId: string, action: string, title?: string): Promise<RemoteActionReply> {
    const reply = await ipc.chatAction(host.id, chatId, action, title ?? null);
    return { summary: reply.summary ?? undefined };
  },
  async viewCard(chatId: string, cardId: string): Promise<RemoteCardView | null> {
    return (await ipc.chatCardView(host.id, chatId, cardId)).view ?? null;
  },
  answerCard: (chatId: string, cardId: string, reply: RemoteCardReply): Promise<RemoteAnswer> =>
    ipc.chatCardAnswer(host.id, chatId, cardId, reply),
  async send(
    message: RemoteChatMessage,
    onProgress: (sent: number, total: number) => void,
  ): Promise<RemoteAnswer> {
    // there before the first byte goes; without it the message goes all the same
    const off = await ipc
      .listenChatSendProgress((p) => {
        if (p.messageId === message.messageId) onProgress(p.sent, p.total);
      })
      .catch((e: unknown) => {
        logger.warn("server", `the progress of a message cannot be shown: ${String(e)}`);
        return () => {};
      });
    try {
      return await ipc.chatSend(host.id, {
        ...message,
        context: message.context as ipc.ChatMessage["context"],
      });
    } finally {
      off();
    }
  },
  cancelSend: (messageId: string): Promise<boolean> => ipc.chatSendCancel(messageId),
  fileStamps: (paths: string[]): Promise<(string | null)[]> => ipc.chatFileStamps(paths),
  picture: (chatId: string, path: string): Promise<string | null> =>
    ipc.chatPicture(host.id, chatId, path),
  async enterSecret(name: string): Promise<void> {
    await ipc.secretEnter(host.id, name);
  },
  signInToMcp(): void {
    askForMcp(host.id);
    openSettings(SERVER_SECTION_ID);
  },
  async takeOver(chatId: string, requestId: string): Promise<RemoteTakeoverResult> {
    const reply = await ipc.ownershipTake(host.id, chatId, requestId);
    return { markdown: reply.markdown, epoch: reply.epoch };
  },
  async cancelTakeOver(chatId: string, requestId: string): Promise<boolean> {
    return ipc.ownershipTakeCancel(host.id, chatId, requestId);
  },
  async moveToServer(chatId: string): Promise<RemoteTakeoverResult> {
    const reply = await ipc.moveChatToHost(host.id, chatId);
    return { markdown: reply.markdown, epoch: reply.epoch };
  },
});

const onlineState = async (host: ipc.HostRecord): Promise<"remote-online" | "remote-offline"> => {
  try {
    const check = await ipc.testConnection(host.id);
    return check.status === "connected" ? "remote-online" : "remote-offline";
  } catch {
    return "remote-offline";
  }
};

/** The configured hosts, or null when the list cannot be read: that is not "no server". */
const storedHosts = (): Promise<ipc.HostRecord[] | null> =>
  ipc.hostsList().catch((e: unknown) => {
    logger.warn("server", `the stored servers could not be read: ${String(e)}`);
    return null;
  });
const LIST_UNREADABLE = { unavailable: "The server list could not be read." };

export const serverRemoteChats = {
  id: "server.remote-chats",
  async remoteChat({ ownerDeviceId }) {
    if (!ownerDeviceId) return null;
    const hosts = await storedHosts();
    if (!hosts) return LIST_UNREADABLE;
    const host = hosts.find((h) => h.deviceId === ownerDeviceId);
    if (!host) return null;
    const check = await ipc.testConnection(host.id).catch(() => null);
    const online = check?.status === "connected";
    return targetFor(
      host,
      online ? "remote-online" : "remote-offline",
      check?.hostName ?? host.name,
    );
  },
  async moveTarget() {
    const hosts = await storedHosts();
    if (!hosts) return LIST_UNREADABLE;
    let fallback: ServerRemoteChat | { unavailable: string } | null = null;
    for (const host of hosts) {
      const info = await ipc.hostInfo(host.id).catch(() => null);
      if (!info) {
        fallback ??= { unavailable: `${host.name} is offline.` };
        continue;
      }
      // the host can only drive a moved chat when a host feature owning agent sessions is live
      const live = (info.features ?? []).some((f) => f === "gateway" || f === "agent");
      if (!live) {
        fallback ??= {
          unavailable: `Turn on the Matrix gateway on ${host.name} to move chats there.`,
        };
        continue;
      }
      const state = await onlineState(host);
      const target = targetFor(host, state, host.name);
      if (state === "remote-online") return target;
      if (!fallback || "unavailable" in fallback) fallback = target;
    }
    return fallback;
  },
  async hasHost() {
    const hosts = await storedHosts();
    return hosts !== null && hosts.length > 0;
  },
  async canMoveChat({ owner }) {
    if (!owner) return true;
    return ipc.canMoveChat(owner).catch(() => false);
  },
} satisfies AgentRemoteChatContribution;

/** The connection to a stored host is lost: its chats are named by the host's device id. */
export async function relayDisconnect(hostId: string): Promise<void> {
  const hosts = await ipc.hostsList();
  const host = hosts.find((h) => h.id === hostId);
  // back again while the list was read: the later "connected" must stay the last word
  if (!host || (await ipc.connectionStatus(hostId))) return;
  notifyRemoteHostDisconnected(host.deviceId);
}
