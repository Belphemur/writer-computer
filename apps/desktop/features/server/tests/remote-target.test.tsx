// Another machine in the setup dialog: the address form, a line per check, what a failure says and
// offers, Stop and closing, and the context a finished check hands to the rest of the dialog. Rust
// is not here: `remote_setup_tests.rs` has the checks themselves.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const ipc = vi.hoisted(() => ({
  hostsList: vi.fn(),
  setups: vi.fn(),
  listenHostsChanged: vi.fn(),
  dockerInfo: vi.fn(),
  startAndPair: vi.fn(),
  hostInfo: vi.fn(),
  credentialsStatus: vi.fn(),
  listenStartProgress: vi.fn(),
  listenLoginOutput: vi.fn(),
  listenLoginFinished: vi.fn(),
  listenRemoteProgress: vi.fn(),
  remoteCheck: vi.fn(),
  remoteCancel: vi.fn(),
  gitView: vi.fn(),
  gitKeysLeft: vi.fn(),
  gitDefaults: vi.fn(),
  secretsList: vi.fn(),
}));
vi.mock("../web/ipc", () => ({ ...ipc, dataVolume: "writer-data", vaultVolume: "writer-vault" }));
const openExternal = vi.hoisted(() => vi.fn());
vi.mock("@/lib/link-activation", () => ({ openExternal }));
const copyText = vi.hoisted(() => vi.fn(async () => true));
vi.mock("@/lib/copy-text", () => ({ copyText }));

import sharedSetup from "@shared/remote-setup-vectors.json";
import { ServerSection } from "../web/components/server-section";
import { DEFAULT_SSH_PORT, REMOTE_STEPS } from "../web/components/remote-target";
import { ServerSetupDialog } from "../web/components/setup-dialog";
import { vaultPlace } from "../web/components/target-facts";
import type { RemoteCheck, RemoteProgress } from "../web/ipc";
import { useServerWork } from "../web/stores/server-work-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const LOCAL = { name: "default", current: true, endpoint: "unix:///docker.sock", local: true };
const REMOTE = {
  name: "homeserver",
  current: false,
  endpoint: "ssh://me@homeserver",
  local: false,
};
const PASSED: RemoteCheck = { context: REMOTE, failure: null, created: null, warning: null };

let container: HTMLDivElement;
let root: Root;
let emit: (p: RemoteProgress) => void = () => {};
let answer: (check: RemoteCheck) => Promise<void>;
let refuse: (e: Error) => Promise<void>;
const stopListening = vi.fn();
const onClose = vi.fn();

const flush = () => act(async () => {});
const at = (selector: string) => container.querySelector<HTMLElement>(selector);
const click = async (selector: string) => {
  act(() => at(selector)!.click());
  await flush();
};
const type = (selector: string, value: string) => {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  act(() => {
    setter.call(at(selector), value);
    at(selector)!.dispatchEvent(new Event("input", { bubbles: true }));
  });
};
const value = (selector: string) => (at(selector) as HTMLInputElement).value;
const states = () =>
  Array.from(container.querySelectorAll<HTMLElement>("[data-remote-step]")).map(
    (row) => row.dataset.state,
  );
const run = () => ipc.remoteCheck.mock.calls.at(-1)![0] as string;

/** The dialog on "Another machine", with an address typed. */
const open = async (contexts: object[] = [LOCAL]) => {
  ipc.dockerInfo.mockResolvedValue({ found: true, contexts });
  act(() => root.render(<ServerSetupDialog onClose={onClose} onDone={() => {}} />));
  await flush();
  await click("[data-test=server-target-remote]");
  type("[data-test=server-remote-host]", "homeserver");
  type("[data-test=server-remote-user]", "me");
};
const check = () => click("[data-test=server-remote-check]");

