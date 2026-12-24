// The typed client of the server feature's commands (`plugin:server|*`). Every call goes through
// the generated `bindings.ts` (tauri-specta), which owns the route, the argument names and the
// types; this is its only importer. Tests mock this module.
import type * as wire from "./bindings";
import { commands } from "./bindings";

export type HostRecord = wire.HostRecord;
export type HostPatch = wire.HostPatch;
export type HostCheck = wire.HostCheck;
export type HostInfo = wire.HostInfo;
export type HostAgent = wire.HostAgent;
export type HostLogLine = wire.HostLogLine;
export type ServerDevice = wire.ServerDevice;
export type DockerInfo = wire.DockerInfo;
export type DockerContext = wire.DockerContext;
export type StartServerInput = wire.StartServerInput;
export type AgentInstallResult = wire.AgentInstallResult;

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
export const logsTail = (id: string, target: string, limit: number | null = null) =>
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
export const forwardLogin = (id: string, backend: string) =>
  commands.serverForwardLogin(id, backend);
export const dockerInfo = () => commands.serverDockerInfo();
export const startAndPair = (input: wire.StartServerInput) => commands.serverStartAndPair(input);
export const stopHost = (id: string) => commands.serverStopHost(id);
export const removeHost = (id: string, deleteVolumes: boolean) =>
  commands.serverRemoveHost(id, deleteVolumes);
