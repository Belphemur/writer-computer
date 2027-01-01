// The typed client of the server feature's commands (`plugin:server|*`). Every call goes through
// the generated `bindings.ts` (tauri-specta), which owns the route, the argument names and the
// types; this is its only importer. Tests mock this module.
import { featureEvents } from "@/lib/features/events";
import manifest from "../feature.json";
import type * as wire from "./bindings";
import { commands } from "./bindings";

/** The volumes of a server that is set up here: its data, and its vault when no folder is given. */
export { dataVolume, vaultVolume } from "./bindings";

export type HostRecord = wire.HostRecord;
export type HostSummary = wire.HostSummary;
export type HostPatch = wire.HostPatch;
export type HostCheck = wire.HostCheck;
export type HostInfo = wire.HostInfo;
export type HostAgent = wire.HostAgent;
export type LogLine = wire.LogLine;
export type ServerDevice = wire.ServerDevice;
export type DockerInfo = wire.DockerInfo;
export type DockerContext = wire.DockerContext;
export type StartServerInput = wire.StartServerInput;
export type StartPhase = wire.StartPhase;
export type RemoteStep = wire.RemoteStep;
export type StartProgress = wire.StartProgress;
export type RemoteFailure = wire.RemoteFailure;
export type RemoteCheck = wire.RemoteCheck;
export type RemoteProgress = wire.RemoteProgress;
export type UpdateInfo = wire.UpdateInfo;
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
export type ListedSecret = wire.ListedSecret;
export type McpSetup = wire.McpSetup;
export type McpSetupServer = wire.McpSetupServer;
export type McpAsk = wire.McpAsk;
export type McpThere = wire.McpThere;

export const hostsList = () => commands.serverHostsList();
/** The Docker contexts a new server is being set up in, which has no row in `hostsList` yet. */
export const setups = () => commands.serverSetups();
export const hostUpdate = (id: string, patch: wire.HostPatch) =>
  commands.serverHostUpdate(id, patch);
/** Forgets the host here and leaves the server alone; the app asks, as for `removeHost`. */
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
export const secretsList = (id: string) => commands.serverSecretsList(id);
/** Opens the secret-entry window for a name the host lists; the window sends the value to the host
 *  and tells `secret-entry:done`. */
export const secretEnter = (id: string, name: string) => commands.serverSecretEnter(id, name);
/** Opens that window to choose secrets of this computer for the host's agent. */
export const secretsSendOpen = (id: string) => commands.serverSecretsSendOpen(id);
/** Opens it to import an exported file on the host. */
export const secretsImportOpen = (id: string) => commands.serverSecretsImportOpen(id);
export const secretsDelete = (id: string, name: string) => commands.serverSecretsDelete(id, name);
/** Reads this computer's MCP servers of an agent, and the host's. What was read, and what is typed
 *  for it, is kept in Rust until `mcpClose`; the answers of these have names and states only. */
export const mcpRead = (id: string, backend: string) => commands.serverMcpRead(id, backend);
export const mcpView = (id: string, backend: string) => commands.serverMcpView(id, backend);
/** Asks the host how each does now. */
export const mcpCheck = (id: string, backend: string) => commands.serverMcpCheck(id, backend);
/** Opens the secret-entry window for a value the agent hides. */
export const mcpEnter = (id: string, backend: string, server: string, name: string) =>
  commands.serverMcpEnter(id, backend, server, name);
/** Replaces the host's list. The app asks first; null: the user said no. */
export const mcpSend = (id: string, backend: string, servers: string[]) =>
  commands.serverMcpSend(id, backend, servers);
export const mcpClose = (id: string) => commands.serverMcpClose(id);
/** Signs in to a server of the host's list: opens the page in the browser and answers then. The app asks
 *  first where a sign-in is lost by it. It goes on in Rust, without the step too, and
 *  `listenMcpSignIn` tells each change. */
export const mcpSignIn = (id: string, backend: string, server: string) =>
  commands.serverMcpSignIn(id, backend, server);
/** Hands on the address the browser ended on. A rejection is about the address: it waits on. */
export const mcpSignInAnswer = (id: string, backend: string, server: string, address: string) =>
  commands.serverMcpSignInAnswer(id, backend, server, address);
export const mcpSignInCancel = (id: string, backend: string, server: string) =>
  commands.serverMcpSignInCancel(id, backend, server);
export const forwardLogin = (id: string, backend: string) =>
  commands.serverForwardLogin(id, backend);
export const loginStart = (id: string, backend: string) => commands.serverLoginStart(id, backend);
export const loginInput = (loginId: string, line: string) =>
  commands.serverLoginInput(loginId, line);
export const loginStop = (loginId: string) => commands.serverLoginStop(loginId);
export type LoginOutput = wire.LoginOutput;
export type LoginFinished = wire.LoginFinished;
export type StartOf = wire.StartOf;
const setupEvents = featureEvents<{
  "login-output": wire.LoginOutput;
  "login-finished": wire.LoginFinished;
  "start-progress": wire.StartProgress;
  "remote-progress": wire.RemoteProgress;
  "hosts-changed": null;
  "mcp-sign-in": wire.McpSignInChanged;
}>(manifest.id);
export const listenLoginOutput = (fn: (p: wire.LoginOutput) => void) =>
  setupEvents.listen("login-output", fn);
export const listenLoginFinished = (fn: (p: wire.LoginFinished) => void) =>
  setupEvents.listen("login-finished", fn);
export const listenRemoteProgress = (fn: (p: wire.RemoteProgress) => void) =>
  setupEvents.listen("remote-progress", fn);
export const remoteCheck = (run: string, input: wire.RemoteInput) =>
  commands.serverRemoteCheck(run, input);
