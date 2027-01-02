// The server feature's web half: registers the Settings > Server page and the kill switch removes
// it, its manifest/scaffold matches the contract, and the page lists hosts, shows status and opens
// the setup dialog (Docker absent shows "Docker not found"; repeated clicks do nothing).
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

const ipc = vi.hoisted(() => ({
  hostsList: vi.fn(),
  setups: vi.fn(),
  hostUpdate: vi.fn(),
  hostRemove: vi.fn(),
  secretsList: vi.fn(),
  secretEnter: vi.fn(),
  secretsSendOpen: vi.fn(),
  secretsImportOpen: vi.fn(),
  secretsDelete: vi.fn(),
  mcpRead: vi.fn(),
  mcpView: vi.fn(),
  mcpCheck: vi.fn(),
  mcpEnter: vi.fn(),
  mcpSend: vi.fn(),
  mcpClose: vi.fn(),
  listenMcpSignIn: vi.fn(),
  testConnection: vi.fn(),
  hostInfo: vi.fn(),
  pair: vi.fn(),
  logsTail: vi.fn(),
  containerLogs: vi.fn(),
  devicesList: vi.fn(),
  devicesRevoke: vi.fn(),
  agentsInstall: vi.fn(),
  credentialsStatus: vi.fn(),
  credentialsPut: vi.fn(),
  credentialsDelete: vi.fn(),
  forwardLogin: vi.fn(),
  loginStart: vi.fn(),
  loginInput: vi.fn(),
  loginStop: vi.fn(),
  listenLoginOutput: vi.fn(),
  listenLoginFinished: vi.fn(),
  listenStartProgress: vi.fn(),
  updateInfo: vi.fn(),
  listenHostsChanged: vi.fn(),
  updateHost: vi.fn(),
  dockerInfo: vi.fn(),
  startAndPair: vi.fn(),
  startHost: vi.fn(),
  stopHost: vi.fn(),
  stopSetup: vi.fn(),
  removeHost: vi.fn(),
  followSubscribe: vi.fn(),
  followUnsubscribe: vi.fn(),
  chatRead: vi.fn(),
  chatAction: vi.fn(),
  ownershipTake: vi.fn(),
  ownershipTakeCancel: vi.fn(),
  moveChatToHost: vi.fn(),
  connectionStatus: vi.fn(),
  canMoveChat: vi.fn(),
  listenFollowEvent: vi.fn(),
  listenFollowResync: vi.fn(),
  gatewayConfigGet: vi.fn(),
  gatewayConfigSet: vi.fn(),
  gatewayLogin: vi.fn(),
  gatewayPairingCode: vi.fn(),
  gatewayStatus: vi.fn(),
  gatewayVerificationAccept: vi.fn(),
  gatewayVerificationReject: vi.fn(),
  gitDefaults: vi.fn(),
  gitView: vi.fn(),
  gitPrepare: vi.fn(),
  gitSetup: vi.fn(),
  gitSync: vi.fn(),
  gitCanAdd: vi.fn(),
  gitKeyAdd: vi.fn(),
  gitTidy: vi.fn(),
  gitKeysLeft: vi.fn(),
  gitRemove: vi.fn(),
}));
vi.mock("../web/ipc", () => ({ ...ipc, dataVolume: "writer-data", vaultVolume: "writer-vault" }));
const openExternal = vi.hoisted(() => vi.fn());
vi.mock("@/lib/link-activation", () => ({ openExternal }));
const copyText = vi.hoisted(() => vi.fn(async (_text: string) => true));
vi.mock("@/lib/copy-text", () => ({ copyText }));
const confirmAction = vi.hoisted(() => vi.fn(async (): Promise<boolean | null> => true));
vi.mock("@/lib/tauri", async (original) => ({
  ...(await original<typeof import("@/lib/tauri")>()),
  confirmAction,
}));

import { createFeatureHost } from "@/lib/features/registry";
import { settingsSectionContributions } from "@/lib/features/settings-sections";
import { syncBuiltinFeatures } from "@/lib/features/builtin";
import { useFeatureHealth } from "@/stores/feature-health-store";
import { COPY_FEEDBACK_MS } from "@/lib/copy-button";
import { useFeatureSections } from "@/hooks/use-feature-sections";
import { FeatureSectionContent } from "@/components/settings-panel/feature-section-content";
import { useSettingsStore } from "@/stores/settings-store";
import schema from "@shared/settings.schema.json";
import { FEATURE_MANIFESTS } from "@/lib/features/manifests";
import { tauriSecretsClient } from "@/lib/secrets-client";
import { setSecretsClient } from "@/stores/secrets-store";
import manifest from "../feature.json";
import server from "../web";
import { gatewayQueue } from "../web/components/gateway-step";
import { ServerSection } from "../web/components/server-section";
import { askForMcp, useAskedMcp } from "../web/stores/asked-step-store";
import { ServerSetupDialog } from "../web/components/setup-dialog";
import { gatewaySummary } from "../web/lib/host-summary";
import { serverFailures, serverPhases, useServerWork } from "../web/stores/server-work-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const host = createFeatureHost({ onError: () => {} });
const mine = (o: { owner: string }) => o.owner === "builtin:server";

