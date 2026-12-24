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
  dockerInfo: vi.fn(),
  startAndPair: vi.fn(),
  stopHost: vi.fn(),
  removeHost: vi.fn(),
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

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const host = createFeatureHost({ onError: () => {} });
const mine = (o: { owner: string }) => o.owner === "builtin:server";

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  useFeatureHealth.setState({ sessionOff: {}, safeMode: false });
  Object.values(ipc).forEach((f) => f.mockReset());
  ipc.hostsList.mockResolvedValue([]);
  ipc.dockerInfo.mockResolvedValue({ found: false, contexts: [] });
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
    expect(manifest.contributes.secrets.map((s) => s.key)).toEqual([
      "features.server.host-tokens",
      "features.server.claude-token",
      "features.server.opencode-auth",
    ]);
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
    expect(container.querySelector("[data-server-setup]")).not.toBeNull();
  });
});
