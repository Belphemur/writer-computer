// The typed client of the server feature's commands (`plugin:server|*`). Every call goes through
// the generated `bindings.ts` (tauri-specta), which owns the route, the argument names and the
// types; this is its only importer. Tests mock this module.
import { featureEvents } from "@/lib/features/events";
import manifest from "../feature.json";
import type * as wire from "./bindings";
import { commands } from "./bindings";

/** The one list of what this page is built for and the generated bindings do not carry yet, by the
 *  names the bindings will have. The page works without each: a missing command hides its button, a
 *  missing field its control or its label. Once `bindings.ts` has an entry, delete it here. */
interface Later {
  commands: {
    /** Replace a host's container with this app's image, on the same volumes, port and context. */
    serverUpdateHost: (id: string) => Promise<unknown>;
    /** `secrets.list` of the host: its agent's secrets, by name. */
    serverSecretsList: (id: string) => Promise<HostSecret[]>;
    /** Opens the secret-entry window for this name; the window sends the value to the host
     *  (`secrets.put`) and tells `secret-entry:done`. */
    serverSecretEnter: (id: string, name: string) => Promise<null>;
    /** `secrets.delete` of the host. */
    serverSecretsDelete: (id: string, name: string) => Promise<null>;
  };
  HostCheck: {
    /** The host runs another Writer version than this app's own image. */
    updateAvailable?: boolean | null;
  };
}
/** One secret of a host's agent: a name, never a value. */
export interface HostSecret {
  name: string;
  /** The host has a value for it. */
  set: boolean;
  /** A chat on the host asked for it and waits. */
  waiting: boolean;
}
/** A command the bindings already have keeps their signature, so a call that does not fit it is a
 *  type error. */
type LaterCommands = {
  [K in keyof Later["commands"]]?: K extends keyof typeof commands
    ? (typeof commands)[K]
    : Later["commands"][K];
};
const later: LaterCommands = commands as LaterCommands;
export const updateHost = later.serverUpdateHost ?? null;

export interface HostSecretCommands {
  list: Later["commands"]["serverSecretsList"];
  enter: Later["commands"]["serverSecretEnter"];
  remove: Later["commands"]["serverSecretsDelete"];
}
const { serverSecretsList, serverSecretEnter, serverSecretsDelete } = later;
/** Null while the app has no commands for them. */
export const hostSecrets: HostSecretCommands | null =
  serverSecretsList && serverSecretEnter && serverSecretsDelete
    ? { list: serverSecretsList, enter: serverSecretEnter, remove: serverSecretsDelete }
    : null;

export type HostRecord = wire.HostRecord;
export type HostSummary = wire.HostSummary;
export type HostPatch = wire.HostPatch;
export type HostCheck = wire.HostCheck & Later["HostCheck"];
export type HostInfo = wire.HostInfo;
export type HostAgent = wire.HostAgent;
export type LogLine = wire.LogLine;
export type ServerDevice = wire.ServerDevice;
export type DockerInfo = wire.DockerInfo;
export type DockerContext = wire.DockerContext;
export type StartServerInput = wire.StartServerInput;
export type AgentsInstallReply = wire.AgentsInstallReply;
export type FollowSnapshot = wire.FollowSnapshot;
export type FollowSubscribeReply = wire.FollowSubscribeReply;
export type ChatReadReply = wire.ChatReadReply;
export type ChatActionReply = wire.ChatActionReply;
export type OwnershipTakeReply = wire.OwnershipTakeReply;
export type MoveToServerReply = wire.MoveToServerReply;
export type ConfigView = wire.ConfigView;
export type ConfigSet = wire.ConfigSet;
export type GatewayStatusData = wire.GatewayStatusData;
export type GatewayLoginReply = wire.GatewayLoginReply;
export type GatewayPairingReply = wire.GatewayPairingReply;
export type GatewayOkReply = wire.GatewayOkReply;
export type AgentEvent = wire.AgentEvent;

export const hostsList = () => commands.serverHostsList();
export const hostAdd = (
  host: wire.HostRecord,
  token: string | null = null,
  pin: string | null = null,
) => commands.serverHostAdd(host, token, pin);
export const hostUpdate = (id: string, patch: wire.HostPatch) =>
  commands.serverHostUpdate(id, patch);
export const hostRemove = (id: string) => commands.serverHostRemove(id);
export const testConnection = (id: string) => commands.serverTestConnection(id);
export const hostInfo = (id: string) => commands.serverInfo(id);
export const pair = (name: string, address: string, pin: string, hostId: string, code: string) =>
  commands.serverPair(name, address, pin, hostId, code);
export const logsTail = (id: string, target: string | null, limit: number | null = null) =>
  commands.serverLogsTail(id, target, limit);
export const containerLogs = (
  container: string,
  context: string | null = null,
  lines: number | null = null,
) => commands.serverContainerLogs(container, context, lines);
export const devicesList = (id: string) => commands.serverDevicesList(id);
export const devicesRevoke = (id: string, deviceId: string) =>
  commands.serverDevicesRevoke(id, deviceId);
export const agentsInstall = (id: string, backend: string, update: boolean) =>
  commands.serverAgentsInstall(id, backend, update);
export const credentialsStatus = (id: string, backend: string) =>
  commands.serverCredentialsStatus(id, backend);