let container: HTMLDivElement;
let root: Root;
let emitLoginOutput: (p: {
  loginId: string;
  stream: "stdout" | "stderr";
  text: string;
}) => void = () => {};
let emitLoginFinished: (p: {
  loginId: string;
  backend: string;
  ok: boolean;
  error: string | null;
}) => void = () => {};
let emitStartProgress: (p: { phase: string; hostId?: string; context?: string }) => void = () => {};
/** The stored servers changed, or an operation on one began or ended. */
let hostsChanged: () => void = () => {};
/** The secret-entry window stored a value. */
let entryDone: () => void = () => {};
beforeEach(() => {
  useFeatureHealth.setState({ sessionOff: {}, safeMode: false });
  useServerWork.setState({ unusedContexts: [] });
  serverFailures.keepOnly([]);
  serverPhases.keepOnly([]);
  setSecretsClient({
    ...tauriSecretsClient,
    onEntryDone: async (cb) => {
      entryDone = cb;
      return () => {};
    },
  });
  for (const f of Object.values(ipc)) if (vi.isMockFunction(f)) f.mockReset();
  confirmAction.mockReset().mockResolvedValue(true);
  gatewayQueue.clear();
  ipc.mcpRead.mockResolvedValue({
    servers: [],
    canCheck: false,
    damaged: false,
    unread: null,
    unchecked: null,
  });
  ipc.mcpClose.mockResolvedValue(null);
  ipc.listenMcpSignIn.mockResolvedValue(() => {});
  ipc.hostsList.mockResolvedValue([]);
  ipc.setups.mockResolvedValue([]);
  ipc.dockerInfo.mockResolvedValue({ found: false, contexts: [] });
  ipc.updateInfo.mockResolvedValue({ managed: false, available: null });
  ipc.loginStart.mockResolvedValue("login-1");
  ipc.loginInput.mockResolvedValue(null);
  ipc.loginStop.mockResolvedValue(null);
  // the Git step has its own tests (git-step.test.tsx)
  ipc.gitView.mockResolvedValue({ status: { kind: "not-set-up" }, unpublished: [] });
  ipc.gitTidy.mockResolvedValue([]);
  ipc.gitKeysLeft.mockResolvedValue([]);
  ipc.gitDefaults.mockResolvedValue({ deployKey: true, tokenHint: "" });
  ipc.secretsList.mockResolvedValue([]);
  ipc.gatewayConfigGet.mockResolvedValue({
    enabled: false,
    homeserver: "",
    botUser: "",
    allowlist: [],
    defaultProject: "",
    defaultAgent: "",
    defaultModel: "",
    defaultModelBackend: "",
    commandApprovals: false,
  });
  ipc.gatewayStatus.mockResolvedValue({
    state: "off",
    allowlist: [],
    rooms: 0,
    lastError: null,
  });
  ipc.gatewayPairingCode.mockResolvedValue({ code: "ABCD-EFGH", expiresAt: 123 });
  ipc.gatewayLogin.mockResolvedValue({ ok: true, userId: "@bot:example", deviceId: "dev" });
  ipc.gatewayConfigSet.mockResolvedValue({
    enabled: false,
    homeserver: "",
    botUser: "",
    allowlist: [],
    defaultProject: "Projects/Demo",
    defaultAgent: "claude",
    defaultModel: "",
    defaultModelBackend: "",
    commandApprovals: false,
  });
  ipc.gatewayVerificationAccept.mockResolvedValue({ ok: true });
  ipc.gatewayVerificationReject.mockResolvedValue({ ok: true });
  ipc.listenStartProgress.mockImplementation(async (fn: typeof emitStartProgress) => {
    emitStartProgress = fn;
    return () => {};
  });
  ipc.listenHostsChanged.mockImplementation(async (fn: () => void) => {
    hostsChanged = fn;
    return () => {};
  });
  ipc.listenLoginOutput.mockImplementation(async (fn: typeof emitLoginOutput) => {
    emitLoginOutput = fn;
    return () => {};
  });
  ipc.listenLoginFinished.mockImplementation(async (fn: typeof emitLoginFinished) => {
    emitLoginFinished = fn;
    return () => {};
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  act(() => root.unmount());
  container.remove();
  for (const id of host.list()) await host.unregister(id);
});
const render = (node: React.ReactNode) => act(() => root.render(node));
const flush = () => act(async () => {});
/** From the logins to the Matrix gateway, past the MCP servers. */
const nextToGateway = async () => {
  for (const step of ["logins", "mcp"]) {
    const next = `[data-test=server-${step}-next]`;
    act(() => container.querySelector<HTMLButtonElement>(next)!.click());
    await flush();
  }
};
/** A server that was just started is asked about its Git first. */
const pastGit = () =>
  act(() => container.querySelector<HTMLButtonElement>("[data-test=server-git-next]")!.click());

describe("server feature", () => {
  it("registers Settings > Server and the kill switch removes exactly it", async () => {
    host.register(server);
    expect(
      settingsSectionContributions
        .list()
        .filter(mine)
        .map((s) => s.id),
    ).toEqual(["server"]);
    await host.unregister("server");
    expect(settingsSectionContributions.list().filter(mine)).toHaveLength(0);
    syncBuiltinFeatures(host, [{ manifest, definition: server }], {
      "features.server.enabled": false,
    });
    expect(host.list()).toEqual([]);
    syncBuiltinFeatures(host, [{ manifest, definition: server }], {});
    expect(host.list()).toEqual(["server"]);
  });

  it("has its kill switch in the shared schema and declares its three secrets", () => {
    expect(schema.settings.find((e) => e.key === "features.server.enabled")).toEqual({
      key: "features.server.enabled",
      label: manifest.name,
      description: `Turns the ${manifest.name} feature on or off.`,
      category: "Features",
      type: "boolean",
      default: true,
      scope: "global",
    });
    expect(manifest.contributes.secrets.map((s) => s.key)).toEqual(["features.server.host-tokens"]);
    expect(server.contributes.settingsSection?.id).toBe("server");
    expect(server.contributes.settingsSection?.label).toBe("Server");
  });

  it("lists hosts with their status and version, and opens the setup dialog", async () => {
    ipc.hostsList.mockResolvedValue([
      {
        id: "h1",
        name: "Studio",
        address: "127.0.0.1:8443",
        hostId: "host-1",
        deviceId: "dev-1",
        version: "0.16.0",
        container: "writer-server",
      },
    ]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      version: "0.16.0",
      hostName: "writer-server",
      vault: "vault",
      error: null,
    });
    render(<ServerSection />);
    await flush();
    expect(container.textContent).toContain("Studio");
    expect(container.textContent).toContain("127.0.0.1:8443");
    expect(container.textContent).toContain("Connected");
    const setup = container.querySelector<HTMLButtonElement>("[data-server-setup]")!;
    act(() => setup.click());
    await flush();
    expect(container.textContent).toContain("Set up server");
    expect(container.querySelector("[data-test=server-step-docker]")).not.toBeNull();
    await flush();
    expect(container.textContent).toContain("Docker not found");
    ipc.logsTail.mockResolvedValue([
      { ts: "2026-01-01T00:00:00Z", level: "info", target: "serve", message: "started" },
    ]);
    ipc.containerLogs.mockResolvedValue("container line");
    const logs = container.querySelector<HTMLButtonElement>("[data-server-logs=h1]")!;
    act(() => logs.click());
    await flush();
    expect(container.textContent).toContain("started");
    expect(container.textContent).toContain("container line");
    expect(ipc.containerLogs).toHaveBeenCalledWith("writer-server", null, 100);
    // the whole host log: a watcher failure is not logged under `serve`
    expect(ipc.logsTail).toHaveBeenCalledWith("h1", null, 100);
  });

  it("shows what a connected server warns about, in the list and in setup", async () => {
    const warning = "Time zone America/Montreal is unknown here: times are in UTC.";
    const record = { id: "h1", name: "Studio", address: "127.0.0.1:8443", hostId: "host-1" };
    ipc.hostsList.mockResolvedValue([{ ...record, deviceId: "dev-1" }]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      vault: "vault",
      error: warning,
      agents: [],
      gateway: { state: "off" },
    });
    render(<ServerSection />);
    await flush();
    expect(container.querySelector("[data-server-warning=h1]")?.textContent).toBe(warning);

    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [{ name: "default", current: true, endpoint: null, local: true }],
    });
    ipc.startAndPair.mockResolvedValue({ ...record, deviceId: "dev-1" });
    ipc.hostInfo.mockResolvedValue({ vault: "vault", agents: [], gateway: {}, warning });
    ipc.credentialsStatus.mockResolvedValue(false);
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    pastGit();
    expect(container.querySelector("[data-test=server-warning]")?.textContent).toBe(warning);
  });

  it("Show logs skips container logs for a host without container metadata", async () => {
    ipc.hostsList.mockResolvedValue([
      {
        id: "h2",
        name: "Manual",
        address: "192.168.1.20:8443",
        hostId: "host-2",
        deviceId: "dev-2",
        version: "0.16.0",
      },
    ]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      version: "0.16.0",
      hostName: "writer-server",
      vault: "vault",
      error: null,
      agents: [],
      gateway: { state: "off" },
    });
    ipc.logsTail.mockResolvedValue([
      { ts: "2026-01-01T00:00:00Z", level: "info", target: "serve", message: "host started" },
    ]);
    render(<ServerSection />);
    await flush();
    const logs = container.querySelector<HTMLButtonElement>("[data-server-logs=h2]")!;
    act(() => logs.click());
    await flush();
    expect(ipc.containerLogs).not.toHaveBeenCalled();
    expect(container.textContent).toContain("host started");
    expect(container.querySelector("[data-server-container-log=h2]")).toBeNull();
  });

  it("runs Start and pair -> Agents install -> Logins forward -> Done", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [
        { name: "default", current: true, endpoint: "unix:///var/run/docker.sock", local: true },
      ],
    });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "127.0.0.1:8443",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "writer-server",
      deviceId: "dev-1",
      vault: "vault",
      agents: [{ backend: "claude", installed: false }],
      gateway: { state: "off" },
    });
    ipc.agentsInstall.mockResolvedValue({ version: "2.1.325" });
    ipc.credentialsStatus.mockResolvedValueOnce(false).mockResolvedValue(true);
    ipc.forwardLogin.mockResolvedValue(null);
    ipc.loginStart.mockResolvedValue("login-1");
    let done = 0;
    render(<ServerSetupDialog onClose={() => {}} onDone={() => done++} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    const start = container.querySelector<HTMLButtonElement>("[data-test=server-start]")!;
    act(() => start.click());
    await flush();
    expect(ipc.startAndPair).toHaveBeenCalledTimes(1);
    const startArg = ipc.startAndPair.mock.calls[0]![0] as Record<string, unknown>;
    expect(startArg.port).toBe(8443);
    expect(startArg.bind).toBe("127.0.0.1");
    expect(startArg.address).toBe("127.0.0.1:8443");
    expect(container.querySelector("[data-test=server-step-git]")).not.toBeNull();
    pastGit();
    const install = container.querySelector<HTMLButtonElement>(
      "[data-test=server-agent-install-claude]",
    )!;
    act(() => install.click());
    await flush();
    expect(ipc.agentsInstall).toHaveBeenCalledWith("h1", "claude", false);
    expect(container.textContent).not.toContain("Matrix gateway comes with the gateway setup.");
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-agents-next]")!.click(),
    );
    const forward = container.querySelector<HTMLButtonElement>(
      "[data-test=server-login-forward-claude]",
    )!;
    act(() => forward.click());
    await flush();
    expect(ipc.loginStart).toHaveBeenCalledWith("h1", "claude");
    act(() =>
      emitLoginOutput({
        loginId: "login-1",
        stream: "stdout",
        text: "Open https://example.test/device\n",
      }),
    );
    await flush();
    expect(container.textContent).toContain("Open https://example.test/device");
    act(() => emitLoginFinished({ loginId: "login-1", backend: "claude", ok: true, error: null }));
    await flush();
    expect(container.textContent).toContain("Configured");
    await nextToGateway();
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-gateway-next]")!.click(),
    );
    await flush();
    expect(container.textContent).toContain("Vault vault · Writer 0.16.0");
    expect(container.textContent).toContain("Claude Code not installed");
    expect(container.textContent).toContain("Gateway: off");
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-done]")!.click());
    expect(done).toBe(1);
  });

  const setLoginsMocks = () => {
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "127.0.0.1:8443",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "writer-server",
      deviceId: "dev-1",
      vault: "vault",
      agents: [],
      gateway: { state: "off" },
    });
    ipc.credentialsStatus.mockResolvedValue(false);
  };

  const openLoginsStep = async () => {
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    pastGit();
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-agents-next]")!.click(),
    );
  };

  it("streams Claude login output, sends input, stops and settles on the terminal event", async () => {
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    ipc.loginStart.mockResolvedValue("login-1");
    const forward = container.querySelector<HTMLButtonElement>(
      "[data-test=server-login-forward-claude]",
    )!;
    act(() => {
      forward.click();
      forward.click();
    });
    await flush();
    expect(ipc.loginStart).toHaveBeenCalledTimes(1);
    expect(ipc.loginStart).toHaveBeenCalledWith("h1", "claude");
    act(() =>
      emitLoginOutput({
        loginId: "login-1",
        stream: "stdout",
        text: "Open https://example.test/device\n",
      }),
    );
    await flush();
    const output = container.querySelector<HTMLElement>("[data-test=server-login-output]")!;
    expect(output.textContent).toContain("Open https://example.test/device");
    // an event for another login is ignored
    act(() => emitLoginOutput({ loginId: "login-other", stream: "stdout", text: "NOT-MINE\n" }));
    await flush();
    expect(output.textContent).not.toContain("NOT-MINE");
    const input = container.querySelector<HTMLInputElement>("[data-test=server-login-input]")!;
    setInput(input, "code-1234");
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-login-send]")!.click());
    await flush();
    expect(ipc.loginInput).toHaveBeenCalledWith("login-1", "code-1234");
    // terminal failure keeps the output visible and the row retryable
    act(() =>
      emitLoginFinished({
        loginId: "login-1",
        backend: "claude",
        ok: false,
        error: "no sk-ant- login token was produced",
      }),
    );
    await flush();
    expect(container.textContent).toContain("no sk-ant- login token was produced");
    expect(container.querySelector("[data-test=server-login-stop]")).toBeNull();
    // restart, then Stop clears at once and calls the stop command
    ipc.loginStart.mockResolvedValue("login-2");
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-login-forward-claude]")!
        .click(),
    );
    await flush();
    act(() =>
      emitLoginOutput({
        loginId: "login-2",
        stream: "stdout",
        text: "Visit https://example.test\n",
      }),
    );
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-login-stop]")!.click());
    expect(ipc.loginStop).toHaveBeenCalledWith("login-2");
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).toBeNull();
    // a late finish from the stopped login changes nothing
    act(() =>
      emitLoginFinished({
        loginId: "login-2",
        backend: "claude",
        ok: false,
        error: "the login was stopped",
      }),
    );
    await flush();
    expect(container.textContent).not.toContain("the login was stopped");
    // a successful login settles Configured and clears the stream
    ipc.loginStart.mockResolvedValue("login-3");
    ipc.credentialsStatus.mockResolvedValue(true);
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-login-forward-claude]")!
        .click(),
    );
    await flush();
    act(() => emitLoginFinished({ loginId: "login-3", backend: "claude", ok: true, error: null }));
    await flush();
    expect(container.textContent).toContain("Configured");
    expect(container.querySelector("[data-test=server-login-stream]")).toBeNull();
  });

  it("buffers login events until the id resolves and ignores foreign ids", async () => {
    let resolveStart: (id: string) => void = () => {};
    ipc.loginStart.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStart = resolve;
        }),
    );
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    const forward = container.querySelector<HTMLButtonElement>(
      "[data-test=server-login-forward-claude]",
    )!;
    act(() => forward.click());
    await flush();
    // before loginStart resolves, events are buffered: foreign ones are never adopted
    act(() => emitLoginOutput({ loginId: "login-foreign", stream: "stdout", text: "FOREIGN\n" }));
    act(() =>
      emitLoginFinished({ loginId: "login-foreign", backend: "claude", ok: true, error: null }),
    );
    act(() =>
      emitLoginOutput({ loginId: "login-real", stream: "stdout", text: "REAL-BUFFERED\n" }),
    );
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
    expect(container.textContent).not.toContain("FOREIGN");
    expect(container.textContent).not.toContain("REAL-BUFFERED");
    expect(ipc.loginStop).not.toHaveBeenCalled();
    act(() => resolveStart("login-real"));
    await flush();
    const output = container.querySelector<HTMLElement>("[data-test=server-login-output]")!;
    expect(output.textContent).toContain("REAL-BUFFERED");
    expect(output.textContent).not.toContain("FOREIGN");
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
    // foreign events after the id resolves are ignored too
    act(() => emitLoginOutput({ loginId: "login-other", stream: "stdout", text: "LATE\n" }));
    act(() =>
      emitLoginFinished({
        loginId: "login-unknown",
        backend: "claude",
        ok: false,
        error: "FOREIGN-FAIL",
      }),
    );
    await flush();
    expect(output.textContent).not.toContain("LATE");
    expect(container.textContent).not.toContain("FOREIGN-FAIL");
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
  });

  it("applies only a buffered finish for the resolved login", async () => {
    let resolveStart: (id: string) => void = () => {};
    ipc.loginStart.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStart = resolve;
        }),
    );
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-login-forward-claude]")!
        .click(),
    );
    await flush();
    act(() =>
      emitLoginOutput({ loginId: "login-1", stream: "stdout", text: "SHOULD-NOT-APPLY\n" }),
    );
    act(() =>
      emitLoginFinished({
        loginId: "login-1",
        backend: "claude",
        ok: false,
        error: "buffered failure",
      }),
    );
    await flush();
    expect(container.textContent).not.toContain("buffered failure");
    act(() => resolveStart("login-1"));
    await flush();
    expect(container.textContent).toContain("buffered failure");
    expect(container.textContent).toContain("SHOULD-NOT-APPLY");
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
  });

  it("ignores a stale finish from a stopped login after restarting", async () => {
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    ipc.loginStart.mockResolvedValueOnce("login-old");
    const forward = container.querySelector<HTMLButtonElement>(
      "[data-test=server-login-forward-claude]",
    )!;
    act(() => forward.click());
    await flush();
    act(() => emitLoginOutput({ loginId: "login-old", stream: "stdout", text: "old output\n" }));
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-login-stop]")!.click());
    expect(ipc.loginStop).toHaveBeenCalledWith("login-old");
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).toBeNull();
    let resolveNew: (id: string) => void = () => {};
    ipc.loginStart.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveNew = resolve;
        }),
    );
    act(() => forward.click());
    await flush();
    // the old login's late finish arrives while the new login is still starting
    act(() =>
      emitLoginFinished({
        loginId: "login-old",
        backend: "claude",
        ok: false,
        error: "the login was stopped",
      }),
    );
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
    expect(container.textContent).not.toContain("the login was stopped");
    act(() => resolveNew("login-new"));
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
    expect(container.textContent).not.toContain("the login was stopped");
    // a stale finish after the new id resolved is ignored as well
    act(() =>
      emitLoginFinished({
        loginId: "login-old",
        backend: "claude",
        ok: false,
        error: "stale again",
      }),
    );
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).not.toBeNull();
    expect(container.textContent).not.toContain("stale again");
    act(() =>
      emitLoginFinished({ loginId: "login-new", backend: "claude", ok: true, error: null }),
    );
    await flush();
    expect(container.querySelector("[data-test=server-login-stream]")).toBeNull();
  });

  it("a login stopped before its id came is stopped on the host, and leaves the next one alone", async () => {
    setLoginsMocks();
    const starts: { resolve: (id: string) => void; reject: (e: Error) => void }[] = [];
    ipc.loginStart.mockImplementation(
      () => new Promise((resolve, reject) => starts.push({ resolve, reject })),
    );
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    const signIn = () => click("[data-test=server-login-forward-claude]");
    const stop = () => click("[data-test=server-login-stop]");
    await signIn();
    await stop();
    await signIn();
    await act(async () => starts[0]!.resolve("login-1"));
    expect(ipc.loginStop).toHaveBeenCalledWith("login-1");
    act(() => emitLoginOutput({ loginId: "login-2", stream: "stdout", text: "second\n" }));
    await act(async () => starts[1]!.resolve("login-2"));
    expect(at("[data-test=server-login-output]")!.textContent).toContain("second");
    // the same when the first one fails instead
    await stop();
    await signIn();
    await stop();
    await signIn();
    await act(async () => starts[2]!.reject(new Error("no answer")));
    expect(container.textContent).not.toContain("no answer");
    await act(async () => starts[3]!.resolve("login-4"));
    expect(at("[data-test=server-login-input]")).not.toBeNull();
  });

  it("applies buffered output when the login fails before its id resolves", async () => {
    let rejectStart: (e: Error) => void = () => {};
    ipc.loginStart.mockImplementation(
      () =>
        new Promise((_resolve, reject) => {
          rejectStart = reject;
        }),
    );
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-login-forward-claude]")!
        .click(),
    );
    await flush();
    act(() => emitLoginOutput({ loginId: "login-1", stream: "stdout", text: "BEFORE-FAIL\n" }));
    await flush();
    act(() => rejectStart(new Error("could not start")));
    await flush();
    expect(container.textContent).toContain("BEFORE-FAIL");
    expect(container.textContent).toContain("could not start");
  });

  it("closing the dialog stops a pending Claude login without waiting", async () => {
    let resolveStart: (id: string) => void = () => {};
    ipc.loginStart.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStart = resolve;
        }),
    );
    setLoginsMocks();
    const onClose = vi.fn();
    render(<ServerSetupDialog onClose={onClose} onDone={() => {}} />);
    await flush();
    await openLoginsStep();
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-login-forward-claude]")!
        .click(),
    );
    await flush();
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    expect(onClose).toHaveBeenCalledTimes(1);
    act(() => resolveStart("login-9"));
    await flush();
    expect(ipc.loginStop).toHaveBeenCalledWith("login-9");
  });

  it("a repeated Start click while pending does nothing", async () => {
    let resolveStart: (v: unknown) => void = () => {};
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStart = resolve;
        }),
    );
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    const next = container.querySelector<HTMLButtonElement>("[data-test=server-next]")!;
    act(() => next.click());
    const start = container.querySelector<HTMLButtonElement>("[data-test=server-start]")!;
    act(() => start.click());
    act(() => start.click());
    await flush();
    expect(ipc.startAndPair).toHaveBeenCalledTimes(1);
    expect(container.querySelector("[data-test=server-starting]")).not.toBeNull();
    act(() => resolveStart({ id: "h1", name: "S", address: "a", hostId: "h", deviceId: "d" }));
  });

  const setInput = (el: HTMLInputElement, value: string) => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    act(() => {
      setter.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };

  it("treats untouched loopback defaults as unset for a remote context and restores them", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [
        { name: "default", current: true, endpoint: "unix:///var/run/docker.sock", local: true },
        { name: "ssh://builder", current: false, endpoint: "ssh://host", local: false },
      ],
    });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "192.168.1.10:9000",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "writer-server",
      deviceId: "dev-1",
      vault: "vault",
      agents: [],
      gateway: { state: "off" },
    });
    const pickContext = async (value: string) => {
      act(() =>
        document
          .querySelector<HTMLButtonElement>('[data-dropdown-trigger="Docker context"]')!
          .click(),
      );
      await flush();
      act(() => document.querySelector<HTMLElement>(`[data-dropdown-option="${value}"]`)!.click());
      await flush();
    };
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    const addressInput = () =>
      container.querySelector<HTMLInputElement>("[data-test=server-host-address]")!;
    const bindInput = () => container.querySelector<HTMLInputElement>("[data-test=server-bind]")!;
    expect(addressInput().value).toBe("127.0.0.1:8443");
    expect(bindInput().value).toBe("127.0.0.1");
    // untouched fields under a remote context: the loopback address is cleared and bind
    // defaults to 0.0.0.0
    await pickContext("ssh://builder");
    expect(addressInput().value).toBe("");
    expect(bindInput().value).toBe("0.0.0.0");
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    expect(ipc.startAndPair).not.toHaveBeenCalled();
    expect(container.textContent).toContain("Host address is required");
    // typing only the host address proceeds with bind 0.0.0.0
    const back = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find(
      (b) => b.textContent === "Back",
    )!;
    act(() => back.click());
    setInput(addressInput(), "192.168.1.10:9000");
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    expect(ipc.startAndPair).toHaveBeenCalledTimes(1);
    const startArg = ipc.startAndPair.mock.calls[0]![0] as Record<string, unknown>;
    expect(startArg.address).toBe("192.168.1.10:9000");
    expect(startArg.bind).toBe("0.0.0.0");
    expect(startArg.context).toBe("ssh://builder");
  });

  it("offers one Default option when Docker lists its default context", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [
        { name: "default", current: true, endpoint: "unix:///var/run/docker.sock", local: true },
        { name: "ssh://builder", current: false, endpoint: "ssh://host", local: false },
      ],
    });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() =>
      document
        .querySelector<HTMLButtonElement>('[data-dropdown-trigger="Docker context"]')!
        .click(),
    );
    await flush();
    const labels = Array.from(document.querySelectorAll<HTMLElement>("[data-dropdown-option]")).map(
      (el) => el.textContent?.trim(),
    );
    expect(labels).toEqual(["default", "ssh://builder"]);
  });

  it("preselects the current context name and sends it explicitly", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [
        { name: "default", current: false, endpoint: "unix:///var/run/docker.sock", local: true },
        {
          name: "desktop-linux",
          current: true,
          endpoint: "unix:///home/u/.docker/run/docker.sock",
          local: true,
        },
      ],
    });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "127.0.0.1:8443",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "writer-server",
      deviceId: "dev-1",
      vault: "vault",
      agents: [],
      gateway: { state: "off" },
    });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    const startArg = ipc.startAndPair.mock.calls[0]![0] as Record<string, unknown>;
    expect(startArg.context).toBe("desktop-linux");
  });

  it("switching back to the local context restores the untouched local defaults", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [
        { name: "default", current: true, endpoint: "unix:///var/run/docker.sock", local: true },
        { name: "ssh://builder", current: false, endpoint: "ssh://host", local: false },
      ],
    });
    const pickContext = async (value: string) => {
      act(() =>
        document
          .querySelector<HTMLButtonElement>('[data-dropdown-trigger="Docker context"]')!
          .click(),
      );
      await flush();
      act(() => document.querySelector<HTMLElement>(`[data-dropdown-option="${value}"]`)!.click());
      await flush();
    };
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await pickContext("ssh://builder");
    expect(
      container.querySelector<HTMLInputElement>("[data-test=server-host-address]")!.value,
    ).toBe("");
    expect(container.querySelector<HTMLInputElement>("[data-test=server-bind]")!.value).toBe(
      "0.0.0.0",
    );
    await pickContext("default");
    expect(
      container.querySelector<HTMLInputElement>("[data-test=server-host-address]")!.value,
    ).toBe("127.0.0.1:8443");
    expect(container.querySelector<HTMLInputElement>("[data-test=server-bind]")!.value).toBe(
      "127.0.0.1",
    );
  });

  it("Done shows vault agents gateway and never claims Connected after host.info fails", async () => {
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "127.0.0.1:8443",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockRejectedValue(new Error("host offline"));
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    pastGit();
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-agents-next]")!.click(),
    );
    await nextToGateway();
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-gateway-next]")!.click(),
    );
    expect(container.textContent).toContain("Not connected");
    expect(container.textContent).not.toContain("· Connected");
    expect(container.querySelector("[data-test=server-done-error]")).not.toBeNull();
    expect(container.textContent).toContain("host offline");
  });

  it("the host row shows vault, agents and gateway state", async () => {
    ipc.hostsList.mockResolvedValue([
      {
        id: "h1",
        name: "Studio",
        address: "127.0.0.1:8443",
        hostId: "host-1",
        deviceId: "dev-1",
        version: "0.16.0",
      },
    ]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      version: "0.16.0",
      hostName: "writer-server",
      vault: "vault",
      error: null,
      agents: [
        { backend: "claude", installed: true, version: "2.1.325" },
        { backend: "opencode", installed: false },
      ],
      gateway: { state: "off" },
    });
    render(<ServerSection />);
    await flush();
    expect(container.textContent).toContain("Vault vault");
    expect(container.textContent).toContain("Claude Code 2.1.325");
    expect(container.textContent).toContain("OpenCode not installed");
    expect(container.textContent).toContain("Gateway: off");
  });

  it("a pending Install shows Installing… and a repeated click does nothing", async () => {
    let resolveInstall: (v: unknown) => void = () => {};
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockResolvedValue({
      id: "h1",
      name: "Writer server",
      address: "127.0.0.1:8443",
      hostId: "host-1",
      deviceId: "dev-1",
      version: "0.16.0",
    });
    ipc.hostInfo.mockResolvedValue({
      version: "0.16.0",
      hostId: "host-1",
      hostName: "writer-server",
      deviceId: "dev-1",
      vault: "vault",
      agents: [{ backend: "claude", installed: false }],
      gateway: { state: "off" },
    });
    ipc.agentsInstall.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveInstall = resolve;
        }),
    );
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    pastGit();
    const install = container.querySelector<HTMLButtonElement>(
      "[data-test=server-agent-install-claude]",
    )!;
    act(() => install.click());
    act(() => install.click());
    expect(ipc.agentsInstall).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("Installing…");
    act(() => resolveInstall({ version: "2.1.325" }));
    await flush();
  });

  it("Show logs shows a failed start's stored reason", async () => {
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockRejectedValue(new Error("the server image could not be pulled"));
    ipc.containerLogs.mockResolvedValue("the server image could not be pulled");
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-show-logs]")!.click());
    await flush();
    expect(ipc.containerLogs).toHaveBeenCalledWith("writer-server", "default", 80);
    expect(container.querySelector("[data-test=server-container-logs]")!.textContent).toBe(
      "the server image could not be pulled",
    );
    expect(container.textContent).not.toContain("Not available");
  });

  it("Show logs shows a loading state and ignores a repeated click", async () => {
    let resolveLogs: (v: unknown) => void = () => {};
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [] });
    ipc.startAndPair.mockRejectedValue(new Error("start failed"));
    ipc.containerLogs.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveLogs = resolve;
        }),
    );
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-next]")!.click());
    act(() => container.querySelector<HTMLButtonElement>("[data-test=server-start]")!.click());
    await flush();
    const showLogs = container.querySelector<HTMLButtonElement>("[data-test=server-show-logs]")!;
    act(() => showLogs.click());
    act(() => showLogs.click());
    expect(ipc.containerLogs).toHaveBeenCalledTimes(1);
    expect(container.querySelector("[data-test=server-logs-loading]")).not.toBeNull();
    expect(container.textContent).toContain("Loading…");
    act(() => resolveLogs("the log line"));
    await flush();
    expect(container.textContent).toContain("the log line");
  });

  it("Stop shows Stopping… and ignores a repeated click; host logs load with a loading line", async () => {
    let resolveStop: (v: unknown) => void = () => {};
    let resolveTail: (v: unknown) => void = () => {};
    ipc.hostsList.mockResolvedValue([
      {
        id: "h1",
        name: "Studio",
        address: "127.0.0.1:8443",
        hostId: "host-1",
        deviceId: "dev-1",
        version: "0.16.0",
        container: "writer-server",
      },
    ]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      version: "0.16.0",
      hostName: "writer-server",
      vault: "vault",
      error: null,
      agents: [],
      gateway: { state: "off" },
    });
    ipc.stopHost.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStop = resolve;
        }),
    );
    ipc.logsTail.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveTail = resolve;
        }),
    );
    ipc.containerLogs.mockResolvedValue("");
    render(<ServerSection />);
    await flush();
    const stop = container.querySelector<HTMLButtonElement>("[data-server-stop=h1]")!;
    act(() => stop.click());
    act(() => stop.click());
    expect(ipc.stopHost).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("Stopping…");
    act(() => resolveStop(null));
    await flush();
    const logs = container.querySelector<HTMLButtonElement>("[data-server-logs=h1]")!;
    act(() => logs.click());
    act(() => logs.click());
    expect(ipc.logsTail).toHaveBeenCalledTimes(1);
    expect(container.querySelector("[data-server-log-loading=h1]")).not.toBeNull();
    expect(container.textContent).toContain("Loading logs…");
    act(() => resolveTail([{ ts: "t", level: "info", target: "serve", message: "started" }]));
    await flush();
    expect(container.textContent).toContain("started");
  });

  const openGatewayStep = async () => {
    await openLoginsStep();
    await nextToGateway();
  };

  it("gateway step enables the gateway feature before logging in or pairing on a fresh host", async () => {
    setLoginsMocks();
    ipc.gatewayConfigSet.mockResolvedValue({
      enabled: true,
      homeserver: "https://matrix.example",
      botUser: "@writer:example",
      allowlist: [],
      defaultProject: "",
      defaultAgent: "",
      defaultModel: "",
      defaultModelBackend: "",
      commandApprovals: false,
    });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openGatewayStep();
    const login = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-login]")!;
    const pair = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-pair]")!;
    expect(login.disabled).toBe(true);
    expect(pair.disabled).toBe(true);
    expect(container.querySelector("[data-test=server-gateway-enable]")).toBeNull();
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-homeserver]")!,
      "https://matrix.example",
    );
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-user]")!,
      "@writer:example",
    );
    // no password and no token yet
    expect(login.disabled).toBe(true);
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-password]")!,
      "SECRET-PASSWORD",
    );
    act(() => login.click());
    await flush();
    expect(ipc.gatewayConfigSet).toHaveBeenCalledWith("h1", {
      enabled: true,
      homeserver: "https://matrix.example",
      botUser: "@writer:example",
    });
    expect(ipc.gatewayConfigSet.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.gatewayLogin.mock.invocationCallOrder[0],
    );
    // the host still says "off" (nobody is paired), but this login worked
    expect(pair.disabled).toBe(false);
    act(() => pair.click());
    await flush();
    expect(ipc.gatewayPairingCode).toHaveBeenCalledWith("h1");
    expect(ipc.gatewayConfigSet.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.gatewayPairingCode.mock.invocationCallOrder[0],
    );
  });

  it("gateway step logs in once with the typed credentials, clears them and never renders them", async () => {
    let resolveLogin: (v: unknown) => void = () => {};
    ipc.gatewayLogin.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveLogin = resolve;
        }),
    );
    ipc.gatewayConfigGet.mockResolvedValue({
      enabled: true,
      homeserver: "",
      botUser: "",
      allowlist: [],
      defaultProject: "",
      defaultAgent: "",
      defaultModel: "",
      defaultModelBackend: "",
      commandApprovals: false,
    });
    setLoginsMocks();
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openGatewayStep();
    const homeserver = container.querySelector<HTMLInputElement>(
      "[data-test=server-gateway-homeserver]",
    )!;
    const user = container.querySelector<HTMLInputElement>("[data-test=server-gateway-user]")!;
    const password = container.querySelector<HTMLInputElement>(
      "[data-test=server-gateway-password]",
    )!;
    const token = container.querySelector<HTMLInputElement>("[data-test=server-gateway-token]")!;
    const login = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-login]")!;
    expect(login.disabled).toBe(true);
    setInput(homeserver, "https://matrix.example");
    setInput(user, "@writer:example");
    setInput(password, "SECRET-PASSWORD");
    setInput(token, "SECRET-TOKEN");
    expect(login.disabled).toBe(false);
    act(() => {
      login.click();
      login.click();
    });
    await flush();
    expect(ipc.gatewayLogin).toHaveBeenCalledTimes(1);
    expect(ipc.gatewayLogin).toHaveBeenCalledWith(
      "h1",
      "https://matrix.example",
      "@writer:example",
      "SECRET-PASSWORD",
      "SECRET-TOKEN",
    );
    // typed once and cleared from the dialog state at once
    expect(password.value).toBe("");
    expect(token.value).toBe("");
    expect(container.textContent).not.toContain("SECRET-PASSWORD");
    expect(container.textContent).not.toContain("SECRET-TOKEN");
    act(() => resolveLogin({ ok: true, userId: "@writer:example", deviceId: "dev" }));
    await flush();
    expect(container.querySelector("[data-test=server-gateway-state]")!.textContent).toContain(
      "off",
    );
  });

  it("gateway step pairs, shows the SAS emoji and accepts/rejects, and saves defaults", async () => {
    setLoginsMocks();
    ipc.hostInfo.mockResolvedValue({ ...INFO, features: ["opencode"], agents: BOTH });
    ipc.gatewayConfigGet.mockResolvedValue({
      enabled: true,
      homeserver: "https://matrix.example",
      botUser: "@writer:example",
      allowlist: [],
      defaultProject: "Projects/Old",
      defaultAgent: "claude",
      defaultModel: "",
      defaultModelBackend: "",
      commandApprovals: false,
    });
    ipc.gatewayStatus
      .mockResolvedValueOnce({ state: "connected", allowlist: [], rooms: 0, lastError: null })
      .mockResolvedValue({
        state: "connected",
        sas: {
          emojis: [{ symbol: "CAT", description: "Cat" }],
          decimals: [1, 2, 3],
          emojiLine: "CAT Cat",
          descriptionLine: "Verify",
          flowId: "flow-1",
        },
        allowlist: [],
        rooms: 1,
        lastError: null,
      });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openGatewayStep();
    expect(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-default-project]")!
        .value,
    ).toBe("Projects/Old");
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-gateway-pair]")!.click(),
    );
    await flush();
    expect(ipc.gatewayPairingCode).toHaveBeenCalledWith("h1");
    expect(container.textContent).toContain("!pair ABCD-EFGH");
    const sas = container.querySelector("[data-test=server-gateway-sas]")!;
    expect(sas.textContent).toContain("CAT");
    expect(sas.textContent).toContain("Cat");
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-gateway-verify-accept]")!
        .click(),
    );
    await flush();
    expect(ipc.gatewayVerificationAccept).toHaveBeenCalledWith("h1", "flow-1");
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-gateway-verify-reject]")!
        .click(),
    );
    await flush();
    expect(ipc.gatewayVerificationReject).toHaveBeenCalledWith("h1", "flow-1");
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-default-project]")!,
      "Projects/Demo",
    );
    await pick("Default agent", "opencode");
    act(() =>
      container
        .querySelector<HTMLButtonElement>("[data-test=server-gateway-save-defaults]")!
        .click(),
    );
    await flush();
    expect(ipc.gatewayConfigSet).toHaveBeenCalledWith("h1", {
      defaultProject: "Projects/Demo",
      defaultAgent: "opencode",
    });
  });

  it("gateway step shows a refused login's reason without keeping the credentials", async () => {
    setLoginsMocks();
    ipc.gatewayConfigGet.mockResolvedValue({
      enabled: true,
      homeserver: "",
      botUser: "",
      allowlist: [],
      defaultProject: "",
      defaultAgent: "",
      defaultModel: "",
      defaultModelBackend: "",
      commandApprovals: false,
    });
    ipc.gatewayLogin.mockRejectedValue(new Error("the homeserver refused the login"));
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openGatewayStep();
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-homeserver]")!,
      "https://matrix.example",
    );
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-user]")!,
      "@writer:example",
    );
    const password = container.querySelector<HTMLInputElement>(
      "[data-test=server-gateway-password]",
    )!;
    setInput(password, "SECRET-PASSWORD");
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-gateway-login]")!.click(),
    );
    await flush();
    expect(container.querySelector("[data-test=server-gateway-error]")!.textContent).toContain(
      "the homeserver refused the login",
    );
    expect(password.value).toBe("");
    expect(container.textContent).not.toContain("SECRET-PASSWORD");
  });

  const INFO = {
    version: "0.16.0",
    hostId: "host-1",
    hostName: "writer-server",
    deviceId: "dev-1",
    vault: "vault",
    agents: [] as unknown[],
    gateway: { state: "off" },
  };
  const BOTH = [
    { backend: "claude", installed: true, version: "2.1.325" },
    { backend: "opencode", installed: true, version: "2.5.1" },
  ];
  const STUDIO = {
    id: "h1",
    name: "Studio",
    address: "127.0.0.1:8443",
    hostId: "host-1",
    deviceId: "dev-1",
    version: "0.16.0",
    container: "writer-server",
  };
  const CONFIG = {
    enabled: true,
    homeserver: "https://matrix.example",
    botUser: "@writer:example",
    allowlist: [] as string[],
    defaultProject: "",
    defaultAgent: "",
    defaultModel: "",
    defaultModelBackend: "",
    commandApprovals: false,
  };
  const IDLE = { state: "connected", allowlist: [] as string[], rooms: 0, lastError: null };

  const pick = async (label: string, value: string) => {
    act(() =>
      document.querySelector<HTMLButtonElement>(`[data-dropdown-trigger="${label}"]`)!.click(),
    );
    await flush();
    act(() => document.querySelector<HTMLElement>(`[data-dropdown-option="${value}"]`)!.click());
    await flush();
  };
  const click = async (selector: string) => {
    act(() => container.querySelector<HTMLButtonElement>(selector)!.click());
    await flush();
  };
  const at = (selector: string) => container.querySelector<HTMLElement>(selector);
  /** The settings page with one host in `status`. */
  const showHost = async (check: Record<string, unknown> = {}, stored: object = STUDIO) => {
    setLoginsMocks();
    ipc.hostsList.mockResolvedValue([stored]);
    ipc.testConnection.mockResolvedValue({
      status: "connected",
      version: "0.16.0",
      hostName: "writer-server",
      vault: "vault",
      error: null,
      ...check,
    });
    render(<ServerSection />);
    await flush();
  };
  /** The gateway of an existing host, with these settings. */
  const openGateway = async (config: Record<string, unknown> = {}, status: unknown = IDLE) => {
    let stored = { ...CONFIG, ...config };
    ipc.gatewayConfigGet.mockImplementation(async () => stored);
    ipc.gatewayConfigSet.mockImplementation(
      async (_id: string, patch: object) => (stored = { ...stored, ...patch }),
    );
    ipc.gatewayStatus.mockResolvedValue(status);
    await showHost();
    await click("[data-server-matrix=h1]");
  };

  it("reopens the agent step of a configured host from its row", async () => {
    await showHost();
    await click("[data-server-configure=h1]");
    expect(at("[data-test=server-step-agents]")).not.toBeNull();
    expect(container.textContent).toContain("Configure Studio");
    expect(ipc.hostInfo).toHaveBeenCalledWith("h1");
    expect(ipc.dockerInfo).not.toHaveBeenCalled();
    expect(ipc.startAndPair).not.toHaveBeenCalled();
  });

  it("opens the Git of a configured host from its row, and reads the row's line again after it", async () => {
    await showHost();
    expect(at("[data-server-git=h1]")!.textContent).toContain("Git: Not set up");
    await click("[data-server-git-open=h1]");
    expect(at("[data-test=server-step-git]")).not.toBeNull();
    expect(ipc.startAndPair).not.toHaveBeenCalled();
    ipc.gitView.mockResolvedValue({ status: { kind: "private" }, unpublished: [] });
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    await flush();
    expect(at("[data-server-git=h1]")!.textContent).toContain("Git: Versions stay on this server");
  });

  it("names the deploy keys that a removed server leaves on its forge", async () => {
    await showHost();
    act(() => root.render(<></>));
    ipc.hostsList.mockResolvedValue([STUDIO, { ...STUDIO, id: "h2", name: "Attic" }]);
    render(<ServerSection />);
    await flush();
    const line = "Delete the deploy key “Writer: Studio” on GitHub";
    const other = "Delete the deploy key “Writer: Attic” on GitHub";
    for (const [id, said, key] of [
      ["h1", line, "ssh-ed25519 A"],
      ["h2", other, "ssh-ed25519 B"],
    ]) {
      const keysLeft = [{ line: said, page: null, public: key }];
      ipc.removeHost.mockResolvedValue({ end: "removed", keysLeft });
      await click(`[data-server-remove-menu=${id}]`);
      await click(`[data-server-remove=${id}]`);
    }
    // the first server's stays beside the second's
    expect(at("[data-server-keys-left]")!.textContent).toContain(line);
    expect(at("[data-server-keys-left]")!.textContent).toContain(other);
    act(() => at("[data-server-keys-left] > button")!.click());
    expect(at("[data-server-keys-left]")).toBeNull();
    expect(ipc.gitKeysLeft).toHaveBeenLastCalledWith(["ssh-ed25519 A", "ssh-ed25519 B"]);
  });

  it("names them again when Settings is opened later, until they are dismissed", async () => {
    const line = "Delete the deploy key “Writer: Studio” on GitHub";
    ipc.gitKeysLeft.mockResolvedValue([{ line, page: null, public: "ssh-ed25519 A" }]);
    render(<ServerSection />);
    await flush();
    expect(ipc.gitKeysLeft.mock.calls).toEqual([[[]]]);
    expect(at("[data-server-keys-left]")!.textContent).toContain(line);
  });

  it("opens the gateway of a configured host from its row", async () => {
    await openGateway();
    expect(at("[data-test=server-step-gateway]")).not.toBeNull();
    expect(ipc.gatewayStatus).toHaveBeenCalledWith("h1");
    expect(ipc.startAndPair).not.toHaveBeenCalled();
  });

  it("an offline host offers neither Configure nor Matrix", async () => {
    await showHost({ status: "offline" });
    expect(at("[data-server-configure=h1]")).toBeNull();
    expect(at("[data-server-matrix=h1]")).toBeNull();
  });

  it("the gateway step shows the emoji the phone started, and stops reading when it closes", async () => {
    vi.useFakeTimers();
    try {
      await openGateway();
      await click("[data-test=server-gateway-pair]");
      expect(at("[data-test=server-gateway-pairing]")!.textContent).toContain(
        "!pair ABCD-EFGH to @writer:example in an encrypted direct message",
      );
      const typed = at("[data-test=server-gateway-homeserver]") as HTMLInputElement;
      setInput(typed, "https://typed.example");
      // the user pairs, then starts the verification on the phone, only now
      ipc.gatewayStatus.mockResolvedValue({
        ...IDLE,
        allowlist: ["@me:example"],
        sas: {
          emojis: [{ symbol: "CAT", description: "Cat" }],
          decimals: [1, 2, 3],
          emojiLine: "CAT Cat",
          descriptionLine: "Verify",
          flowId: "flow-1",
        },
      });
      await act(async () => void (await vi.advanceTimersByTimeAsync(3_000)));
      expect(at("[data-test=server-gateway-sas]")).not.toBeNull();
      expect(at("[data-test=server-gateway-paired]")!.textContent).toContain("verify the bot");
      expect(at("[data-test=server-gateway-pairing]")).toBeNull();
      expect(typed.value).toBe("https://typed.example");
      // one read at a time: a slow answer is waited for
      let answer: (v: unknown) => void = () => {};
      ipc.gatewayStatus.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
      await act(async () => void (await vi.advanceTimersByTimeAsync(3_000)));
      const pending = ipc.gatewayStatus.mock.calls.length;
      await act(async () => void (await vi.advanceTimersByTimeAsync(30_000)));
      expect(ipc.gatewayStatus).toHaveBeenCalledTimes(pending);
      await act(async () => answer(IDLE));
      act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
      await act(async () => void (await vi.advanceTimersByTimeAsync(30_000)));
      expect(ipc.gatewayStatus).toHaveBeenCalledTimes(pending);
    } finally {
      vi.useRealTimers();
    }
  });

  it("removes a paired account and changes the gateway's switches", async () => {
    const both = ["@a:x", "@b:x"];
    await openGateway({ allowlist: both }, { ...IDLE, allowlist: both });
    await click('[aria-label="Remove @a:x"]');
    expect(ipc.gatewayConfigSet).toHaveBeenLastCalledWith("h1", { allowlist: ["@b:x"] });
    await click("[data-test=server-gateway-command-approvals] [role=switch]");
    expect(ipc.gatewayConfigSet).toHaveBeenLastCalledWith("h1", { commandApprovals: true });
    await click("[data-test=server-gateway-enabled] [role=switch]");
    expect(ipc.gatewayConfigSet).toHaveBeenLastCalledWith("h1", { enabled: false });
    // off, the status names nobody; the accounts still show
    ipc.gatewayStatus.mockResolvedValue({ state: "off", allowlist: [] });
    expect(at("[data-test=server-gateway-accounts]")!.textContent).toContain("@b:x");
  });

  it("the first login sends this computer's permission mode, and a select changes it later", async () => {
    useSettingsStore.setState((s) => ({
      settings: { ...s.settings, "agent.permission-mode": "acceptEdits" },
    }));
    await openGateway(
      { enabled: false, homeserver: "", botUser: "", permissionMode: "manual" },
      { state: "unconfigured" },
    );
    setInput(at("[data-test=server-gateway-homeserver]") as HTMLInputElement, "https://m.example");
    setInput(at("[data-test=server-gateway-user]") as HTMLInputElement, "@w:m.example");
    setInput(at("[data-test=server-gateway-token]") as HTMLInputElement, "SECRET");
    await click("[data-test=server-gateway-login]");
    expect(ipc.gatewayConfigSet).toHaveBeenCalledWith("h1", {
      enabled: true,
      homeserver: "https://m.example",
      botUser: "@w:m.example",
      permissionMode: "acceptEdits",
    });
    await pick("Permission mode", "plan");
    expect(ipc.gatewayConfigSet).toHaveBeenLastCalledWith("h1", { permissionMode: "plan" });
  });

  it("turning a configured gateway on again leaves its permission mode alone", async () => {
    useSettingsStore.setState((s) => ({
      settings: { ...s.settings, "agent.permission-mode": "acceptEdits" },
    }));
    await openGateway({ enabled: false, permissionMode: "manual" }, { state: "off" });
    await click("[data-test=server-gateway-enabled] [role=switch]");
    expect(ipc.gatewayConfigSet).toHaveBeenCalledWith("h1", { enabled: true });
  });

  it("Pair waits for a bot that is logged in", async () => {
    await openGateway({}, { state: "off", allowlist: [] });
    const pair = at("[data-test=server-gateway-pair]") as HTMLButtonElement;
    expect(pair.disabled).toBe(true);
    act(() => root.render(<></>));
    // idle with nobody paired also reads "off": the host says so itself
    await openGateway({}, { state: "off", allowlist: [], loggedIn: true });
    expect((at("[data-test=server-gateway-pair]") as HTMLButtonElement).disabled).toBe(false);
  });

  it("a login that replaced the bot's device asks to verify it again, until that is done", async () => {
    const sas = { emojis: [], decimals: [1, 2, 3], flowId: "flow-1" };
    await openGateway({}, { ...IDLE, sas, allowlist: ["@a:x"] });
    const login = async (reply: object) => {
      ipc.gatewayLogin.mockResolvedValue({ ok: true, ...reply });
      setInput(at("[data-test=server-gateway-token]") as HTMLInputElement, "SECRET");
      await click("[data-test=server-gateway-login]");
    };
    const line = () => at("[data-test=server-gateway-verify-again]")?.textContent;
    await login({});
    expect(line()).toBeUndefined();
    await login({ verifyAgain: true });
    expect(line()).toContain("Verify the bot again");
    await click("[data-test=server-gateway-verify-accept]");
    expect(line()).toBeUndefined();
    // nobody is paired: nobody verified it before
    act(() => root.render(<></>));
    await openGateway({}, IDLE);
    await login({ verifyAgain: true });
    expect(line()).toBeUndefined();
  });

  it("offers only the agents the host can run", async () => {
    await showHost();
    ipc.hostInfo.mockResolvedValue({ ...INFO, features: ["gateway"], agents: BOTH });
    await click("[data-server-configure=h1]");
    expect(at("[data-test=server-agent-claude]")).not.toBeNull();
    expect(at("[data-test=server-agent-opencode]")).toBeNull();
    await click("[data-test=server-agents-next]");
    expect(at("[data-test=server-login-claude]")).not.toBeNull();
    expect(at("[data-test=server-login-opencode]")).toBeNull();
    expect(ipc.credentialsStatus).not.toHaveBeenCalledWith("h1", "opencode");
  });

  it("a default agent that is not installed stays visible as itself", async () => {
    await openGateway({ defaultAgent: "gone" });
    expect(
      document.querySelector('[data-dropdown-trigger="Default agent"]')!.textContent,
    ).toContain("gone");
  });

  it("says what a start is doing", async () => {
    setLoginsMocks();
    ipc.startAndPair.mockImplementation(() => new Promise(() => {}));
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    const pending = () => at("[data-test=server-starting]")!.textContent;
    expect(pending()).toBe("Starting…");
    const seen: (string | null)[] = [];
    for (const phase of ["pull", "start", "open-vault", "pair"]) {
      act(() => emitStartProgress({ phase, context: "default" }));
      seen.push(pending());
    }
    expect(seen).toEqual(["Downloading image…", "Starting…", "Opening vault…", "Pairing…"]);
    // another server that starts, or is set up elsewhere, says nothing about this one
    act(() => emitStartProgress({ phase: "pull", hostId: "h1" }));
    act(() => emitStartProgress({ phase: "pull", context: "remote" }));
    expect(pending()).toBe("Pairing…");
  });

  it("opens the sign-in page a login printed", async () => {
    await showHost();
    await click("[data-server-configure=h1]");
    await click("[data-test=server-agents-next]");
    await click("[data-test=server-login-forward-claude]");
    act(() =>
      emitLoginOutput({
        loginId: "login-1",
        stream: "stdout",
        text: "Visit \u001b[1mhttps://claude.example/oauth?code=1&x=2\u001b[0m\n",
      }),
    );
    await click("[data-test=server-login-open]");
    expect(openExternal).toHaveBeenCalledWith("https://claude.example/oauth?code=1&x=2");
  });

  it("a stopped host can be started from its row, once", async () => {
    let started: (v: unknown) => void = () => {};
    ipc.startHost.mockImplementation(() => new Promise((resolve) => (started = resolve)));
    await showHost({ status: "offline" });
    expect(at("[data-server-stop=h1]")).toBeNull();
    const start = at("[data-server-start=h1]")!;
    act(() => {
      start.click();
      start.click();
    });
    expect(start.textContent).toBe("Starting…");
    await flush();
    act(() => emitStartProgress({ phase: "open-vault", hostId: "h1" }));
    const phase = start.textContent;
    ipc.testConnection.mockResolvedValue({ status: "connected" });
    await act(async () => started(null));
    await flush();
    expect(ipc.startHost).toHaveBeenCalledTimes(1);
    expect(ipc.startHost).toHaveBeenCalledWith("h1");
    expect(phase).toBe("Opening vault…");
    expect(at("[data-server-stop=h1]")).not.toBeNull();
  });

  it("a slow answer about a host does not replace a newer one", async () => {
    await showHost();
    const answers: ((check: object) => void)[] = [];
    ipc.testConnection.mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
    // closing a dialog reads the servers again
    for (const _ of [1, 2]) {
      await click("[data-server-connect]");
      act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
      await flush();
    }
    expect(answers).toHaveLength(2);
    await act(async () => answers[1]!({ status: "connected" }));
    await act(async () => answers[0]!({ status: "offline" }));
    expect(at("[data-server-status=h1]")!.textContent).toBe("Connected");
    expect(at("[data-server-configure=h1]")).not.toBeNull();
  });

  it("Done shows the gateway as the gateway step left it", async () => {
    await openGateway();
    ipc.hostInfo.mockResolvedValue({ ...INFO, gateway: { state: "connected" } });
    await click("[data-test=server-gateway-next]");
    expect(at("[data-test=server-done-gateway]")!.textContent).toBe(
      gatewaySummary({ state: "connected" }),
    );
  });

  it("connects a server from the line writer serve pair printed", async () => {
    setLoginsMocks();
    ipc.pair.mockResolvedValue(STUDIO);
    render(<ServerSection />);
    await flush();
    await click("[data-server-connect]");
    setInput(at("[data-test=server-connect-address]") as HTMLInputElement, "box.example:8443");
    const line = at("[data-test=server-connect-line]") as HTMLInputElement;
    setInput(line, "host-1 AB:CD");
    await click("[data-test=server-connect]");
    expect(ipc.pair).not.toHaveBeenCalled();
    expect(container.querySelector("[role=alert]")!.textContent).toContain("whole line");
    setInput(line, "  host-1 AB:CD  12345678-ABCDEFGH ");
    await click("[data-test=server-connect]");
    expect(ipc.pair).toHaveBeenCalledWith(
      "Writer server",
      "box.example:8443",
      "AB:CD",
      "host-1",
      "12345678-ABCDEFGH",
    );
    // and goes on with the agents of the new server
    expect(at("[data-test=server-step-agents]")).not.toBeNull();
  });

  describe("a connection that answers after its dialog closed", () => {
    const closeWhilePairing = async (fails?: Error) => {
      let answer: () => void = () => {};
      ipc.pair.mockImplementation(
        () =>
          new Promise((resolve, reject) => {
            answer = () => (fails ? reject(fails) : resolve({ ...STUDIO, id: "h2" }));
          }),
      );
      await showHost();
      await click("[data-server-connect]");
      setInput(at("[data-test=server-connect-address]") as HTMLInputElement, "box.example:8443");
      setInput(at("[data-test=server-connect-line]") as HTMLInputElement, "host-1 AB:CD 1234");
      await click("[data-test=server-connect]");
      act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
      await flush();
      return async () => {
        await act(async () => answer());
        await flush();
      };
    };

    it("opens no dialog, and its server is in the list", async () => {
      const answer = await closeWhilePairing();
      ipc.hostsList.mockResolvedValue([STUDIO, { ...STUDIO, id: "h2" }]);
      await answer();
      expect(at("[data-test=server-setup-step]")).toBeNull();
      expect(at("[data-server-row=h2]")).not.toBeNull();
    });

    it("says on the page that it failed", async () => {
      const answer = await closeWhilePairing(new Error("the code is wrong"));
      await answer();
      expect(at("[data-server-failed-late]")!.textContent).toBe("the code is wrong");
    });

    it("leaves the dialog the user opened meanwhile alone", async () => {
      const answer = await closeWhilePairing();
      await click("[data-server-setup]");
      await answer();
      expect(at("#server-setup-title")!.textContent).toBe("Set up server");
      expect(at("[data-test=server-setup-step]")!.textContent).toBe("Docker target");
    });
  });

  it("a server without a container offers neither Stop nor Delete volumes", async () => {
    await showHost();
    expect(at("[data-server-stop=h1]")).not.toBeNull();
    await click("[data-server-remove-menu=h1]");
    expect(at("[data-server-remove-panel=h1]")!.textContent).toContain("Delete volumes");
    act(() => root.render(<></>));
    await showHost({}, { ...STUDIO, container: null });
    expect(at("[data-server-stop=h1]")).toBeNull();
    await click("[data-server-remove-menu=h1]");
    expect(at("[data-server-remove-panel=h1]")!.textContent).not.toContain("Delete volumes");
  });

  it("the app asks about a removal: a repeat says nothing, and a no changes nothing", async () => {
    let answer: (end: object) => void = () => {};
    const asks = () =>
      ipc.removeHost.mockImplementationOnce(() => new Promise((r) => (answer = r)));
    asks();
    // the app answers a repeat: it is asking already
    ipc.removeHost.mockResolvedValueOnce(null);
    await showHost();
    await click("[data-server-remove-menu=h1]");
    const remove = "[data-server-remove=h1]";
    await click(remove);
    await click(remove);
    expect(ipc.removeHost).toHaveBeenCalledTimes(2);
    expect(at("[data-server-settings] [role=alert]")).toBeNull();
    // nothing is under way while the question is open, and the click shows
    expect(at(remove)!.textContent).toBe("Asking…");
    expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(false);
    await act(async () => answer({ end: "kept" }));
    expect(at(remove)!.textContent).toBe("Remove");
    expect(at("[data-server-row=h1]")).not.toBeNull();
    expect(at("[data-server-settings] [role=alert]")).toBeNull();
    // it can be asked again, and after a yes the row says what runs, then goes
    asks();
    await click(remove);
    ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation: "removing" }]);
    await act(async () => hostsChanged());
    expect(at(remove)!.textContent).toBe("Removing…");
    ipc.hostsList.mockResolvedValue([]);
    await act(async () => answer({ end: "removed" }));
    await flush();
    expect(at("[data-server-row=h1]")).toBeNull();
    expect(confirmAction).not.toHaveBeenCalled();
  });

  it("a removal that was refused says why and offers no Forget", async () => {
    ipc.removeHost.mockRejectedValue(
      "A chat is being moved to this server: try again in a moment.",
    );
    await showHost();
    await click("[data-server-remove-menu=h1]");
    await click("[data-server-remove=h1]");
    expect(at("[data-server-failure=h1]")!.textContent).toBe(
      "A chat is being moved to this server: try again in a moment.",
    );
    expect(at("[data-server-forget=h1]")).toBeNull();
  });

  describe("why an action failed", () => {
    const ATTIC = { ...STUDIO, id: "h2", name: "Attic" };
    const showBoth = async () => {
      await showHost({ status: "offline" });
      act(() => root.render(<></>));
      ipc.hostsList.mockResolvedValue([STUDIO, ATTIC]);
      render(<ServerSection />);
      await flush();
    };
    const said = (id: string) => at(`[data-server-failure=${id}]`)?.textContent;

    it("stays on its row when an operation on another server ends", async () => {
      await showBoth();
      ipc.startHost.mockImplementation(async (id: string) => {
        throw new Error(`${id} did not start`);
      });
      await click("[data-server-start=h1]");
      ipc.hostsList.mockResolvedValue([STUDIO, { ...ATTIC, operation: "stopping" }]);
      await act(async () => hostsChanged());
      ipc.hostsList.mockResolvedValue([STUDIO, ATTIC]);
      await act(async () => hostsChanged());
      await flush();
      expect(said("h1")).toBe("h1 did not start");
      expect(said("h2")).toBeUndefined();
      await click("[data-server-start=h2]");
      expect([said("h1"), said("h2")]).toEqual(["h1 did not start", "h2 did not start"]);
      // another try takes away its own
      ipc.startHost.mockResolvedValue(null);
      await click("[data-server-start=h1]");
      expect([said("h1"), said("h2")]).toEqual([undefined, "h2 did not start"]);
    });

    it("stays when the end of its own operation is told after it", async () => {
      await showBoth();
      let fail: (e: Error) => void = () => {};
      ipc.startHost.mockImplementation(() => new Promise((_, reject) => (fail = reject)));
      await click("[data-server-start=h1]");
      ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation: "starting" }, ATTIC]);
      await act(async () => hostsChanged());
      await act(async () => fail(new Error("it did not start")));
      ipc.hostsList.mockResolvedValue([STUDIO, ATTIC]);
      await act(async () => hostsChanged());
      await flush();
      expect(said("h1")).toBe("it did not start");
    });

    it("a removal that failed keeps Forget for each server, and is looked at again", async () => {
      await showBoth();
      ipc.removeHost.mockResolvedValue({
        end: "failed",
        error: "volume is in use",
        containerGone: true,
      });
      for (const id of ["h1", "h2"]) {
        await click(`[data-server-remove-menu=${id}]`);
        ipc.testConnection.mockClear();
        await click(`[data-server-remove=${id}]`);
        expect(ipc.testConnection).toHaveBeenCalledWith(id);
      }
      expect(at("[data-server-forget=h1]")).not.toBeNull();
      expect(at("[data-server-forget=h2]")).not.toBeNull();
      // a refusal of the next try does not take it away: the first did half
      ipc.removeHost.mockRejectedValue("try again");
      await click("[data-server-remove=h1]");
      expect(said("h1")).toContain("try again");
      expect(at("[data-server-forget=h1]")).not.toBeNull();
    });

    it("the server is looked at again after any failed action", async () => {
      await showBoth();
      ipc.startHost.mockRejectedValue(new Error("it did not start"));
      ipc.testConnection.mockClear();
      await click("[data-server-start=h1]");
      expect(ipc.testConnection).toHaveBeenCalledWith("h1");
    });
  });

  it("an operation that ends before the page listens is not left on its row", async () => {
    let listens: () => void = () => {};
    ipc.listenHostsChanged.mockImplementation(
      () => new Promise((resolve) => (listens = () => resolve(() => {}))),
    );
    await showHost({}, { ...STUDIO, operation: "removing" });
    ipc.hostsList.mockResolvedValue([STUDIO]);
    await act(async () => listens());
    await flush();
    expect(at("[data-server-remove-menu=h1]")!.textContent).toBe("Remove");
    expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(false);
  });

  it("a server paired by hand in another window is asked how it is, once", async () => {
    await showHost();
    ipc.testConnection.mockClear();
    // it takes its time to answer
    ipc.testConnection.mockImplementation(() => new Promise(() => {}));
    ipc.hostsList.mockResolvedValue([STUDIO, { ...STUDIO, id: "h2", name: "Attic" }]);
    await act(async () => hostsChanged());
    await flush();
    expect(ipc.testConnection).toHaveBeenCalledWith("h2");
    ipc.testConnection.mockClear();
    await act(async () => hostsChanged());
    await flush();
    expect(ipc.testConnection).not.toHaveBeenCalled();
  });

  it("the servers are shown when their changes cannot be followed", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    ipc.listenHostsChanged.mockRejectedValue(new Error("no events"));
    await showHost();
    expect(at("[data-server-row=h1]")).not.toBeNull();
  });

  it("a read that fails says so, keeps the rows and leaves nothing pending", async () => {
    await showHost();
    ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation: "removing" }]);
    await act(async () => hostsChanged());
    expect(at("[data-server-remove-menu=h1]")!.textContent).toBe("Removing…");
    ipc.hostsList.mockRejectedValueOnce(new Error("servers.json cannot be read"));
    await act(async () => hostsChanged());
    await flush();
    expect(at("[data-server-load-error]")!.textContent).toBe("servers.json cannot be read");
    expect(at("[data-server-remove-menu=h1]")!.textContent).toBe("Remove");
    expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(false);
    // the next one that works takes the error away and looks at the server
    ipc.hostsList.mockResolvedValue([STUDIO]);
    ipc.testConnection.mockClear();
    await act(async () => hostsChanged());
    await flush();
    expect(at("[data-server-load-error]")).toBeNull();
    expect(ipc.testConnection).toHaveBeenCalledTimes(1);
  });

  it("servers that could not be read are not called none", async () => {
    ipc.hostsList.mockRejectedValue(new Error("servers.json cannot be read"));
    render(<ServerSection />);
    await flush();
    expect(at("[data-server-settings] > [role=alert]")!.textContent).toBe(
      "servers.json cannot be read",
    );
    expect(container.textContent).not.toContain("No server configured.");
    expect(container.textContent).not.toContain("Loading…");
  });

  it("a setup that fails after its dialog was closed says why, with its logs", async () => {
    setLoginsMocks();
    let fail: (e: unknown) => void = () => {};
    ipc.startAndPair.mockImplementation(() => new Promise((_, reject) => (fail = reject)));
    ipc.containerLogs.mockResolvedValue("port is already allocated");
    render(<ServerSection />);
    await flush();
    await click("[data-server-setup]");
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    await flush();
    expect(at("[data-test=server-setup-step]")).toBeNull();
    await act(async () => fail(new Error("the server did not start")));
    await flush();
    const said = "[data-server-failed-late]";
    expect(at(`${said} [role=alert] span`)!.textContent).toBe("the server did not start");
    await click(`${said} [data-test=server-show-logs]`);
    expect(at(`${said} [data-test=server-container-logs]`)!.textContent).toBe(
      "port is already allocated",
    );
    expect(ipc.containerLogs).toHaveBeenCalledWith("writer-server", "default", 80);
    await click("[data-server-setup]");
    expect(at(said)).toBeNull();
  });

  it("each setup is stopped by itself, and says why its Stop failed", async () => {
    ipc.setups.mockResolvedValue(["desk", "remote"]);
    ipc.stopSetup.mockImplementation((context: string) =>
      context === "desk" ? new Promise(() => {}) : Promise.reject(new Error("no answer")),
    );
    render(<ServerSection />);
    await flush();
    const row = (context: string) => at(`[data-server-setting-up=${context}]`)!;
    await click("[data-server-setting-up=desk] button");
    await click("[data-server-setting-up=remote] button");
    expect(ipc.stopSetup.mock.calls).toEqual([["desk"], ["remote"]]);
    expect(row("desk").textContent).toContain("Stopping…");
    expect(row("remote").querySelector("[role=alert]")!.textContent).toBe("no answer");
  });

  it("a setup whose dialog is closed is shown, can be stopped, and its server is listed", async () => {
    ipc.setups.mockResolvedValue(["remote"]);
    render(<ServerSection />);
    await flush();
    const row = "[data-server-setting-up=remote]";
    expect(at(row)!.textContent).toBe("Setting up a server in remote…Stop");
    await click(`${row} button`);
    expect(ipc.stopSetup.mock.calls).toEqual([["remote"]]);
    // it ended by itself: the new server is read and checked
    ipc.setups.mockResolvedValue([]);
    ipc.hostsList.mockResolvedValue([STUDIO]);
    ipc.testConnection.mockResolvedValue({ status: "connected" });
    await act(async () => hostsChanged());
    await flush();
    expect(at(row)).toBeNull();
    expect(at("[data-server-status=h1]")!.textContent).toBe("Connected");
  });

  it("the row says what the agents' Python can do on the server, and why not more", async () => {
    const less = "offline only: Docker hides /proc";
    for (const [python, text] of [
      ["online and offline", "Python: online and offline"],
      [less, `Python: ${less}`],
      [undefined, undefined], // a server of before
    ]) {
      await showHost({ python });
      expect(at("[data-server-python=h1]")?.textContent).toBe(text);
      act(() => root.render(<></>));
    }
  });

  it("the row says how the server keeps its agents from its secrets", async () => {
    const reachable = "confined (Landlock, secret store reachable: kernel older than 6.12)";
    const keyAgent = "confined (Landlock, the secret store's key agent is reachable)";
    for (const [confinement, text] of [
      ["confined (bubblewrap)", "Agents: confined (bubblewrap)"],
      [reachable, `Agents: ${reachable}`],
      [keyAgent, `Agents: ${keyAgent}`],
      ["not confined", "Agents: not confined"],
      [undefined, undefined], // a server of before
    ]) {
      await showHost({ confinement });
      expect(at("[data-server-confinement=h1]")?.textContent).toBe(text);
      act(() => root.render(<></>));
    }
  });

  it("the row and Done say what keeps a server from working, the gravest first", async () => {
    const failed = { state: "failed", lastError: "the store is locked" };
    const cases: [Record<string, unknown>, string | undefined, string][] = [
      [{}, undefined, ""],
      [{ gateway: failed }, "Gateway: the store is locked", "danger"],
      [{ gateway: { state: "connecting", lastError: "no route" } }, "Gateway: no route", "warning"],
      [
        { gateway: failed, crashDisabled: ["gateway"] },
        `${FEATURE_MANIFESTS.find((m) => m.id === "gateway")!.name} is off after a crash`,
        "warning",
      ],
      [{ crashDisabled: ["gateway"], safeMode: true }, "Safe mode: restart the server", "danger"],
    ];
    for (const [facts, text, tone] of cases) {
      await openGateway();
      act(() => root.render(<></>));
      await showHost(facts);
      const row = at("[data-server-trouble=h1]");
      expect(row?.textContent).toBe(text);
      if (text) expect(row!.className).toContain(`--${tone}`);
      // Show logs is there to find out more
      expect(at("[data-server-logs=h1]")).not.toBeNull();
      ipc.hostInfo.mockResolvedValue({ ...INFO, ...facts });
      await click("[data-server-matrix=h1]");
      await click("[data-test=server-gateway-next]");
      expect(at("[data-test=server-done-trouble]")?.textContent).toBe(text);
      act(() => root.render(<></>));
    }
  });

  it("a server whose address changed since it was paired says what it was and what it is", async () => {
    for (const status of ["connected", "offline"]) {
      await showHost({ status }, { ...STUDIO, addressWas: "old.example:8443" });
      expect(at("[data-server-address-changed=h1]")!.textContent).toBe(
        `Address changed: old.example:8443 → ${STUDIO.address}`,
      );
      act(() => root.render(<></>));
      for (const addressWas of [undefined, null]) {
        await showHost({ status }, { ...STUDIO, addressWas });
        expect(at("[data-server-address-changed=h1]")).toBeNull();
        act(() => root.render(<></>));
      }
    }
  });

  it("Stop on the row of a server that starts ends the start, once, and waits for nothing else", async () => {
    await showHost({ status: "offline" });
    expect(at("[data-server-stop=h1]")).toBeNull();
    let started: (v: unknown) => void = () => {};
    let stopped: (v: unknown) => void = () => {};
    ipc.startHost.mockImplementation(() => new Promise((r) => (started = r)));
    ipc.stopHost.mockImplementation(() => new Promise((r) => (stopped = r)));
    await click("[data-server-start=h1]");
    const stop = at("[data-server-stop=h1]") as HTMLButtonElement;
    expect(stop.disabled).toBe(false);
    act(() => {
      stop.click();
      stop.click();
    });
    await flush();
    expect(ipc.stopHost.mock.calls).toEqual([["h1"]]);
    expect(at("[data-server-stop=h1]")!.textContent).toBe("Stopping…");
    // the start ended first: the row is still the Stop's
    await act(async () => started(null));
    await flush();
    expect(at("[data-server-stop=h1]")!.textContent).toBe("Stopping…");
    expect(at("[data-server-start=h1]")).toBeNull();
    await act(async () => stopped(null));
    await flush();
    expect((at("[data-server-start=h1]") as HTMLButtonElement).disabled).toBe(false);
    expect(at("[data-server-stop=h1]")).toBeNull();
    expect(at("[data-server-settings] > [role=alert]")).toBeNull();
  });

  it("a server the app is starting shows Stop on a page opened meanwhile, in every phase", async () => {
    const operation = (o: string | null) =>
      ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation: o }]);
    await showHost({ status: "offline" });
    ipc.startHost.mockImplementation(() => new Promise(() => {}));
    await click("[data-server-start=h1]");
    act(() => root.render(<></>));
    // how it is has not answered yet either
    for (const check of [new Promise(() => {}), Promise.resolve({ status: "offline" })]) {
      operation("starting");
      ipc.testConnection.mockReturnValue(check);
      render(<ServerSection />);
      await flush();
      const start = at("[data-server-start=h1]") as HTMLButtonElement;
      expect([start.textContent, start.disabled]).toEqual(["Starting…", true]);
      expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(false);
      act(() => root.render(<></>));
    }
    render(<ServerSection />);
    await flush();
    ipc.stopHost.mockResolvedValue(null);
    operation(null);
    await click("[data-server-stop=h1]");
    expect(ipc.stopHost.mock.calls).toEqual([["h1"]]);
    expect(at("[data-server-start=h1]")!.textContent).toBe("Start");
  });

  it("an operation asked for elsewhere shows on the row while it runs, and the server is looked at when it ends", async () => {
    await showHost();
    for (const [operation, selector, text] of [
      ["stopping", "[data-server-stop=h1]", "Stopping…"],
      ["removing", "[data-server-remove-menu=h1]", "Removing…"],
    ] as const) {
      ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation }]);
      ipc.testConnection.mockClear();
      await act(async () => hostsChanged());
      const button = at(selector) as HTMLButtonElement;
      expect([button.textContent, button.disabled]).toEqual([text, true]);
      expect(ipc.testConnection).not.toHaveBeenCalled();
      ipc.hostsList.mockResolvedValue([{ ...STUDIO, operation: null }]);
      await act(async () => hostsChanged());
      await flush();
      expect(ipc.testConnection).toHaveBeenCalledTimes(1);
      expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(false);
    }
  });

  it("a start of one server holds no other server, and Cancel in Remove always works", async () => {
    await showHost({ status: "offline" });
    act(() => root.render(<></>));
    ipc.hostsList.mockResolvedValue([STUDIO, { ...STUDIO, id: "h2", name: "Attic" }]);
    ipc.testConnection.mockImplementation(async (id: string) => ({
      status: id === "h1" ? "offline" : "connected",
    }));
    render(<ServerSection />);
    await flush();
    ipc.startHost.mockImplementation(() => new Promise(() => {}));
    ipc.stopHost.mockResolvedValue(null);
    await click("[data-server-remove-menu=h1]");
    await click("[data-server-start=h1]");
    const cancel = [...at("[data-server-remove-panel=h1]")!.querySelectorAll("button")].at(-1)!;
    act(() => cancel.click());
    expect(at("[data-server-remove-panel=h1]")).toBeNull();
    await click("[data-server-stop=h2]");
    expect(ipc.stopHost.mock.calls).toEqual([["h2"]]);
    // and the start goes on as it was
    expect(at("[data-server-start=h1]")!.textContent).toBe("Starting…");
  });

  it("a Stop in setup that failed says why while the start goes on", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [{ name: "desk", current: true, endpoint: "unix:///x", local: true }],
    });
    let started: (v: unknown) => void = () => {};
    ipc.startAndPair.mockImplementation(() => new Promise((r) => (started = r)));
    ipc.stopSetup.mockRejectedValueOnce(new Error("Docker did not answer in time"));
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    await click("[data-test=server-start-stop]");
    expect(at("[role=alert]")!.textContent).toBe("Docker did not answer in time");
    expect(at("[data-test=server-starting]")).not.toBeNull();
    // another try takes it away, and so does the end of the start
    let stopped: (v: unknown) => void = () => {};
    ipc.stopSetup.mockImplementation(() => new Promise((r) => (stopped = r)));
    await click("[data-test=server-start-stop]");
    expect(at("[role=alert]")).toBeNull();
    await act(async () => (stopped(null), started(null)));
    await flush();
    expect(at("[role=alert]")).toBeNull();
    expect(at("[data-test=server-start-stopped]")).not.toBeNull();
  });

  it("Stop in setup ends the start, says so without an error, and another start can follow", async () => {
    ipc.dockerInfo.mockResolvedValue({
      found: true,
      contexts: [{ name: "desk", current: true, endpoint: "unix:///x", local: true }],
    });
    let started: (v: unknown) => void = () => {};
    ipc.startAndPair.mockImplementation(() => new Promise((r) => (started = r)));
    ipc.stopSetup.mockResolvedValue(null);
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await click("[data-test=server-next]");
    expect(at("[data-test=server-start-stop]")).toBeNull();
    await click("[data-test=server-start]");
    await click("[data-test=server-start-stop]");
    expect(ipc.stopSetup.mock.calls).toEqual([["desk"]]);
    await act(async () => started(null));
    await flush();
    expect(at("[data-test=server-start-stopped]")!.textContent).toBe("Stopped by you.");
    expect(at("[role=alert]")).toBeNull();
    expect(at("[data-test=server-step-start]")).not.toBeNull();
    await click("[data-test=server-start]");
    expect(ipc.startAndPair).toHaveBeenCalledTimes(2);
    expect(at("[data-test=server-start-stopped]")).toBeNull();
  });

  it("with the feature off Settings shows no server, sign-out, token field, secrets or trouble", async () => {
    // the pages of the features that are on, as Settings mounts them
    const Pages = () =>
      useFeatureSections()
        .filter((s) => s.featureId === "server" || s.id === "server")
        .map((s) => <FeatureSectionContent key={s.id} section={s} />);
    const before = useSettingsStore.getState().settings;
    const shown = async (enabled: boolean) => {
      const settings = { ...before, "features.server.enabled": enabled };
      act(() => useSettingsStore.setState({ settings }));
      syncBuiltinFeatures(host, [{ manifest, definition: server }], settings);
      setLoginsMocks();
      ipc.hostsList.mockResolvedValue([{ ...STUDIO, addressWas: "old.example:8443" }]);
      ipc.testConnection.mockResolvedValue({ status: "connected", safeMode: true });
      render(<Pages />);
      await act(() => vi.dynamicImportSettled());
      await flush();
      return container.querySelectorAll(
        "[data-server-settings], [data-server-secrets], [data-server-configure], [data-server-trouble], [data-server-address-changed]",
      ).length;
    };
    try {
      expect(await shown(true)).toBe(5);
      ipc.hostsList.mockClear();
      expect(await shown(false)).toBe(0);
      expect(container.textContent).toBe("");
      expect(ipc.hostsList).not.toHaveBeenCalled();
    } finally {
      act(() => useSettingsStore.setState({ settings: before }));
      await host.unregister("server");
    }
  });

  describe("the login of a server's agent", () => {
    const openLogins = async (configured: boolean) => {
      await showHost();
      ipc.hostInfo.mockResolvedValue({ ...INFO, features: ["opencode"], agents: BOTH });
      ipc.credentialsStatus.mockResolvedValue(configured);
      await click("[data-server-configure=h1]");
      await click("[data-test=server-agents-next]");
    };
    const OUT = "[data-test=server-login-sign-out-opencode]";

    it("is taken back by Sign out, asked once, and what is left to do is said in the row", async () => {
      await openLogins(true);
      ipc.credentialsStatus.mockResolvedValue(false);
      ipc.credentialsDelete.mockResolvedValue({ note: "Run `opencode auth logout` there." });
      await click(OUT);
      expect(confirmAction.mock.calls).toEqual([
        ["Sign OpenCode out of Studio?", "Sign out", "sign-out-server:h1:opencode"],
      ]);
      expect(ipc.credentialsDelete.mock.calls).toEqual([["h1", "opencode"]]);
      const row = at("[data-test=server-login-opencode]")!;
      expect(row.textContent).toContain("Not configured");
      expect(row.textContent).toContain("Run `opencode auth logout` there.");
      expect(at(OUT)).toBeNull();
      // the note is for this once
      await click("[data-test=server-login-forward-opencode]");
      expect(at("[data-test=server-login-note]")).toBeNull();
    });

    it("stays without a yes, and a second click while it goes does nothing", async () => {
      await openLogins(true);
      confirmAction.mockResolvedValueOnce(null);
      await click(OUT);
      expect(ipc.credentialsDelete).not.toHaveBeenCalled();
      let answer: (v: unknown) => void = () => {};
      ipc.credentialsDelete.mockImplementation(() => new Promise((r) => (answer = r)));
      const button = at(OUT)!;
      act(() => {
        button.click();
        button.click();
      });
      await flush();
      expect(button.textContent).toBe("Signing out…");
      expect(ipc.credentialsDelete).toHaveBeenCalledTimes(1);
      await act(async () => answer({}));
      await flush();
      expect(ipc.credentialsDelete).toHaveBeenCalledTimes(1);
      expect(at("[data-test=server-login-note]")).toBeNull();
    });

    it("a sign-out that failed says why and leaves the login shown", async () => {
      await openLogins(true);
      ipc.credentialsDelete.mockRejectedValue(new Error("the server is away"));
      await click(OUT);
      expect(at("[data-test=server-step-logins]")!.textContent).toContain("the server is away");
      expect(at(OUT)!.textContent).toBe("Sign out");
    });

    it("a pasted Claude token is sent once and leaves the page, also when it is refused", async () => {
      const field = () => at("[data-test=server-login-token]") as HTMLInputElement | null;
      await openLogins(false);
      for (const refused of [true, false]) {
        ipc.credentialsPut.mockClear();
        if (refused) ipc.credentialsPut.mockRejectedValueOnce(new Error("not a token"));
        else ipc.credentialsPut.mockResolvedValueOnce(null);
        setInput(field()!, " SECRET-TOKEN ");
        ipc.credentialsStatus.mockResolvedValue(!refused);
        await click("[data-test=server-login-token-save]");
        expect(ipc.credentialsPut.mock.calls).toEqual([
          ["h1", "claude", "oauth-token", "SECRET-TOKEN"],
        ]);
        expect(field()?.value ?? "").toBe("");
        expect(container.innerHTML).not.toContain("SECRET-TOKEN");
        expect(container.textContent!.includes("not a token")).toBe(refused);
      }
      // signed in: nothing to paste
      expect(field()).toBeNull();
    });

    it("a token entered while another login is under way stays in the field", async () => {
      const field = () => at("[data-test=server-login-token]") as HTMLInputElement;
      await openLogins(false);
      let sent: () => void = () => {};
      ipc.forwardLogin.mockImplementation(() => new Promise<void>((r) => (sent = r)));
      await click("[data-test=server-login-forward-opencode]");
      setInput(field(), "SECRET-TOKEN");
      const enter = () =>
        act(async () => {
          field().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
        });
      await enter();
      expect(ipc.credentialsPut).not.toHaveBeenCalled();
      expect(field().value).toBe("SECRET-TOKEN");
      await act(async () => sent());
      await flush();
      await enter();
      expect(ipc.credentialsPut).toHaveBeenCalledTimes(1);
      expect(field().value).toBe("");
    });

    it("a typed token is gone once its field is: another step, a login that starts", async () => {
      const field = () => at("[data-test=server-login-token]") as HTMLInputElement | null;
      await openLogins(false);
      setInput(field()!, "SECRET-TOKEN");
      const back = [...at("[data-test=server-step-logins]")!.querySelectorAll("button")].find(
        (b) => b.textContent === "Back",
      )!;
      await act(async () => back.click());
      await click("[data-test=server-agents-next]");
      expect(field()!.value).toBe("");
      setInput(field()!, "SECRET-TOKEN");
      await click("[data-test=server-login-forward-claude]");
      expect(field()).toBeNull();
      await click("[data-test=server-login-stop]");
      expect(field()!.value).toBe("");
    });

    it("a yes to Sign out that another login overtook is not applied, and says so", async () => {
      await openLogins(true);
      let answer: (yes: boolean) => void = () => {};
      confirmAction.mockImplementationOnce(() => new Promise((r) => (answer = r)));
      ipc.forwardLogin.mockImplementation(() => new Promise(() => {}));
      await click(OUT);
      await click("[data-test=server-login-forward-opencode]");
      await act(async () => answer(true));
      expect(ipc.credentialsDelete).not.toHaveBeenCalled();
      expect(at("[data-test=server-step-logins] [role=alert]")!.textContent).toBe(
        "Another action is running. Try again when it ends.",
      );
    });
  });

  it("opens the MCP servers of a server from its row, for the agents it runs", async () => {
    await showHost();
    ipc.hostInfo.mockResolvedValue({
      agents: [],
      features: ["opencode"],
      vault: "v",
      version: "1",
    });
    await click("[data-server-mcp=h1]");
    expect(at("[data-test=server-setup-step]")!.textContent).toBe("MCP servers");
    expect(ipc.mcpRead.mock.calls).toEqual([
      ["h1", "claude"],
      ["h1", "opencode"],
    ]);
    expect(at("[data-test=server-mcp-claude]")!.textContent).toContain("No MCP servers.");
  });

  it("opens them when the pane asks for a server's sign-in, over no dialog that is open", async () => {
    ipc.hostInfo.mockResolvedValue({ agents: [], features: [], vault: "v", version: "1" });
    // asked for before the page is there
    askForMcp("h1");
    await showHost();
    expect(at("[data-test=server-setup-step]")!.textContent).toBe("MCP servers");
    expect(ipc.mcpRead.mock.calls).toEqual([["h1", "claude"]]);
    expect(useAskedMcp.getState().hostId).toBeNull();
    await act(async () => askForMcp("h1"));
    expect(ipc.mcpRead).toHaveBeenCalledTimes(1);
    await act(async () => askForMcp("another"));
    expect(useAskedMcp.getState().hostId).toBeNull();
  });

  it("says in the MCP servers of a server that it did not answer, and asks again", async () => {
    await showHost();
    ipc.hostInfo.mockRejectedValue("The server did not answer.");
    await click("[data-server-mcp=h1]");
    const said = at("[data-test=server-mcp-info-error]")!;
    expect(said.textContent).toContain("The server did not answer.");
    expect(at("[data-test=server-mcp-opencode]")).toBeNull();
    ipc.hostInfo.mockResolvedValue({
      agents: [],
      features: ["opencode"],
      vault: "v",
      version: "1",
    });
    await click("[data-test=server-mcp-info-error] button");
    expect(at("[data-test=server-mcp-info-error]")).toBeNull();
    expect(at("[data-test=server-mcp-opencode]")).not.toBeNull();
  });

  describe("Secrets of a server", () => {
    const openSecrets = async (list: object[]) => {
      ipc.secretsList.mockResolvedValue(list);
      await showHost();
      await click("[data-server-secrets=h1]");
    };
    const row = (name: string) => at(`[data-server-secret=${name}]`)!;
    const press = (label: string) => click(`[aria-label="${label}"]`);

    it("lists the names with their state, and closes again", async () => {
      await openSecrets([
        { name: "ASKED", set: false, waiting: true },
        { name: "JIRA_TOKEN", set: true, waiting: false },
      ]);
      expect(ipc.secretsList).toHaveBeenCalledWith("h1");
      // no chat on a server asks for a secret: nothing there runs the tool that would
      expect(row("ASKED").textContent).toBe("ASKEDNot setSet…");
      expect(row("JIRA_TOKEN").textContent).toBe("JIRA_TOKENSetReplace…Remove");
      await click("[data-server-secrets=h1]");
      expect(at("[data-server-secrets-panel=h1]")).toBeNull();
    });

    it("a value is typed in the entry window: this page only opens it, once, for a listed name", async () => {
      let opened: () => void = () => {};
      ipc.secretEnter.mockImplementation(() => new Promise<void>((r) => (opened = r)));
      await openSecrets([{ name: "ASKED", set: false, waiting: true }]);
      const button = at('[aria-label="Set ASKED"]')!;
      act(() => button.click());
      expect(button.textContent).toBe("Opening…");
      act(() => button.click());
      await act(async () => opened());
      expect(button.textContent).toBe("Set…");
      expect(ipc.secretEnter.mock.calls).toEqual([["h1", "ASKED"]]);
      // no value here, and no new name until it is decided who gets it
      expect(at("[data-server-secrets-panel=h1] input")).toBeNull();
      // the window stored it
      ipc.secretsList.mockResolvedValue([{ name: "ASKED", set: true, waiting: false }]);
      await act(async () => entryDone());
      expect(row("ASKED").textContent).toBe("ASKEDSetReplace…Remove");
    });

    it("says why the entry window did not open", async () => {
      ipc.secretEnter.mockRejectedValue(new Error("the server is away"));
      await openSecrets([{ name: "ASKED", set: false, waiting: true }]);
      await press("Set ASKED");
      expect(at("[data-server-secrets-error]")!.textContent).toBe("the server is away");
      expect(at('[aria-label="Set ASKED"]')!.textContent).toBe("Set…");
    });

    it("opens the window that sends secrets or imports a file there, one at a time", async () => {
      for (const [id, label, opens] of [
        ["send", "Send secrets…", ipc.secretsSendOpen],
        ["import", "Import file…", ipc.secretsImportOpen],
      ] as const) {
        let opened: () => void = () => {};
        opens.mockImplementationOnce(() => new Promise<void>((r) => (opened = r)));
        await openSecrets([]);
        const button = at(`[data-server-secrets-open=${id}]`) as HTMLButtonElement;
        expect(button.textContent).toBe(label);
        act(() => button.click());
        expect(button.textContent).toBe("Opening…");
        const all = [
          ...container.querySelectorAll<HTMLButtonElement>("[data-server-secrets-open]"),
        ];
        expect(all.map((b) => b.disabled)).toEqual([true, true]);
        act(() => all.forEach((b) => b.click()));
        await act(async () => opened());
        expect(opens.mock.calls).toEqual([["h1"]]);
        expect(button.textContent).toBe(label);
        // the window stored it
        ipc.secretsList.mockResolvedValue([{ name: "SENT", set: true, waiting: false }]);
        await act(async () => entryDone());
        expect(row("SENT").textContent).toBe("SENTSetReplace…Remove");
        opens.mockRejectedValueOnce("EINVAL: the server is away");
        await click(`[data-server-secrets-open=${id}]`);
        expect(at("[data-server-secrets-error]")!.textContent).toBe("the server is away");
        act(() => root.render(<></>));
      }
    });

    it("says an error in words, also of a login that was sent", async () => {
      ipc.secretEnter.mockRejectedValue(new Error("EINVAL: not a name"));
      await openSecrets([{ name: "ASKED", set: false, waiting: false }]);
      await press("Set ASKED");
      expect(at("[data-server-secrets-error]")!.textContent).toBe("not a name");
      act(() => root.render(<></>));
      await showHost();
      ipc.hostInfo.mockResolvedValue({ ...INFO, features: ["opencode"], agents: BOTH });
      ipc.credentialsStatus.mockResolvedValue(false);
      await click("[data-server-configure=h1]");
      await click("[data-test=server-agents-next]");
      ipc.credentialsPut.mockRejectedValueOnce("ETIMEDOUT: the host did not answer in time");
      setInput(at("[data-test=server-login-token]") as HTMLInputElement, "SECRET-TOKEN");
      await click("[data-test=server-login-token-save]");
      expect(at("[data-test=server-step-logins] [role=alert]")!.textContent).toBe(
        "It may have been saved: check the server.",
      );
      // and of the token a login made here
      await click("[data-test=server-login-forward-claude]");
      await act(async () =>
        emitLoginFinished({
          loginId: "login-1",
          backend: "claude",
          ok: false,
          error: "ETIMEDOUT: the host did not answer in time",
        }),
      );
      expect(at("[data-test=server-step-logins] [role=alert]")!.textContent).toBe(
        "It may have been saved: check the server.",
      );
    });

    it("Remove asks once and says when it failed", async () => {
      await openSecrets([{ name: "JIRA_TOKEN", set: true, waiting: false }]);
      confirmAction.mockResolvedValueOnce(false);
      await press("Remove JIRA_TOKEN");
      expect(ipc.secretsDelete).not.toHaveBeenCalled();
      ipc.secretsDelete.mockRejectedValueOnce(new Error("the server is away"));
      await press("Remove JIRA_TOKEN");
      expect(confirmAction).toHaveBeenLastCalledWith(
        'Remove the secret "JIRA_TOKEN" from Studio?',
        "Remove secret",
        "remove-server-secret:h1:JIRA_TOKEN",
      );
      expect(at("[data-server-secrets-error]")!.textContent).toBe("the server is away");
      ipc.secretsDelete.mockResolvedValue(null);
      ipc.secretsList.mockResolvedValue([]);
      await press("Remove JIRA_TOKEN");
      expect(ipc.secretsDelete).toHaveBeenLastCalledWith("h1", "JIRA_TOKEN");
      expect(at("[data-server-secrets-panel=h1]")!.textContent).toContain("No secrets yet.");
    });

    it("is not offered for a server that is away", async () => {
      await showHost({ status: "offline" });
      expect(at("[data-server-secrets=h1]")).toBeNull();
    });
  });

  describe("gateway settings that overlap", () => {
    /** The next save waits for the returned answer. */
    const holdSave = () => {
      const real = ipc.gatewayConfigSet.getMockImplementation()!;
      let answer: (fail?: Error) => void = () => {};
      ipc.gatewayConfigSet.mockImplementationOnce(
        (...args: unknown[]) =>
          new Promise((resolve, reject) => {
            answer = (fail) => (fail ? reject(fail) : resolve(real(...args)));
          }),
      );
      return async (fail?: Error) => {
        await act(async () => answer(fail));
        await flush();
      };
    };
    const sent = () => ipc.gatewayConfigSet.mock.calls.map((c) => c[1]);
    const APPROVALS = "[data-test=server-gateway-command-approvals] [role=switch]";
    const DEFAULTS = "[data-test=server-gateway-save-defaults]";
    const NO_DEFAULTS = { defaultProject: "", defaultAgent: "" };

    it("a setting changed while a switch saves is saved after it", async () => {
      await openGateway();
      const answer = holdSave();
      await click(APPROVALS);
      await click(APPROVALS);
      await click(DEFAULTS);
      expect(sent()).toEqual([{ commandApprovals: true }]);
      await answer();
      expect(sent()).toEqual([{ commandApprovals: true }, NO_DEFAULTS]);
      expect(at(APPROVALS)!.getAttribute("aria-checked")).toBe("true");
    });

    it("a save that failed still says so after the next one worked", async () => {
      await openGateway();
      const answer = holdSave();
      await click(APPROVALS);
      await click(DEFAULTS);
      await answer(new Error("the server is busy"));
      expect(sent()).toHaveLength(2);
      expect(at("[data-test=server-gateway-error]")!.textContent).toContain("the server is busy");
    });

    it("closing and opening the step again waits for what the closed one still sends", async () => {
      await openGateway({ allowlist: ["@a:x"] }, { ...IDLE, allowlist: ["@a:x"] });
      const answer = holdSave();
      const reads = () => ipc.gatewayConfigGet.mock.calls.length;
      await click(APPROVALS);
      await click('[aria-label="Remove @a:x"]');
      act(() => root.render(<></>));
      const before = reads();
      render(<ServerSection />);
      await flush();
      await click("[data-server-matrix=h1]");
      expect(reads()).toBe(before);
      await answer();
      await flush();
      expect(sent()).toEqual([{ commandApprovals: true }, { allowlist: [] }]);
      expect(at(APPROVALS)!.getAttribute("aria-checked")).toBe("true");
      // the account is gone from the settings this step works on
      await click(APPROVALS);
      expect((await ipc.gatewayConfigGet("h1")).allowlist).toEqual([]);
    });

    it("an older status answer never replaces a newer one", async () => {
      await openGateway();
      act(() => root.render(<></>));
      const answers: ((v: unknown) => void)[] = [];
      ipc.gatewayStatus.mockImplementation(() => new Promise((r) => answers.push(r)));
      render(<ServerSection />);
      await flush();
      await click("[data-server-matrix=h1]");
      // the step's own read is still out when a saved setting reads again
      await click(APPROVALS);
      expect(answers).toHaveLength(2);
      await act(async () => answers[1]!({ ...IDLE, state: "failed" }));
      await act(async () => answers[0]!({ ...IDLE, state: "connecting" }));
      expect(at("[data-test=server-gateway-state]")!.textContent).toBe("Gateway: failed");
    });

    it("removing an account keeps the ones paired since", async () => {
      const both = ["@a:x", "@b:x"];
      await openGateway({ allowlist: both }, { ...IDLE, allowlist: both });
      ipc.gatewayConfigGet.mockResolvedValue({ ...CONFIG, allowlist: ["@a:x", "@c:x"] });
      await click('[aria-label="Remove @a:x"]');
      expect(sent()).toEqual([{ allowlist: ["@c:x"] }]);
    });
  });

  const typeLogin = (user: string) => {
    setInput(at("[data-test=server-gateway-homeserver]") as HTMLInputElement, "https://m.example");
    setInput(at("[data-test=server-gateway-user]") as HTMLInputElement, user);
    setInput(at("[data-test=server-gateway-token]") as HTMLInputElement, "SECRET");
  };
  const disabled = (selector: string) => (at(selector) as HTMLButtonElement).disabled;

  it("after a login with another bot the pairing line names that bot", async () => {
    await openGateway({ botUser: "@old:x" });
    ipc.gatewayLogin.mockImplementation(async (_id: string, homeserver: string, user: string) => {
      ipc.gatewayConfigGet.mockResolvedValue({ ...CONFIG, homeserver, botUser: user });
      return { ok: true };
    });
    typeLogin("@new:x");
    await click("[data-test=server-gateway-login]");
    await click("[data-test=server-gateway-pair]");
    expect(at("[data-test=server-gateway-pairing]")!.textContent).toContain("to @new:x");
  });

  it("copies the whole pairing command and shows it for a moment, a new code included", async () => {
    vi.useFakeTimers();
    try {
      await openGateway();
      const selector =
        "[data-test=server-gateway-pairing] button[aria-label='Copy pairing command']";
      const shown = () => at("[data-test=server-gateway-pairing-code]")!.textContent;
      const copied = () => at(selector)!.classList.contains("is-copied");
      expect(at(selector)).toBeNull();
      await click("[data-test=server-gateway-pair]");
      copyText.mockClear().mockResolvedValueOnce(false);
      await click(selector);
      expect(copied()).toBe(false);
      await click(selector);
      expect(copyText.mock.calls).toEqual([["!pair ABCD-EFGH"], ["!pair ABCD-EFGH"]]);
      expect(shown()).toBe("!pair ABCD-EFGH");
      expect(copied()).toBe(true);
      expect(at(selector)!.title).toBe("Copied");
      await act(async () => void (await vi.advanceTimersByTimeAsync(COPY_FEEDBACK_MS)));
      expect(copied()).toBe(false);
      await click(selector);
      // another code: the check was for the one before it
      ipc.gatewayPairingCode.mockResolvedValue({ code: "NEXT-CODE", expiresAt: 123 });
      await click("[data-test=server-gateway-pair]");
      expect(copied()).toBe(false);
      await click(selector);
      expect(copyText).toHaveBeenLastCalledWith("!pair NEXT-CODE");
      expect(shown()).toBe("!pair NEXT-CODE");
    } finally {
      vi.useRealTimers();
    }
  });

  it("settings that load slowly hold the actions back and leave typed fields alone", async () => {
    let answer: (v: unknown) => void = () => {};
    await openGateway();
    act(() => root.render(<></>));
    ipc.gatewayConfigGet.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    render(<ServerSection />);
    await flush();
    await click("[data-server-matrix=h1]");
    typeLogin("@new:x");
    const project = at("[data-test=server-gateway-default-project]") as HTMLInputElement;
    setInput(project, "Mine");
    expect(disabled("[data-test=server-gateway-login]")).toBe(true);
    expect(disabled("[data-test=server-gateway-pair]")).toBe(true);
    await act(async () => answer({ ...CONFIG, defaultProject: "Theirs" }));
    expect(project.value).toBe("Mine");
    expect((at("[data-test=server-gateway-user]") as HTMLInputElement).value).toBe("@new:x");
    expect(disabled("[data-test=server-gateway-login]")).toBe(false);
    expect(disabled("[data-test=server-gateway-pair]")).toBe(false);
  });

  it("settings that could not be read are read again", async () => {
    vi.useFakeTimers();
    try {
      await openGateway();
      act(() => root.render(<></>));
      ipc.gatewayConfigGet.mockRejectedValueOnce(new Error("no answer"));
      render(<ServerSection />);
      await flush();
      await click("[data-server-matrix=h1]");
      typeLogin("@new:x");
      expect(at("[data-test=server-gateway-error]")!.textContent).toContain("no answer");
      expect(disabled("[data-test=server-gateway-login]")).toBe(true);
      await act(async () => void (await vi.advanceTimersByTimeAsync(3_000)));
      expect(at("[data-test=server-gateway-error]")).toBeNull();
      expect(disabled("[data-test=server-gateway-login]")).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("the first phase of a start is not missed, and a start needs no progress to run", async () => {
    setLoginsMocks();
    ipc.startAndPair.mockImplementation(() => {
      emitStartProgress({ phase: "pull", context: "default" });
      return new Promise(() => {});
    });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    expect(at("[data-test=server-starting]")!.textContent).toBe("Downloading image…");
    act(() => root.render(<></>));
    ipc.listenStartProgress.mockRejectedValue(new Error("no events"));
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    expect(ipc.startAndPair).toHaveBeenCalledTimes(2);
  });

  it("a host whose Remove fails can be forgotten", async () => {
    ipc.removeHost.mockResolvedValue({
      end: "failed",
      error: "Docker did not answer in time",
      containerGone: false,
    });
    ipc.hostRemove.mockResolvedValue({ end: "removed" });
    await showHost();
    expect(at("[data-server-forget=h1]")).toBeNull();
    await click("[data-server-remove-menu=h1]");
    await click("[data-server-remove=h1]");
    expect(container.textContent).toContain("Docker did not answer in time");
    expect(at("[data-server-failure=h1]")!.textContent).toContain("may still be running");
    ipc.hostsList.mockResolvedValue([]);
    await click("[data-server-forget=h1]");
    expect(ipc.hostRemove.mock.calls).toEqual([["h1"]]);
    expect(at("[data-server-row=h1]")).toBeNull();
    expect(container.textContent).not.toContain("Docker did not answer in time");
    // paired again, it has the same id and nothing to forget
    ipc.hostsList.mockResolvedValue([STUDIO]);
    await act(async () => hostsChanged());
    expect(at("[data-server-row=h1]")).not.toBeNull();
    expect(at("[data-server-failure=h1]")).toBeNull();
  });

  it("a server whose container is known to be gone is not said to run", async () => {
    ipc.removeHost.mockResolvedValue({
      end: "failed",
      error: "writer-vault could not be deleted",
      containerGone: true,
    });
    await showHost();
    await click("[data-server-remove-menu=h1]");
    await click("[data-server-remove=h1]");
    expect(at("[data-server-failure=h1]")!.textContent).toContain("could not be deleted");
    expect(at("[data-server-failure=h1]")!.textContent).not.toContain("running");
  });

  it("setups that could not be read are said, and the servers still show", async () => {
    ipc.setups.mockRejectedValue(new Error("the setups cannot be read"));
    await showHost();
    expect(at("[data-server-load-error]")!.textContent).toBe("the setups cannot be read");
    expect(at("[data-server-row=h1]")).not.toBeNull();
  });
});
