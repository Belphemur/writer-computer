// @vitest-environment jsdom
// The server feature's `agentRemoteChats` entry (SPECs/server-mode-spec.md §3.6, §4.4): resolves
// the configured host for the note owner, exposes its follow stream (snapshot, pushed events,
// resync, unsubscribe), and routes actions/handoff calls over the generated server IPC.
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const ipc = vi.hoisted(() => ({
  hostsList: vi.fn(),
  testConnection: vi.fn(),
  followSubscribe: vi.fn(),
  followUnsubscribe: vi.fn(),
  listenFollowEvent: vi.fn(),
  listenFollowResync: vi.fn(),
  chatRead: vi.fn(),
  chatAction: vi.fn(),
  chatCardView: vi.fn(),
  chatCardAnswer: vi.fn(),
  secretEnter: vi.fn(),
  chatSend: vi.fn(),
  chatSendCancel: vi.fn(),
  chatPicture: vi.fn(),
  chatFileStamps: vi.fn(),
  listenChatSendProgress: vi.fn(),
  ownershipTake: vi.fn(),
  ownershipTakeCancel: vi.fn(),
  moveChatToHost: vi.fn(),
  connectionStatus: vi.fn(),
  hostInfo: vi.fn(),
  canMoveChat: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);
const editor = vi.hoisted(() => ({ openSettings: vi.fn() }));
vi.mock("@/hooks/editor-api", async (real) => ({ ...(await real<object>()), ...editor }));

import { logger } from "@/lib/logger";
import type { RemoteFollowSnapshot } from "@/lib/features/remote-chats";
import {
  agentRemoteChatContributions,
  onRemoteHostDisconnected,
} from "@/lib/features/remote-chats";
import { hasMoveHost } from "@features/agent/web/stores/remote-chat";
import { relative } from "node:path";
import { DESKTOP, staticGraph } from "@tests/helpers/import-graph";
import { relayDisconnect, serverRemoteChats } from "../web/remote-chats";
import { mcpAskSeen, useAskedMcp } from "../web/stores/asked-step-store";

const HOST = {
  id: "h1",
  name: "Studio Host",
  address: "127.0.0.1:8443",
  hostId: "host-1",
  deviceId: "host-device-id",
  version: "0.16.0",
};
const OWNER = "host-device-id";
const RAW_SNAPSHOT = {
  chatId: "c1",
  ownerDeviceId: OWNER,
  ownerEpoch: 2,
  state: "running" as const,
  afterSeq: 1,
  stream: "run-1",
  events: [
    {
      chatId: "c1",
      seq: 1,
      event: { type: "notice", text: "hi", lasting: false },
    },
  ],
  resync: false,
};

let emitEvent: (p: {
  hostId: string;
  subscriptionId: number;
  seq: number;
  event: unknown;
}) => void = () => {};
let emitResync: (p: {
  hostId: string;
  subscriptionId: number;
  snapshot: typeof RAW_SNAPSHOT;
  resync: boolean;
}) => void = () => {};

beforeEach(() => {
  for (const fn of Object.values(ipc)) fn.mockReset();
  ipc.hostsList.mockResolvedValue([HOST]);
  ipc.testConnection.mockResolvedValue({
    status: "connected",
    version: "0.16.0",
    hostName: "Writer host",
    vault: "vault",
    error: null,
  });
  ipc.followSubscribe.mockResolvedValue({ subscriptionId: 9, snapshot: RAW_SNAPSHOT });
  ipc.followUnsubscribe.mockResolvedValue(null);
  ipc.listenFollowEvent.mockImplementation(async (fn: typeof emitEvent) => {
    emitEvent = fn;
    return () => {};
  });
  ipc.listenFollowResync.mockImplementation(async (fn: typeof emitResync) => {
    emitResync = fn;
    return () => {};
  });
  ipc.chatRead.mockResolvedValue({ markdown: "# note", summary: {} });
  ipc.chatAction.mockResolvedValue({ summary: { title: "Renamed" } });
  ipc.ownershipTake.mockResolvedValue({ markdown: "# taken", epoch: 3 });
  ipc.ownershipTakeCancel.mockResolvedValue(true);
  ipc.moveChatToHost.mockResolvedValue({ markdown: "# moved", epoch: 1 });
  ipc.canMoveChat.mockResolvedValue(true);
  ipc.hostInfo.mockResolvedValue({
    version: "0.16.0",
    hostId: "host-1",
    hostName: "Studio Host",
    deviceId: OWNER,
    vault: "vault",
    features: ["gateway"],
  });
});

const ownerTarget = async () => {
  const target = await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: OWNER });
  if (!target || "unavailable" in target) throw new Error("no target");
  return target;
};