export const credentialsPut = (id: string, backend: string, kind: string, value: string) =>
  commands.serverCredentialsPut(id, backend, kind, value);
export const credentialsDelete = (id: string, backend: string) =>
  commands.serverCredentialsDelete(id, backend);
export const forwardLogin = (id: string, backend: string) =>
  commands.serverForwardLogin(id, backend);
export const loginStart = (id: string, backend: string) => commands.serverLoginStart(id, backend);
export const loginInput = (loginId: string, line: string) =>
  commands.serverLoginInput(loginId, line);
export const loginStop = (loginId: string) => commands.serverLoginStop(loginId);
export interface LoginOutputPayload {
  loginId: string;
  stream: "stdout" | "stderr";
  text: string;
}
export interface LoginFinishedPayload {
  loginId: string;
  backend: string;
  ok: boolean;
  error: string | null;
}
export type StartPhase = wire.StartPhase;
const setupEvents = featureEvents<{
  "login-output": LoginOutputPayload;
  "login-finished": LoginFinishedPayload;
  "start-progress": wire.StartProgress;
}>(manifest.id);
export const listenLoginOutput = (fn: (p: LoginOutputPayload) => void) =>
  setupEvents.listen("login-output", fn);
export const listenLoginFinished = (fn: (p: LoginFinishedPayload) => void) =>
  setupEvents.listen("login-finished", fn);
export const listenStartProgress = (fn: (p: wire.StartProgress) => void) =>
  setupEvents.listen("start-progress", fn);
export const dockerInfo = () => commands.serverDockerInfo();
export const startAndPair = (input: wire.StartServerInput) => commands.serverStartAndPair(input);
export const startHost = (id: string) => commands.serverStartHost(id);
export const stopHost = (id: string) => commands.serverStopHost(id);
/** `takeBack`: the chats that wait to be delivered to it are this computer's again. Without it the
 *  command refuses while some wait. */
export const removeHost = (id: string, deleteVolumes: boolean, takeBack: boolean) =>
  commands.serverRemoveHost(id, deleteVolumes, takeBack);

export const followSubscribe = (
  hostId: string,
  chatId: string,
  afterSeq: number | null = null,
  stream: string | null = null,
) => commands.serverFollowSubscribe(hostId, chatId, afterSeq, stream);
export const followUnsubscribe = (hostId: string, subscriptionId: number) =>
  commands.serverFollowUnsubscribe(hostId, subscriptionId);
export const chatRead = (hostId: string, chatId: string) => commands.serverChatRead(hostId, chatId);
export const chatAction = (
  hostId: string,
  chatId: string,
  action: string,
  title: string | null = null,
) => commands.serverChatAction(hostId, chatId, action, title);
export const ownershipTake = (hostId: string, chatId: string, requestId: string) =>
  commands.serverOwnershipTake(hostId, chatId, requestId);
export const ownershipTakeCancel = (hostId: string, chatId: string, requestId: string) =>
  commands.serverOwnershipTakeCancel(hostId, chatId, requestId);
export const moveChatToHost = (hostId: string, chatId: string) =>
  commands.serverMoveChatToHost(hostId, chatId);
export const connectionStatus = (hostId: string) => commands.serverConnectionStatus(hostId);
export const canMoveChat = (owner: string | null) => commands.serverCanMoveChat(owner);
export const gatewayConfigGet = (hostId: string) => commands.serverGatewayConfigGet(hostId);
export const gatewayConfigSet = (hostId: string, config: wire.ConfigSet) =>
  commands.serverGatewayConfigSet(hostId, config);
export const gatewayLogin = (
  hostId: string,
  homeserver: string,
  user: string,
  password: string | null,
  accessToken: string | null,
) => commands.serverGatewayLogin(hostId, homeserver, user, password, accessToken);
export const gatewayPairingCode = (hostId: string) => commands.serverGatewayPairingCode(hostId);
export const gatewayStatus = (hostId: string) => commands.serverGatewayStatus(hostId);
export const gatewayVerificationAccept = (hostId: string, flowId: string) =>
  commands.serverGatewayVerificationAccept(hostId, flowId);
export const gatewayVerificationReject = (hostId: string, flowId: string) =>
  commands.serverGatewayVerificationReject(hostId, flowId);

export interface FollowEventPayload {
  hostId: string;
  subscriptionId: number;
  seq: number;
  event: wire.AgentEvent;
}
export interface FollowResyncPayload {
  hostId: string;
  subscriptionId: number;
  snapshot: wire.FollowSnapshot;
  resync: boolean;
}
export interface ConnectionStatusPayload {
  hostId: string;
  connected: boolean;
  hostName?: string | null;
}
const followEvents = featureEvents<{
  "follow-event": FollowEventPayload;
  "follow-resync": FollowResyncPayload;
  "connection-status": ConnectionStatusPayload;
  "hosts-changed": null;
}>(manifest.id);
export const listenFollowEvent = (fn: (p: FollowEventPayload) => void) =>
  followEvents.listen("follow-event", fn);
export const listenFollowResync = (fn: (p: FollowResyncPayload) => void) =>
  followEvents.listen("follow-resync", fn);
export const listenConnectionStatus = (fn: (p: ConnectionStatusPayload) => void) =>
  followEvents.listen("connection-status", fn);
export const listenHostsChanged = (fn: () => void) => followEvents.listen("hosts-changed", fn);
