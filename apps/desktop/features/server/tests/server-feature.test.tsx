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
  hostAdd: vi.fn(),
  hostUpdate: vi.fn(),
  hostRemove: vi.fn(),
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
  forwardLogin: vi.fn(),
  loginStart: vi.fn(),
  loginInput: vi.fn(),
  loginStop: vi.fn(),
  listenLoginOutput: vi.fn(),
  listenLoginFinished: vi.fn(),
  dockerInfo: vi.fn(),
  startAndPair: vi.fn(),
  startHost: vi.fn(),
  stopHost: vi.fn(),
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
  listenConnectionStatus: vi.fn(),
  gatewayConfigGet: vi.fn(),
  gatewayConfigSet: vi.fn(),
  gatewayLogin: vi.fn(),
  gatewayPairingCode: vi.fn(),
  gatewayStatus: vi.fn(),
  gatewayVerificationAccept: vi.fn(),
  gatewayVerificationReject: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import { createFeatureHost } from "@/lib/features/registry";
import { settingsSectionContributions } from "@/lib/features/settings-sections";
import { syncBuiltinFeatures } from "@/lib/features/builtin";
import { useFeatureHealth } from "@/stores/feature-health-store";
import schema from "@shared/settings.schema.json";
import manifest from "../feature.json";
import server from "../web";
import { ServerSection } from "../web/components/server-section";
import { ServerSetupDialog } from "../web/components/setup-dialog";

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
beforeEach(() => {
  useFeatureHealth.setState({ sessionOff: {}, safeMode: false });
  Object.values(ipc).forEach((f) => f.mockReset());
  ipc.hostsList.mockResolvedValue([]);
  ipc.dockerInfo.mockResolvedValue({ found: false, contexts: [] });
  ipc.loginStart.mockResolvedValue("login-1");
  ipc.loginInput.mockResolvedValue(null);
  ipc.loginStop.mockResolvedValue(null);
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
    approvalTimeout: 300,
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
    approvalTimeout: 300,
  });
  ipc.gatewayVerificationAccept.mockResolvedValue({ ok: true });
  ipc.gatewayVerificationReject.mockResolvedValue({ ok: true });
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
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-logins-next]")!.click(),
    );
    await flush();
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-gateway-next]")!.click(),
    );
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
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-agents-next]")!.click(),
    );
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-logins-next]")!.click(),
    );
    await flush();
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
    act(() =>
      container.querySelector<HTMLButtonElement>("[data-test=server-logins-next]")!.click(),
    );
    await flush();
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
      approvalTimeout: 300,
    });
    render(<ServerSetupDialog onClose={() => {}} onDone={() => {}} />);
    await flush();
    await openGatewayStep();
    expect(container.querySelector("[data-test=server-gateway-enabled]")!.textContent).toContain(
      "off",
    );
    const login = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-login]")!;
    const pair = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-pair]")!;
    expect(login.disabled).toBe(true);
    expect(pair.disabled).toBe(true);
    const enable = container.querySelector<HTMLButtonElement>("[data-test=server-gateway-enable]")!;
    expect(enable.disabled).toBe(true);
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-homeserver]")!,
      "https://matrix.example",
    );
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-user]")!,
      "@writer:example",
    );
    expect(enable.disabled).toBe(false);
    act(() => enable.click());
    await flush();
    expect(ipc.gatewayConfigSet).toHaveBeenCalledWith("h1", {
      enabled: true,
      homeserver: "https://matrix.example",
      botUser: "@writer:example",
    });
    expect(container.querySelector("[data-test=server-gateway-enabled]")!.textContent).toContain(
      "enabled",
    );
    expect(login.disabled).toBe(false);
    expect(pair.disabled).toBe(false);
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-password]")!,
      "SECRET-PASSWORD",
    );
    act(() => login.click());
    await flush();
    expect(ipc.gatewayConfigSet.mock.invocationCallOrder[0]).toBeLessThan(
      ipc.gatewayLogin.mock.invocationCallOrder[0],
    );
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
      approvalTimeout: 300,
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
      approvalTimeout: 300,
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
        allowlist: ["@me:example"],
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
    expect(container.textContent).toContain("/pair ABCD-EFGH");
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
    setInput(
      container.querySelector<HTMLInputElement>("[data-test=server-gateway-default-agent]")!,
      "opencode",
    );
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
      approvalTimeout: 300,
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
});