describe("server agentRemoteChats contribution", () => {
  it("returns null when no configured host owns the chat and offline state otherwise", async () => {
    expect(
      await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: "unknown" }),
    ).toBeNull();
    expect(await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: null })).toBeNull();
    ipc.testConnection.mockResolvedValue({
      status: "offline",
      version: null,
      hostName: null,
      vault: null,
      error: null,
    });
    const offline = await ownerTarget();
    expect(offline.state).toBe("remote-offline");
    expect(offline.ownerDeviceId).toBe(OWNER);
  });

  it("moveTarget says why a configured host cannot take a chat", async () => {
    expect(await serverRemoteChats.moveTarget()).toMatchObject({ ownerDeviceId: OWNER });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "Studio Host",
      deviceId: OWNER,
      vault: "vault",
      features: ["code-files"],
    });
    expect(await serverRemoteChats.moveTarget()).toEqual({
      unavailable: "Turn on the Matrix gateway on Studio Host to move chats there.",
    });
    ipc.hostInfo.mockRejectedValue(new Error("unreachable"));
    expect(await serverRemoteChats.moveTarget()).toEqual({
      unavailable: "Studio Host is offline.",
    });
  });

  it("moveTarget skips a dead first host and picks the live one", async () => {
    const dead = { ...HOST, id: "h-dead", name: "Dead Host", deviceId: "dead-device" };
    const live = {
      ...HOST,
      id: "h-live",
      name: "Live Host",
      hostId: "host-2",
      deviceId: "live-device",
    };
    ipc.hostsList.mockResolvedValue([dead, live]);
    ipc.hostInfo.mockImplementation(async (id: string) =>
      id === dead.id
        ? {
            version: "0.16.0",
            hostId: "host-1",
            hostName: "Dead Host",
            deviceId: "dead-device",
            vault: "vault",
            features: ["code-files"],
          }
        : {
            version: "0.16.0",
            hostId: "host-2",
            hostName: "Live Host",
            deviceId: "live-device",
            vault: "vault",
            features: ["gateway"],
          },
    );
    ipc.testConnection.mockImplementation(async (id: string) => ({
      status: id === live.id ? "connected" : "offline",
      version: "0.16.0",
      hostName: id === live.id ? "Live Host" : "Dead Host",
      vault: "vault",
      error: null,
    }));
    expect(await serverRemoteChats.moveTarget()).toMatchObject({
      ownerDeviceId: "live-device",
      hostName: "Live Host",
      state: "remote-online",
    });
  });

  it("follow delivers snapshot, pushed events, resync and unsubscribes on dispose", async () => {
    const target = await ownerTarget();
    expect(target.state).toBe("remote-online");
    expect(target.hostName).toBe("Studio Host");
    expect(target.ownerName).toBe("Writer host");
    const snapshots: RemoteFollowSnapshot[] = [];
    const events: { seq: number; event: unknown }[] = [];
    const resyncs: RemoteFollowSnapshot[] = [];
    const stop = await target.follow(
      { chatId: "c1" },
      {
        onSnapshot: (s) => snapshots.push(s),
        onEvent: (e) => events.push({ seq: e.seq, event: e.event }),
        onResync: (s) => resyncs.push(s),
      },
    );
    expect(ipc.followSubscribe).toHaveBeenCalledWith("h1", "c1", null, null);
    expect(snapshots[0]).toMatchObject({ afterSeq: 1, stream: "run-1" });
    expect(snapshots[0]?.events[0]?.seq).toBe(1);
    emitEvent({
      hostId: "h1",
      subscriptionId: 9,
      seq: 2,
      event: { type: "text-delta", messageId: "m", blockIndex: 0, text: "x" },
    });
    expect(events).toEqual([
      { seq: 2, event: { type: "text-delta", messageId: "m", blockIndex: 0, text: "x" } },
    ]);
    emitResync({
      hostId: "h1",
      subscriptionId: 9,
      snapshot: { ...RAW_SNAPSHOT, afterSeq: 5, resync: true },
      resync: true,
    });
    expect(resyncs[0]?.afterSeq).toBe(5);
    expect(resyncs[0]?.resync).toBe(true);
    // another host's events are ignored
    emitEvent({ hostId: "other", subscriptionId: 9, seq: 3, event: { type: "notice" } });
    expect(events).toHaveLength(1);
    stop();
    expect(ipc.followUnsubscribe).toHaveBeenCalledWith("h1", 9);
  });

  it("follow asks for what came after an event of the stream it was in", async () => {
    const target = await ownerTarget();
    const handlers = { onSnapshot: () => {}, onEvent: () => {}, onResync: () => {} };
    await target.follow({ chatId: "c1", afterSeq: 4, stream: "run-1" }, handlers);
    expect(ipc.followSubscribe).toHaveBeenCalledWith("h1", "c1", 4, "run-1");
  });

  it("a server list that cannot be read is told apart from no server", async () => {
    ipc.hostsList.mockRejectedValue(new Error("disk"));
    const unavailable = { unavailable: "The server list could not be read." };
    expect(await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: OWNER })).toEqual(
      unavailable,
    );
    expect(await serverRemoteChats.moveTarget()).toEqual(unavailable);
    expect(await serverRemoteChats.hasHost()).toBe(false);
  });

  it("routes read, action, take over and move to server calls", async () => {
    const target = await ownerTarget();
    expect(await target.read("c1")).toEqual({ markdown: "# note", summary: {} });
    expect(await target.action("c1", "rename", "Renamed")).toEqual({
      summary: { title: "Renamed" },
    });
    expect(await target.takeOver("c1", "req-1")).toEqual({ markdown: "# taken", epoch: 3 });
    expect(await target.cancelTakeOver("c1", "req-1")).toBe(true);
    expect(await target.moveToServer("c1")).toEqual({ markdown: "# moved", epoch: 1 });
    expect(ipc.chatRead).toHaveBeenCalledWith("h1", "c1");
    expect(ipc.chatAction).toHaveBeenCalledWith("h1", "c1", "rename", "Renamed");
    expect(ipc.ownershipTake).toHaveBeenCalledWith("h1", "c1", "req-1");
    expect(ipc.ownershipTakeCancel).toHaveBeenCalledWith("h1", "c1", "req-1");
    expect(ipc.moveChatToHost).toHaveBeenCalledWith("h1", "c1");
    expect(await serverRemoteChats.moveTarget()).toMatchObject({ ownerDeviceId: OWNER });
  });

  it("shows the sign-in to the MCP servers of the host that runs the chat", async () => {
    const target = await ownerTarget();
    target.signInToMcp!();
    expect(useAskedMcp.getState().hostId).toBe("h1");
    expect(editor.openSettings).toHaveBeenCalledWith("server");
    mcpAskSeen();
  });

  it("shows and answers the cards of a chat, and opens the window for a secret", async () => {
    const target = await ownerTarget();
    const view = { title: "Permission: Edit", blocks: [], offers: [], wants: ["KEY"] };
    ipc.chatCardView.mockResolvedValueOnce({ view }).mockResolvedValueOnce({});
    expect(await target.viewCard("c1", "k1")).toEqual(view);
    expect(await target.viewCard("c1", "k1")).toBeNull();
    ipc.chatCardAnswer.mockResolvedValue({ state: "taken" });
    expect(await target.answerCard("c1", "k1", { chose: "always" })).toEqual({ state: "taken" });
    expect(ipc.chatCardAnswer).toHaveBeenCalledWith("h1", "c1", "k1", { chose: "always" });
    await target.enterSecret("KEY");
    expect(ipc.secretEnter).toHaveBeenCalledWith("h1", "KEY");
    // the open cards come with the snapshot; a host that does not list them says so
    const lists: unknown[] = [];
    const handlers = {
      onSnapshot: (s: RemoteFollowSnapshot) => lists.push(s.openCards),
      onEvent: () => {},
      onResync: () => {},
    };
    await target.follow({ chatId: "c1" }, handlers);
    const openCards = [{ type: "permission-request", requestId: "k1" }];
    ipc.followSubscribe.mockResolvedValue({
      subscriptionId: 9,
      snapshot: { ...RAW_SNAPSHOT, openCards },
    });
    await target.follow({ chatId: "c1" }, handlers);
    expect(lists).toEqual([null, openCards]);
  });

  it("sends a message with its progress, takes it back, and fetches a picture", async () => {
    const target = await ownerTarget();
    const message = {
      chatId: "c1",
      messageId: "m1",
      text: "look",
      context: [],
      files: ["a.png"],
      again: false,
    };
    let progress: (p: { messageId: string; sent: number; total: number }) => void = () => {};
    const off = vi.fn();
    ipc.listenChatSendProgress.mockImplementation(async (fn: typeof progress) => {
      await new Promise((r) => setTimeout(r, 5));
      progress = fn;
      return off;
    });
    ipc.chatSend.mockImplementation(async () => {
      // heard from the first byte on: the listener was there before the message went
      progress({ messageId: "another", sent: 1, total: 9 });
      progress({ messageId: "m1", sent: 4, total: 8 });
      return { state: "taken" };
    });
    const seen: number[][] = [];
    expect(await target.send(message, (...p) => seen.push(p))).toEqual({ state: "taken" });
    expect(seen).toEqual([[4, 8]]);
    expect(ipc.chatSend).toHaveBeenCalledWith("h1", message);
    expect(off).toHaveBeenCalledTimes(1);
    // a listener that cannot be had keeps no message from going
    ipc.listenChatSendProgress.mockRejectedValue(new Error("no events"));
    ipc.chatSend.mockResolvedValue({ state: "refused", message: "words cannot read images" });
    const warn = vi.spyOn(logger, "warn").mockImplementation(() => {});
    expect(await target.send(message, () => {})).toMatchObject({ state: "refused" });
    expect(warn).toHaveBeenCalledWith("server", expect.stringContaining("no events"));
    warn.mockRestore();

    ipc.chatSendCancel.mockResolvedValue(false);
    expect(await target.cancelSend("m1")).toBe(false);
    ipc.chatPicture.mockResolvedValue("data:image/png;base64,AA==");
    expect(await target.picture("c1", "assets/a.png")).toBe("data:image/png;base64,AA==");
    expect(ipc.chatPicture).toHaveBeenCalledWith("h1", "c1", "assets/a.png");
    ipc.chatPicture.mockResolvedValue(null);
    expect(await target.picture("c1", "assets/a.png")).toBeNull();
    ipc.chatFileStamps.mockResolvedValue(["4-1", null]);
    expect(await target.fileStamps(["a.png", "b.png"])).toEqual(["4-1", null]);

    // what the chat takes comes with the snapshot; an older host says nothing of it
    const takes: unknown[] = [];
    const handlers = {
      onSnapshot: (s: RemoteFollowSnapshot) => takes.push(s.takes),
      onEvent: () => {},
      onResync: () => {},
    };
    await target.follow({ chatId: "c1" }, handlers);
    const snapshot = { ...RAW_SNAPSHOT, takes: { noPdfs: "words cannot read PDFs" } };
    ipc.followSubscribe.mockResolvedValue({ subscriptionId: 9, snapshot });
    await target.follow({ chatId: "c1" }, handlers);
    expect(takes).toEqual([null, { noPdfs: "words cannot read PDFs" }]);
  });

  it("canMoveChat delegates chat ownership eligibility to the local device identity", async () => {
    ipc.canMoveChat.mockImplementation(async (owner: string | null) => owner === "this-device");
    expect(await serverRemoteChats.canMoveChat!({ chatId: "c1", owner: null })).toBe(true);
    expect(await serverRemoteChats.canMoveChat!({ chatId: "c1", owner: "host-device" })).toBe(
      false,
    );
    expect(await serverRemoteChats.canMoveChat!({ chatId: "c1", owner: "this-device" })).toBe(true);
    expect(ipc.canMoveChat).toHaveBeenCalledWith("host-device");
  });

  it("with no configured host there is no move target and no Move to server menu", async () => {
    const remove = agentRemoteChatContributions.add("server.remote-chats.test", {
      ...serverRemoteChats,
      owner: "builtin:server",
    });
    try {
      ipc.hostsList.mockResolvedValue([]);
      expect(await serverRemoteChats.hasHost!()).toBe(false);
      expect(await serverRemoteChats.moveTarget!()).toBeNull();
      expect(await hasMoveHost()).toBe(false);
      ipc.hostsList.mockResolvedValue([HOST]);
      expect(await serverRemoteChats.hasHost!()).toBe(true);
      expect(await hasMoveHost()).toBe(true);
    } finally {
      remove();
    }
  });

  it("a lost connection is told with the device id chats name their owner by", async () => {
    const lost: string[] = [];
    const off = onRemoteHostDisconnected((id) => lost.push(id));
    try {
      ipc.connectionStatus.mockResolvedValue(false);
      await relayDisconnect("h1");
      expect(lost).toEqual([OWNER]);
      await relayDisconnect("forgotten");
      // the host is back by the time the list was read
      ipc.connectionStatus.mockResolvedValue(true);
      await relayDisconnect("h1");
      expect(lost).toEqual([OWNER]);
    } finally {
      off();
    }
  });
});

// `web/index.ts` is loaded at startup by everyone, also without a server.
it("the startup graph of the server feature holds no IPC layer", () => {
  const reached = [...staticGraph(`${DESKTOP}/features/server/web/index.ts`)].map((f) =>
    relative(DESKTOP, f),
  );
  expect(reached).toContain("features/server/web/index.ts");
  expect(reached.filter((f) => /features\/server\/web\/(?!index\.ts$)/.test(f))).toEqual([]);
});