export const remoteCancel = (run: string) => commands.serverRemoteCancel(run);
export const updateInfo = (id: string) => commands.serverUpdateInfo(id);
export const updateHost = (id: string) => commands.serverUpdateHost(id);
export const listenStartProgress = (fn: (p: wire.StartProgress) => void) =>
  setupEvents.listen("start-progress", fn);
/** The stored servers changed, or an operation on one began or ended (`HostSummary.operation`). */
export const listenHostsChanged = (fn: () => void) => setupEvents.listen("hosts-changed", fn);
/** A sign-in of this host and agent is at another step: `mcpView` says which. */
export const listenMcpSignIn = (fn: (p: wire.McpSignInChanged) => void) =>
  setupEvents.listen("mcp-sign-in", fn);
export const dockerInfo = () => commands.serverDockerInfo();
/** Null: the user stopped it (`stopSetup`). */
export const startAndPair = (input: wire.StartServerInput) => commands.serverStartAndPair(input);
/** Ends the setup that runs in this Docker context; its container goes with it. */
export const stopSetup = (context: string | null) => commands.serverStopSetup(context);
/** Null: the user stopped it meanwhile (`stopHost`). */
export const startHost = (id: string) => commands.serverStartHost(id);
/** Also ends a start of it that runs. */
export const stopHost = (id: string) => commands.serverStopHost(id);
/** The app asks first, then says how it ended: `removed`, `kept` (the user said no) or `failed` (it
 *  began, and what it names may be half gone). Null: the user is being asked about it already. A
 *  rejection is a refusal: nothing was removed. The question says what happens to the chats that wait
 *  to be delivered to it: they are this computer's again, except those of a vault that cannot be read
 *  in full, which stay as they are. */
export const removeHost = (id: string, deleteVolumes: boolean) =>
  commands.serverRemoveHost(id, deleteVolumes);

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
export const chatCardView = (hostId: string, chatId: string, cardId: string) =>
  commands.serverChatCardView(hostId, chatId, cardId);
/** An answer that lasts is asked about in the app's own dialog before it is sent. */
export const chatCardAnswer = (
  hostId: string,
  chatId: string,
  cardId: string,
  reply: wire.CardReply,
) => commands.serverChatCardAnswer(hostId, chatId, cardId, reply);
export type ChatMessage = wire.ChatMessage;
export const chatSend = (hostId: string, message: wire.ChatMessage) =>
  commands.serverChatSend(hostId, message);
/** True: the message will not go. False: the server has been asked to send it. */
export const chatSendCancel = (messageId: string) => commands.serverChatSendCancel(messageId);
export const chatFileStamps = (paths: string[]) => commands.serverChatFileStamps(paths);
/** Null: the open vault has the same picture. */
export const chatPicture = (hostId: string, chatId: string, path: string) =>
  commands.serverChatPicture(hostId, chatId, path);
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

export type GitDefaults = wire.GitDefaults;
export type GitView = wire.GitView;
export type GitSetup = wire.GitSetup;
export type GitAuth = wire.GitAuth;
export type GitKeySource = wire.GitKeySource;
export type KeyAdded = wire.KeyAdded;
export type KeyLeft = wire.KeyLeft;
/** The repository of the vault in this window, or `url`, in both ways to write it. */
export const gitDefaults = (url: string | null) => commands.serverGitDefaults(url);
export const gitView = (id: string) => commands.serverGitView(id);
/** The server makes its key and reads the host's keys; `gitView` says how far it is. `chosen`: the
 *  user confirmed this address here, so a key may be added to it without another question. */
export const gitPrepare = (
  id: string,
  url: string,
  key: wire.GitKeySource,
  newKey: boolean,
  chosen: boolean,
) => commands.serverGitPrepare(id, url, key, newKey, chosen);
/** Checks the access and syncs. Null: the user did not trust the host's key (the app asks). */
export const gitSetup = (id: string, setup: wire.GitSetup) => commands.serverGitSetup(id, setup);
export const gitSync = (id: string) => commands.serverGitSync(id);
/** Whether the user's `gh` or `fj` can add the key. */
export const gitCanAdd = (id: string) => commands.serverGitCanAdd(id);
/** Adds the key that was shown to the repository that was shown. Null: the user said no to the app. */
export const gitKeyAdd = (id: string, url: string, publicKey: string) =>
  commands.serverGitKeyAdd(id, url, publicKey);
/** Takes the old keys off the forge and answers with those it cannot, less the `dismissed` ones. */
export const gitTidy = (id: string, dismissed: string[]) => commands.serverGitTidy(id, dismissed);
/** The same of the keys of servers that were removed. */
export const gitKeysLeft = (dismissed: string[]) => commands.serverGitKeysLeft(dismissed);
/** The app asks first. Null: the user said no, or is being asked. */
export const gitRemove = (id: string) => commands.serverGitRemove(id);

export type FollowEventPayload = wire.FollowEventPayload;
export type FollowResyncPayload = wire.FollowResyncPayload;
const followEvents = featureEvents<{
  "follow-event": FollowEventPayload;
  "follow-resync": FollowResyncPayload;
  "chat-send-progress": wire.ChatSendProgress;
}>(manifest.id);
export const listenFollowEvent = (fn: (p: FollowEventPayload) => void) =>
  followEvents.listen("follow-event", fn);
export const listenFollowResync = (fn: (p: FollowResyncPayload) => void) =>
  followEvents.listen("follow-resync", fn);
export const listenChatSendProgress = (fn: (p: wire.ChatSendProgress) => void) =>
  followEvents.listen("chat-send-progress", fn);