beforeEach(() => {
  Object.values(ipc).forEach((f) => f.mockReset());
  useServerWork.setState({ unusedContexts: [] });
  ipc.setups.mockResolvedValue([]);
  ipc.gitView.mockResolvedValue({ status: { kind: "not-set-up" }, unpublished: [] });
  ipc.gitKeysLeft.mockResolvedValue([]);
  ipc.gitDefaults.mockResolvedValue({ deployKey: true, tokenHint: "" });
  ipc.secretsList.mockResolvedValue([]);
  ipc.listenHostsChanged.mockResolvedValue(() => {});
  stopListening.mockReset();
  onClose.mockReset();
  copyText.mockClear();
  for (const listen of [ipc.listenStartProgress, ipc.listenLoginOutput, ipc.listenLoginFinished]) {
    listen.mockResolvedValue(() => {});
  }
  ipc.listenRemoteProgress.mockImplementation(async (fn: typeof emit) => {
    emit = fn;
    return stopListening;
  });
  ipc.remoteCancel.mockResolvedValue(null);
  ipc.remoteCheck.mockImplementation(
    () =>
      new Promise<RemoteCheck>((resolve, reject) => {
        answer = (c) => act(async () => resolve(c));
        refuse = (e) => act(async () => reject(e));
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

describe("where the server runs", () => {
  it("uses the shared remote-setup steps and default SSH port", async () => {
    expect(REMOTE_STEPS).toEqual(sharedSetup.steps);
    expect(DEFAULT_SSH_PORT).toBe(sharedSetup.defaultPort);
    await open();
    expect(value("[data-test=server-remote-port]")).toBe(String(sharedSetup.defaultPort));
  });

  it("names the volume, or the folder that was typed, on the right machine", () => {
    for (const [folder, volume, local, text] of [
      ["", "writer-vault", true, "The Docker volume writer-vault on this computer."],
      [" ", " ", true, "The Docker volume writer-vault on this computer."],
      ["", "notes", false, "The Docker volume notes on homeserver, not on this computer."],
      ["/srv/notes", "notes", true, "A folder on this computer."],
      ["/srv/notes", "notes", false, "A folder on homeserver, not on this computer."],
    ] as const) {
      expect(vaultPlace(folder, volume, "homeserver", local)).toBe(text);
    }
  });

  it("says which machine the vault folder and the data are on, and what protects them", async () => {
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [LOCAL, REMOTE] });
    act(() => root.render(<ServerSetupDialog onClose={onClose} onDone={() => {}} />));
    await flush();
    const place = () => at("[data-test=server-vault-place]")!.textContent;
    expect(place()).toBe("The Docker volume writer-vault on this computer.");
    type("[data-test=server-vault-volume]", "notes");
    expect(place()).toBe("The Docker volume notes on this computer.");
    type("[data-test=server-vault-path]", "/srv/notes");
    expect(place()).toBe("A folder on this computer.");
    const data = () => at("[data-test=server-data-place]")!.textContent!;
    expect(data()).toContain("writer-data on this computer.");
    expect(data()).toContain("Writer does not encrypt the server's data");
    expect(data()).toContain("FileVault, LUKS");
    await click("[data-test=server-target-remote]");
    act(() =>
      document
        .querySelector<HTMLElement>('[data-dropdown-trigger="Docker context of another machine"]')!
        .click(),
    );
    await flush();
    act(() => document.querySelector<HTMLElement>('[data-dropdown-option="homeserver"]')!.click());
    await flush();
    expect(place()).toBe("A folder on homeserver, not on this computer.");
    expect(data()).toContain("writer-data on homeserver.");
    expect(at("[data-test=server-target-remote]")!.getAttribute("aria-checked")).toBe("true");
    expect(ipc.remoteCheck).not.toHaveBeenCalled();
    // and back
    await click("[data-test=server-target-local]");
    expect(value("[data-test=server-host-address]")).toBe("127.0.0.1:8443");
    expect(value("[data-test=server-bind]")).toBe("127.0.0.1");
  });
});

describe("a machine that is checked", () => {
  it("sends the typed address once, the host being the name and 22 the port", async () => {
    await open();
    expect(value("[data-test=server-remote-name]")).toBe("homeserver");
    act(() => {
      at("[data-test=server-remote-check]")!.click();
      at("[data-test=server-remote-check]")!.click();
    });
    await flush();
    expect(ipc.remoteCheck).toHaveBeenCalledTimes(1);
    expect(ipc.remoteCheck.mock.calls[0]![1]).toEqual({
      host: "homeserver",
      user: "me",
      port: 22,
      name: "homeserver",
    });
  });

  it("needs a host and a user, and lets Rust refuse a port that is none", async () => {
    await open();
    type("[data-test=server-remote-user]", " ");
    expect((at("[data-test=server-remote-check]") as HTMLButtonElement).disabled).toBe(true);
    type("[data-test=server-remote-user]", "me");
    type("[data-test=server-remote-port]", "ssh");
    await check();
    expect(ipc.remoteCheck.mock.calls[0]![1]).toMatchObject({ port: 0 });
    await refuse(new Error("The SSH port is a number from 1 to 65535"));
    expect(at("[data-test=server-remote-error]")!.textContent).toContain("1 to 65535");
    expect(at("[data-test=server-remote-steps]")).toBeNull();
    expect(at("[data-test=server-remote-check]")).not.toBeNull();
    // the next try is not beside the last refusal
    await check();
    expect(at("[data-test=server-remote-error]")).toBeNull();
    expect(at("[data-test=server-remote-steps]")).not.toBeNull();
  });

  it("has a line per check, moved by its own run only", async () => {
    await open();
    await check();
    expect(states()).toEqual(Array(5).fill("waiting"));
    act(() => emit({ run: run(), step: "remote-docker", created: null }));
    expect(states()).toEqual(["done", "done", "checking", "waiting", "waiting"]);
    act(() => emit({ run: "another", step: "verify", created: null }));
    expect(states()).toEqual(["done", "done", "checking", "waiting", "waiting"]);
  });

  it("goes on with the new context, reached at the machine's address", async () => {
    await open();
    await check();
    await answer({ ...PASSED, created: "homeserver", warning: "This machine is arm64." });
    expect(at("[data-test=server-remote]")).toBeNull();
    expect(value("[data-test=server-host-address]")).toBe("homeserver:8443");
    expect(value("[data-test=server-bind]")).toBe("0.0.0.0");
    expect(at("[data-test=server-machine-warning]")!.textContent).toBe("This machine is arm64.");
    type("[data-test=server-port]", "9000");
    expect(value("[data-test=server-host-address]")).toBe("homeserver:9000");
    expect(stopListening).toHaveBeenCalled();
    ipc.startAndPair.mockImplementation(() => new Promise(() => {}));
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    expect(ipc.startAndPair.mock.calls[0]![0]).toMatchObject({
      context: "homeserver",
      address: "homeserver:9000",
      bind: "0.0.0.0",
    });
  });

  it("a failure says what is wrong, what to do and the command, and can be checked again", async () => {
    await open();
    await check();
    await answer({
      context: null,
      created: null,
      warning: null,
      failure: {
        step: "ssh",
        reason: "This computer does not know the machine yet.",
        fix: "Connect once in a terminal and answer the question.",
        command: "ssh me@homeserver",
        said: "Host key verification failed.",
      },
    });
    expect(states()).toEqual(["done", "failed", "waiting", "waiting", "waiting"]);
    const row = at("[data-remote-step=ssh]")!;
    for (const part of ["does not know", "Connect once", "Host key verification failed."]) {
      expect(row.textContent).toContain(part);
    }
    const copy = row.querySelector<HTMLButtonElement>("button[aria-label='Copy command']")!;
    await act(async () => copy.click());
    expect(copyText).toHaveBeenCalledWith("ssh me@homeserver");
    expect(copy.title).toBe("Copied");
    await check();
    expect(ipc.remoteCheck).toHaveBeenCalledTimes(2);
    expect(states()).toEqual(Array(5).fill("waiting"));
  });

  it("names the context that was made and is not used, until a server uses it", async () => {
    await open();
    await check();
    act(() => emit({ run: run(), step: "context", created: "homeserver" }));
    await click("[data-test=server-remote-stop]");
    expect(at("[data-test=server-unused-context]")!.textContent).toContain(
      "docker context rm homeserver",
    );
    await check();
    await answer(PASSED);
    ipc.startAndPair.mockResolvedValue({ id: "h1", name: "S", address: "homeserver:8443" });
    ipc.hostInfo.mockResolvedValue({ vault: "vault", agents: [], gateway: {} });
    ipc.credentialsStatus.mockResolvedValue(false);
    await click("[data-test=server-next]");
    await click("[data-test=server-start]");
    expect(at("[data-test=server-step-git]")).not.toBeNull();
    expect(at("[data-test=server-unused-context]")).toBeNull();
  });

  it("Stop ends the run at once, and its late answer changes nothing", async () => {
    await open();
    await check();
    const stopped = run();
    await click("[data-test=server-remote-stop]");
    expect(ipc.remoteCancel).toHaveBeenCalledWith(stopped);
    expect(at("[data-test=server-remote-steps]")).toBeNull();
    expect(at("[data-test=server-remote-check]")).not.toBeNull();
    await answer(PASSED);
    expect(at("[data-test=server-remote]")).not.toBeNull();
  });

  it("closing the dialog stops the run and waits for nothing", async () => {
    await open();
    await check();
    const pending = run();
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    expect(onClose).toHaveBeenCalledTimes(1);
    act(() => root.render(<></>));
    expect(ipc.remoteCancel).toHaveBeenCalledWith(pending);
  });

  it("names a context that was made while the dialog closed", async () => {
    ipc.hostsList.mockResolvedValue([]);
    ipc.dockerInfo.mockResolvedValue({ found: true, contexts: [LOCAL] });
    act(() => root.render(<ServerSection />));
    await flush();
    await click("[data-server-setup]");
    await click("[data-test=server-target-remote]");
    type("[data-test=server-remote-host]", "homeserver");
    type("[data-test=server-remote-user]", "me");
    await check();
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    await flush();
    expect(at("[data-test=server-step-docker]")).toBeNull();
    expect(at("[data-test=server-unused-context]")).toBeNull();
    await answer({ context: null, failure: null, created: "homeserver", warning: null });
    expect(at("[data-test=server-unused-context]")!.textContent).toContain(
      "docker context rm homeserver",
    );
    await click("[data-test=server-unused-context-dismiss]");
    expect(at("[data-test=server-unused-context]")).toBeNull();
  });

  it("runs without its progress", async () => {
    ipc.listenRemoteProgress.mockRejectedValue(new Error("no events"));
    await open();
    await check();
    await answer(PASSED);
    expect(value("[data-test=server-host-address]")).toBe("homeserver:8443");
  });

  it("links to the same steps by hand", async () => {
    await open();
    await click("[data-test=server-remote-by-hand]");
    expect(openExternal).toHaveBeenCalledWith(
      "https://writer.computer/docs/server-on-another-machine/",
    );
  });
});
