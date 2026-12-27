// A server's update line in Settings > Server: a server the desktop set up can be updated there, one
// the user set up only says there is a newer version, and an update says what it is doing and why it
// failed. `update_tests.rs` has the update itself.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const ipc = vi.hoisted(() => ({
  hostsList: vi.fn(),
  testConnection: vi.fn(),
  stopHost: vi.fn(),
  logsTail: vi.fn(),
  containerLogs: vi.fn(),
  updateInfo: vi.fn(),
  updateHost: vi.fn(),
  listenStartProgress: vi.fn(),
}));
vi.mock("../web/ipc", () => ({ ...ipc, dataVolume: "writer-data", vaultVolume: "writer-vault" }));

import { ServerSection } from "../web/components/server-section";
import type { StartProgress } from "../web/ipc";
import { useServerWork } from "../web/stores/server-work-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const STUDIO = {
  id: "h1",
  name: "Studio",
  address: "127.0.0.1:8443",
  hostId: "host-1",
  deviceId: "dev-1",
  version: "0.16.0",
  container: "writer-server",
};

let container: HTMLDivElement;
let root: Root;
let emit: (p: StartProgress) => void = () => {};
let finish: (failure?: Error) => Promise<void>;

const flush = () => act(async () => {});
const at = (selector: string) => container.querySelector<HTMLElement>(selector);
const line = () => at("[data-server-update-state=h1]")?.textContent;
const show = async (info: object, hosts: object[] = [STUDIO]) => {
  ipc.updateInfo.mockResolvedValue(info);
  ipc.hostsList.mockResolvedValue(hosts);
  act(() => root.render(<ServerSection />));
  await flush();
};

beforeEach(() => {
  Object.values(ipc).forEach((f) => f.mockReset());
  useServerWork.setState({ updates: {}, unusedContexts: [] });
  ipc.testConnection.mockResolvedValue({ status: "connected", version: "0.16.0", error: null });
  ipc.listenStartProgress.mockImplementation(async (fn: typeof emit) => {
    emit = fn;
    return () => {};
  });
  ipc.updateHost.mockImplementation(
    () =>
      new Promise((resolve, reject) => {
        finish = (failure) => act(async () => (failure ? reject(failure) : resolve(null)));
      }),
  );
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("a server's update", () => {
  it("is offered for a server set up here, runs once, and is gone when it is done", async () => {
    await show({ managed: true, available: "0.17.0" });
    expect(line()).toBe("Version 0.17.0 available");
    const button = at("[data-server-update=h1]")!;
    act(() => {
      button.click();
      button.click();
    });
    await flush();
    expect(ipc.updateHost).toHaveBeenCalledTimes(1);
    expect(ipc.updateHost).toHaveBeenCalledWith("h1");
    expect(button.textContent).toBe("Updating…");
    // nothing else is done to a server meanwhile
    act(() => at("[data-server-stop=h1]")!.click());
    expect(ipc.stopHost).not.toHaveBeenCalled();
    const seen: (string | undefined)[] = [];
    for (const phase of ["pull", "stop", "start"] as const) {
      act(() => emit({ phase, host: "h1" }));
      seen.push(line() ?? undefined);
    }
    // a setup's phase, or another server's, is not this one's
    act(() => emit({ phase: "pair", host: null }));
    act(() => emit({ phase: "restore", host: "h2" }));
    seen.push(line() ?? undefined);
    expect(seen).toEqual(["Downloading image…", "Stopping…", "Starting…", "Starting…"]);
    ipc.updateInfo.mockResolvedValue({ managed: true, available: null });
    ipc.hostsList.mockResolvedValue([{ ...STUDIO, version: "0.17.0" }]);
    await finish();
    await flush();
    expect(at("[data-server-update-row=h1]")).toBeNull();
  });

  it("that failed says why, shows the logs and can be tried again", async () => {
    ipc.logsTail.mockResolvedValue([]);
    ipc.containerLogs.mockResolvedValue("The update that failed:\nno space left");
    await show({ managed: true, available: "0.17.0" });
    act(() => at("[data-server-update=h1]")!.click());
    await flush();
    await finish(new Error("A turn is running on this server"));
    await flush();
    expect(at("[data-server-update-row=h1] [role=alert]")!.textContent).toContain(
      "A turn is running",
    );
    expect((at("[data-server-update=h1]") as HTMLButtonElement).disabled).toBe(false);
    act(() => at("[data-server-update-logs=h1]")!.click());
    await flush();
    expect(at("[data-server-container-log=h1]")!.textContent).toContain("no space left");
    act(() => at("[data-server-update=h1]")!.click());
    await flush();
    expect(ipc.updateHost).toHaveBeenCalledTimes(2);
    expect(at("[data-server-update-row=h1] [role=alert]")).toBeNull();
  });

  it("reads the logs again when they are open already", async () => {
    ipc.logsTail.mockResolvedValue([]);
    ipc.containerLogs.mockResolvedValue("before the update");
    await show({ managed: true, available: "0.17.0" });
    act(() => at("[data-server-logs=h1]")!.click());
    await flush();
    act(() => at("[data-server-update=h1]")!.click());
    await flush();
    await finish(new Error("The update failed"));
    await flush();
    ipc.containerLogs.mockResolvedValue("no space left");
    act(() => at("[data-server-update-logs=h1]")!.click());
    await flush();
    expect(at("[data-server-container-log=h1]")!.textContent).toBe("no space left");
    // the row's own button still closes them
    act(() => at("[data-server-logs=h1]")!.click());
    expect(at("[data-server-log-panel=h1]")).toBeNull();
  });

  it("goes on when the page is left, and says how it ended", async () => {
    await show({ managed: true, available: "0.17.0" });
    act(() => at("[data-server-update=h1]")!.click());
    await flush();
    act(() => root.render(<></>));
    act(() => emit({ phase: "stop", host: "h1" }));
    await show({ managed: true, available: "0.17.0" });
    expect(line()).toBe("Stopping…");
    // still the one thing done to a server
    expect((at("[data-server-stop=h1]") as HTMLButtonElement).disabled).toBe(true);
    ipc.hostsList.mockResolvedValue([{ ...STUDIO, name: "Read again" }]);
    await finish(new Error("no space left"));
    await flush();
    expect(container.textContent).toContain("Read again");
    expect(line()).toBe("Version 0.17.0 available");
    act(() => root.render(<></>));
    await show({ managed: true, available: "0.17.0" });
    const failure = () => at("[data-server-update-row=h1] [role=alert]");
    expect(failure()!.textContent).toContain("no space left");
    // whatever is done to the server next makes it history
    ipc.stopHost.mockResolvedValue(null);
    act(() => at("[data-server-stop=h1]")!.click());
    await flush();
    expect(failure()).toBeNull();
  });

  it("is only a line for a server the user set up", async () => {
    await show({ managed: false, available: "0.17.0" }, [{ ...STUDIO, container: null }]);
    expect(line()).toBe("Version 0.17.0 available");
    expect(at("[data-server-update=h1]")).toBeNull();
  });

  it("is nothing when there is none, or when it cannot be looked up", async () => {
    await show({ managed: true, available: null });
    expect(at("[data-server-update-row=h1]")).toBeNull();
    act(() => root.render(<></>));
    ipc.hostsList.mockResolvedValue([STUDIO]);
    ipc.updateInfo.mockRejectedValue(new Error("no record"));
    act(() => root.render(<ServerSection />));
    await flush();
    expect(at("[data-server-update-row=h1]")).toBeNull();
    expect(at("[data-server-stop=h1]")).not.toBeNull();
  });
});
