// @vitest-environment jsdom
// Open tabs per device (SPECs/device-tabs-spec.md): the session snapshot becomes the shared list,
// nothing is sent while the setting is off, and the list of other devices opens a tab here through
// the one link-activation path (click, middle click, Cmd-click), greyed out when the file is gone.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
// Rust's `device-tabs:changed`: the test fires it by hand.
const events = vi.hoisted(() => ({ handlers: new Map<string, () => void>() }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: () => void) => {
    events.handlers.set(name, handler);
    return () => events.handlers.delete(name);
  }),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
const editor = vi.hoisted(() => ({
  navigateToFile: vi.fn(async (_p: string) => {}),
  openFileInNewTab: vi.fn(async () => {}),
  openFileFromLink: vi.fn(async () => "opened"),
  getActiveFilePath: vi.fn(() => null),
}));
vi.mock("@/hooks/editor-api", () => editor);
vi.mock("@/hooks/use-command-palette", () => ({ useOpenCommandPalette: () => vi.fn() }));
const ipc = vi.hoisted(() => ({
  deviceTabsPublish: vi.fn(async (_root: string, _tabs: unknown[], _active: number | null) => true),
  deviceTabsRemoveOwn: vi.fn(async (_root: string) => true),
  saveSession: vi.fn(async () => {}),
  deviceTabsList: vi.fn(async () => ({ devices: [] as unknown[], skipped: 0 })),
}));
vi.mock("@/lib/tauri", async (orig) => ({ ...(await orig<object>()), ...ipc }));

import { DeviceTabsList } from "@/components/editor-area/device-tabs-list";
import {
  deviceTabsFromSession,
  HEARTBEAT_MS,
  installDeviceTabsSync,
  shareDeviceTabs,
} from "@/lib/device-tabs";
import { persistTabs } from "@/lib/session";
import type { DeviceTabsOfDevice, SessionTabData } from "@/lib/tauri";
import { DEVICE_TABS_CHANGED_EVENT, useDeviceTabsStore } from "@/stores/device-tabs-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const ROOT = "/vault";
const file = (path: string, pinned = false): SessionTabData => ({
  location: { kind: "file", path },
  back: [],
  forward: [],
  ...(pinned ? { pinned: true } : {}),
});

function setSharing(on: boolean) {
  useSettingsStore.setState((s) => ({
    settings: { ...s.settings, "workspace.sync-open-tabs": on },
  }));
}

function setSetting(key: string, value: string | boolean) {
  useSettingsStore.setState((s) => ({ settings: { ...s.settings, [key]: value } }));
}

const NOW = Math.floor(Date.now() / 1000);
const laptop: DeviceTabsOfDevice = {
  device_id: "dev-a",
  device_name: "Laptop",
  updated_at: NOW - 3 * 3600,
  active: 0,
  tabs: [
    { path: "Notes/Alpha.md", title: "Alpha", pinned: false, exists: true },
    { path: "Gone.md", title: "Gone", pinned: false, exists: false },
  ],
};

beforeEach(() => {
  vi.clearAllMocks();
  setSharing(true);
  useWorkspaceStore.setState({ root: ROOT });
  useDeviceTabsStore.setState({ devices: [] });
});

describe("the tabs this device shares", () => {
  it("keeps the files inside the vault, with the active one and pins", () => {
    const tabs = [
      file("/vault/a.md"),
      { location: { kind: "graph" }, back: [], forward: [] },
      file("/elsewhere/x.md"),
      file("/vault/Notes/b.md", true),
    ];
    expect(deviceTabsFromSession(ROOT, tabs, 3)).toEqual({
      tabs: [
        { path: "a.md", title: "a" },
        { path: "Notes/b.md", title: "b", pinned: true },
      ],
      active: 1,
    });
    expect(deviceTabsFromSession(ROOT, tabs, 1).active).toBeNull();
  });

  it("sends the list while sharing is on and nothing while it is off", async () => {
    await shareDeviceTabs(ROOT, [file("/vault/a.md")], 0);
    expect(ipc.deviceTabsPublish).toHaveBeenCalledWith(ROOT, [{ path: "a.md", title: "a" }], 0);

    ipc.deviceTabsPublish.mockClear();
    setSharing(false);
    await shareDeviceTabs(ROOT, [file("/vault/a.md")], 0);
    expect(ipc.deviceTabsPublish).not.toHaveBeenCalled();
  });
});

