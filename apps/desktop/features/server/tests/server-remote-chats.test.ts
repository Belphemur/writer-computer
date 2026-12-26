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
  ownershipTake: vi.fn(),
  ownershipTakeCancel: vi.fn(),
  moveChatToHost: vi.fn(),
  connectionStatus: vi.fn(),
  hostInfo: vi.fn(),
  canMoveChat: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import type { RemoteFollowSnapshot } from "@/lib/features/remote-chats";
import { agentRemoteChatContributions } from "@/lib/features/remote-chats";
import { canMoveToServer } from "@features/agent/web/stores/remote-chat";
import { serverRemoteChats } from "../web/remote-chats";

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
    const offline = await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: OWNER });
    expect(offline?.state).toBe("remote-offline");
    expect(offline?.ownerDeviceId).toBe(OWNER);
  });

  it("moveTarget is null when the host has no live gateway or agent", async () => {
    const live = await serverRemoteChats.moveTarget!();
    expect(live?.ownerDeviceId).toBe(OWNER);
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "Studio Host",
      deviceId: OWNER,
      vault: "vault",
      features: ["code-files"],
    });
    expect(await serverRemoteChats.moveTarget!()).toBeNull();
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "Studio Host",
      deviceId: OWNER,
      vault: "vault",
      features: ["code-files"],
    });
    expect(await serverRemoteChats.moveTarget!()).toBeNull();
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
    const target = await serverRemoteChats.moveTarget!();
    expect(target?.ownerDeviceId).toBe("live-device");
    expect(target?.hostName).toBe("Live Host");
    expect(target?.state).toBe("remote-online");
  });

  it("follow delivers snapshot, pushed events, resync and unsubscribes on dispose", async () => {
    const target = await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: OWNER });
    expect(target?.state).toBe("remote-online");
    expect(target?.hostName).toBe("Studio Host");
    expect(target?.ownerName).toBe("Writer host");
    const snapshots: RemoteFollowSnapshot[] = [];
    const events: { seq: number; event: unknown }[] = [];
    const resyncs: RemoteFollowSnapshot[] = [];
    const stop = await target!.follow(
      { chatId: "c1" },
      {
        onSnapshot: (s) => snapshots.push(s),
        onEvent: (e) => events.push({ seq: e.seq, event: e.event }),
        onResync: (s) => resyncs.push(s),
      },
    );
    expect(ipc.followSubscribe).toHaveBeenCalledWith("h1", "c1", null);
    expect(snapshots[0]?.afterSeq).toBe(1);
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

  it("routes read, action, take over and move to server calls", async () => {
    const target = await serverRemoteChats.remoteChat({ chatId: "c1", ownerDeviceId: OWNER });
    expect(await target!.read("c1")).toEqual({ markdown: "# note", summary: {} });
    expect(await target!.action("c1", "rename", "Renamed")).toEqual({
      summary: { title: "Renamed" },
    });
    expect(await target!.takeOver("c1", "req-1")).toEqual({ markdown: "# taken", epoch: 3 });
    expect(await target!.cancelTakeOver("c1", "req-1")).toBe(true);
    expect(await target!.moveToServer("c1")).toEqual({ markdown: "# moved", epoch: 1 });
    expect(ipc.chatRead).toHaveBeenCalledWith("h1", "c1");
    expect(ipc.chatAction).toHaveBeenCalledWith("h1", "c1", "rename", "Renamed");
    expect(ipc.ownershipTake).toHaveBeenCalledWith("h1", "c1", "req-1");
    expect(ipc.ownershipTakeCancel).toHaveBeenCalledWith("h1", "c1", "req-1");
    expect(ipc.moveChatToHost).toHaveBeenCalledWith("h1", "c1");
    const move = await serverRemoteChats.moveTarget?.();
    expect(move?.ownerDeviceId).toBe(OWNER);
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
      expect(await canMoveToServer()).toBe(false);
      ipc.hostsList.mockResolvedValue([HOST]);
      expect(await serverRemoteChats.hasHost!()).toBe(true);
      expect(await canMoveToServer()).toBe(true);
    } finally {
      remove();
    }
  });
});
