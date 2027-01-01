// The "MCP servers" step of a server: what each agent of this computer has, what is sent, what is asked
// for first, and that leaving never waits. Rust's half: `features/server/rust/mcp_setup_tests.rs`.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

const ipc = vi.hoisted(() => ({
  mcpRead: vi.fn(),
  mcpView: vi.fn(),
  mcpCheck: vi.fn(),
  mcpEnter: vi.fn(),
  mcpSend: vi.fn(),
  mcpClose: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import codes from "@shared/secret-errors.json";
import { tauriSecretsClient } from "@/lib/secrets-client";
import { setSecretsClient } from "@/stores/secrets-store";
import { McpStep } from "../web/components/mcp-step";
import type { HostRecord, McpSetupServer } from "../web/ipc";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const HOST = { id: "h1", name: "Studio", address: "studio:8443", hostId: "id" } as HostRecord;
const server = (name: string, more: Partial<McpSetupServer> = {}): McpSetupServer => ({
  name,
  target: `${name}.example.test`,
  here: true,
  enabled: true,
  reason: null,
  asks: [],
  there: null,
  ...more,
});
const ask = (known: boolean) => ({ name: "header.Authorization", label: "Authorization", known });
const there = (
  state: NonNullable<McpSetupServer["there"]>["state"],
  reason: string | null = null,
) => ({
  state,
  reason,
});

let container: HTMLDivElement;
let root: Root;
let entryDone: () => void = () => {};
const leave = vi.fn();
beforeEach(() => {
  for (const f of Object.values(ipc)) f.mockReset();
  leave.mockReset();
  ipc.mcpClose.mockResolvedValue(null);
  setSecretsClient({
    ...tauriSecretsClient,
    onEntryDone: async (cb) => {
      entryDone = cb;
      return () => {};
    },
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const at = <T extends HTMLElement = HTMLElement>(selector: string) =>
  container.querySelector<T>(selector);
const button = (text: string) =>
  [...container.querySelectorAll("button")].find((b) => b.textContent === text);
const send = () => at<HTMLButtonElement>("[data-test=server-mcp-send]")!;
const row = (name: string) => at(`[data-test="mcp-server-${name}"]`)!;
const tick = (name: string) => row(name).querySelector<HTMLInputElement>("input")!;
const state = (name: string) =>
  row(name).querySelector("[data-test=mcp-server-state]")!.textContent;
const error = () => at("[data-test=server-mcp-error]")?.textContent ?? null;
const press = (b: HTMLElement | undefined | null) => act(async () => b!.click());

const mount = async (servers: McpSetupServer[], backends = ["claude"]) => {
  ipc.mcpRead.mockResolvedValue({ servers });
  await act(async () =>
    root.render(<McpStep host={HOST} backends={backends} onBack={leave} onNext={leave} />),
  );
};

describe("the MCP servers of a server", () => {
  it("shows each agent's list: what goes, what is off, what cannot go, and what is only there", async () => {
    await mount(
      [
        server("notes"),
        server("asleep", { enabled: false }),
        server("mail", { target: "", reason: "Only on claude.ai" }),
        server("old", { here: false, enabled: false, there: there("connected") }),
        server("tool", { there: there("unavailable", "Not on this server") }),
      ],
      ["claude", "opencode"],
    );
    expect(ipc.mcpRead.mock.calls).toEqual([
      ["h1", "claude"],
      ["h1", "opencode"],
    ]);
    expect(
      ["notes", "asleep", "mail", "old", "tool"].map((n) => [tick(n).checked, state(n)]),
    ).toEqual([
      [true, ""],
      [false, "Off"],
      [false, "Only on claude.ai"],
      [false, "Connected · not on this computer"],
      [true, "Not on this server"],
    ]);
    expect(tick("mail").disabled && tick("old").disabled).toBe(true);
    expect(container.textContent).toContain("notes.example.test");
  });

  it("sends the ticked ones once, then asks the server how they do", async () => {
    let sent: (v: unknown) => void = () => {};
    let checked: (v: unknown) => void = () => {};
    ipc.mcpSend.mockImplementation(() => new Promise((r) => (sent = r)));
    ipc.mcpCheck.mockImplementation(() => new Promise((r) => (checked = r)));
    await mount([server("notes"), server("asleep", { enabled: false }), server("skip")]);
    await press(tick("asleep"));
    await press(tick("skip"));
    await press(send());
    expect(send().textContent).toBe("Sending…");
    await press(send());
    expect(ipc.mcpSend.mock.calls).toEqual([["h1", "claude", ["notes", "asleep"]]]);
    await act(async () => sent({ servers: [server("notes", { there: there("unknown") })] }));
    expect(state("notes")).toBe("On the server");
    expect(at("[data-test=server-mcp-check]")!.textContent).toBe("Checking…");
    await act(async () => checked({ servers: [server("notes", { there: there("needs-auth") })] }));
    expect(state("notes")).toBe("Needs sign-in");
    expect(send().disabled).toBe(false);
  });

  it("a no in the native question changes nothing, and is asked again on the next click", async () => {
    ipc.mcpSend.mockResolvedValue(null);
    await mount([server("notes")]);
    await press(send());
    expect([send().textContent, error()]).toEqual(["Send", null]);
    expect(ipc.mcpCheck).not.toHaveBeenCalled();
    await press(send());
    expect(ipc.mcpSend).toHaveBeenCalledTimes(2);
  });

  it("asks for a hidden value in its own window first, and never holds it", async () => {
    await mount([server("notes", { asks: [ask(false)] })]);
    expect(send().disabled).toBe(true);
    let opened: () => void = () => {};
    ipc.mcpEnter.mockImplementation(() => new Promise<void>((r) => (opened = r)));
    const enter = button("Enter Authorization…")!;
    await press(enter);
    expect(enter.textContent).toBe("Opening…");
    await press(enter);
    await act(async () => opened());
    expect(ipc.mcpEnter.mock.calls).toEqual([["h1", "claude", "notes", "header.Authorization"]]);
    expect(at("input[type=text], input[type=password]")).toBeNull();
    ipc.mcpView.mockResolvedValue({ servers: [server("notes", { asks: [ask(true)] })] });
    await act(async () => entryDone());
    expect(button("Replace Authorization…")).toBeDefined();
    expect(send().disabled).toBe(false);
    // one that is not sent asks for nothing
    await press(tick("notes"));
    expect(button("Replace Authorization…")).toBeUndefined();
  });

  it("says that an unanswered send may have been done, and what else went wrong", async () => {
    await mount([server("notes")]);
    ipc.mcpSend.mockRejectedValueOnce(`${codes.maybeStored}: no answer in time`);
    await press(send());
    expect(error()).toBe("It may have been saved: check the server.");
    ipc.mcpSend.mockRejectedValueOnce("a chat on the server is working: try again when it is done");
    await press(send());
    expect(error()).toBe("a chat on the server is working: try again when it is done");
    expect(send().textContent).toBe("Send");
  });

  it("takes the whole list off when nothing is ticked", async () => {
    ipc.mcpSend.mockResolvedValue({ servers: [server("notes")] });
    await mount([server("notes", { there: there("connected") })]);
    await press(tick("notes"));
    expect(send().textContent).toBe("Remove all");
    await press(send());
    expect(ipc.mcpSend.mock.calls).toEqual([["h1", "claude", []]]);
    expect(ipc.mcpCheck).not.toHaveBeenCalled();
    expect(send().disabled).toBe(true);
  });

  it("can be left while it reads, which ends it; a list that cannot be read is tried again", async () => {
    ipc.mcpRead.mockRejectedValueOnce("Update the server first.");
    ipc.mcpRead.mockImplementationOnce(() => new Promise(() => {}));
    await act(async () =>
      root.render(<McpStep host={HOST} backends={["claude"]} onBack={leave} onNext={leave} />),
    );
    expect(error()).toBe("Update the server first.");
    await press(button("Try again"));
    expect(container.textContent).toContain("Reading…");
    expect(error()).toBeNull();
    await press(at("[data-test=server-mcp-next]"));
    expect(leave).toHaveBeenCalledTimes(1);
    expect(ipc.mcpClose).not.toHaveBeenCalled();
    await act(async () => root.render(null));
    expect(ipc.mcpClose.mock.calls).toEqual([["h1"]]);
  });
});