describe("the other devices' list", () => {
  let host: HTMLDivElement;
  let root: Root;

  async function mount(devices: DeviceTabsOfDevice[]) {
    ipc.deviceTabsList.mockResolvedValue({ devices, skipped: 0 });
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
    await act(async () => {
      root.render(<DeviceTabsList />);
    });
  }

  afterEach(() => {
    act(() => root.unmount());
    host.remove();
  });

  it("groups tabs by device with the name and a relative time", async () => {
    await mount([laptop]);
    const section = host.querySelector("section")!;
    expect(section.getAttribute("aria-label")).toBe("Tabs from other devices");
    expect(section.textContent).toContain("Laptop");
    expect(section.textContent).toContain("3 hours ago");
    expect([...section.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Alpha",
      "Gone",
    ]);
  });

  it("greys out a tab whose file is gone and opens nothing for it", async () => {
    await mount([laptop]);
    const [, gone] = [...host.querySelectorAll("button")];
    expect(gone!.disabled).toBe(true);
    await act(async () => gone!.click());
    expect(editor.navigateToFile).not.toHaveBeenCalled();
  });

  it("opens a tab here through link activation: click, middle click, Cmd-click", async () => {
    await mount([laptop]);
    const alpha = host.querySelector("button")!;

    await act(async () => alpha.click());
    expect(editor.navigateToFile).toHaveBeenCalledWith("/vault/Notes/Alpha.md");

    await act(async () => {
      alpha.dispatchEvent(new MouseEvent("auxclick", { bubbles: true, button: 1 }));
    });
    expect(editor.openFileFromLink).toHaveBeenCalledWith("/vault/Notes/Alpha.md", {
      activate: false,
    });

    editor.openFileFromLink.mockClear();
    await act(async () => {
      alpha.dispatchEvent(
        new MouseEvent("click", { bubbles: true, button: 0, metaKey: true, ctrlKey: true }),
      );
    });
    expect(editor.openFileFromLink).toHaveBeenCalledWith("/vault/Notes/Alpha.md", {
      activate: false,
    });
  });

  it("shows nothing while sharing is off or no device has a tab", async () => {
    setSharing(false);
    await mount([laptop]);
    expect(host.querySelector("section")).toBeNull();
    expect(ipc.deviceTabsList).not.toHaveBeenCalled();
  });

  it("follows Rust's notice that another device's file changed", async () => {
    await mount([]);
    expect(host.querySelector("section")).toBeNull();
    ipc.deviceTabsList.mockResolvedValue({ devices: [laptop], skipped: 0 });
    await act(async () => events.handlers.get(DEVICE_TABS_CHANGED_EVENT)?.());
    expect(host.querySelector("section")?.textContent).toContain("Laptop");
  });

  it("applies the setting at once: off hides the list and stops following, on shows it", async () => {
    await mount([laptop]);
    expect(host.querySelector("section")).not.toBeNull();
    await act(async () => setSharing(false));
    expect(host.querySelector("section")).toBeNull();
    expect(events.handlers.has(DEVICE_TABS_CHANGED_EVENT)).toBe(false);
    await act(async () => setSharing(true));
    expect(host.querySelector("section")?.textContent).toContain("Laptop");
  });

  it("says why a greyed-out tab is greyed out", async () => {
    await mount([laptop]);
    const [, gone] = [...host.querySelectorAll("button")];
    expect(gone!.getAttribute("aria-description")).toBe("Not in this vault");
  });

  it("drops a device with no tabs", async () => {
    await mount([{ ...laptop, tabs: [] }]);
    expect(host.querySelector("section")).toBeNull();
  });
});

describe("persisting the tabs", () => {
  it("publishes the list with the restore off and never saves locally", async () => {
    setSetting("workspace.restore-open-files", false);
    persistTabs(ROOT, { tabs: [file("/vault/a.md")], activeIndex: 0 });
    await Promise.resolve();
    expect(ipc.deviceTabsPublish).toHaveBeenCalledOnce();
    expect(ipc.saveSession).not.toHaveBeenCalled();
  });

  it("saves locally with sharing off and never publishes", async () => {
    setSetting("workspace.restore-open-files", true);
    setSharing(false);
    persistTabs(ROOT, { tabs: [file("/vault/a.md")], activeIndex: 0 });
    await Promise.resolve();
    expect(ipc.saveSession).toHaveBeenCalledOnce();
    expect(ipc.deviceTabsPublish).not.toHaveBeenCalled();
  });
});

describe("the setting listener", () => {
  let stop: () => void;
  const snapshot = { tabs: [file("/vault/a.md")], activeIndex: 0 as number | null };

  beforeEach(() => {
    vi.useFakeTimers();
    setSharing(false);
    stop = installDeviceTabsSync({ root: () => ROOT, snapshot: () => snapshot });
    // the app's own listener (the workspace store installs one) reacted to the setup above
    vi.clearAllMocks();
  });
  afterEach(() => {
    stop();
    vi.useRealTimers();
  });

  it("publishes the open tabs once when sharing goes on", async () => {
    setSharing(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(ipc.deviceTabsPublish).toHaveBeenCalledOnce();
    expect(ipc.deviceTabsPublish).toHaveBeenCalledWith(ROOT, [{ path: "a.md", title: "a" }], 0);
    expect(ipc.deviceTabsRemoveOwn).not.toHaveBeenCalled();
  });

  it("deletes this device's own file when sharing goes off, and only then", async () => {
    setSharing(true);
    await vi.advanceTimersByTimeAsync(0);
    ipc.deviceTabsPublish.mockClear();
    setSetting("workspace.restore-open-files", false); // an unrelated change
    expect(ipc.deviceTabsRemoveOwn).not.toHaveBeenCalled();
    setSharing(false);
    await vi.advanceTimersByTimeAsync(0);
    expect(ipc.deviceTabsRemoveOwn).toHaveBeenCalledOnce();
    expect(ipc.deviceTabsRemoveOwn).toHaveBeenCalledWith(ROOT);
    expect(ipc.deviceTabsPublish).not.toHaveBeenCalled();
  });

  it("publishes a new device name, and beats every 15 minutes while sharing", async () => {
    setSharing(true);
    await vi.advanceTimersByTimeAsync(0);
    ipc.deviceTabsPublish.mockClear();
    setSetting("workspace.device-name", "Desk");
    await vi.advanceTimersByTimeAsync(0);
    expect(ipc.deviceTabsPublish).toHaveBeenCalledOnce();

    ipc.deviceTabsPublish.mockClear();
    await vi.advanceTimersByTimeAsync(HEARTBEAT_MS);
    expect(ipc.deviceTabsPublish).toHaveBeenCalledOnce();

    setSharing(false);
    ipc.deviceTabsPublish.mockClear();
    await vi.advanceTimersByTimeAsync(HEARTBEAT_MS);
    expect(ipc.deviceTabsPublish).not.toHaveBeenCalled();
  });
});
