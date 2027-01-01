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
  mcpSignIn: vi.fn(),
  mcpSignInAnswer: vi.fn(),
  mcpSignInCancel: vi.fn(),
  listenMcpSignIn: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);
const health = vi.hoisted(() => ({ reportOwnerFailure: vi.fn() }));
vi.mock("@/lib/features/health", async (real) => ({ ...(await real<object>()), ...health }));

import codes from "@shared/secret-errors.json";
import { tauriSecretsClient } from "@/lib/secrets-client";
import { setSecretsClient } from "@/stores/secrets-store";
import { McpStep } from "../web/components/mcp-step";
import type { HostRecord, McpSetup, McpSetupServer } from "../web/ipc";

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
const ask = (known: boolean) => ({
  name: "header.Authorization",
  label: "Authorization",
  known,
  check: false,
});
/** Each is newer than the one before, as Rust numbers them. */
let revision = 1;
const setup = (servers: McpSetupServer[], more: Partial<McpSetup> = {}): McpSetup => ({
  servers,
  canCheck: true,
  damaged: false,
  unread: null,
  unchecked: null,
  revision: revision++,
  ...more,
});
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
let signInChanged: (p: { id: string; backend: string }) => void = () => {};
const unlisten = vi.fn();
const leave = vi.fn();
beforeEach(() => {
  for (const f of Object.values({ ...ipc, ...health })) f.mockReset();
  leave.mockReset();
  ipc.mcpClose.mockResolvedValue(null);
  unlisten.mockReset();
  ipc.listenMcpSignIn.mockImplementation(async (fn: typeof signInChanged) => {
    signInChanged = fn;
    return unlisten;
  });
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

const mount = async (
  servers: McpSetupServer[],
  backends = ["claude"],
  more: Partial<McpSetup> = {},
) => {
  // the first one of a step: whatever a test made before is newer
  ipc.mcpRead.mockResolvedValue(setup(servers, { revision: 0, ...more }));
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
    await act(async () => sent(setup([server("notes", { there: there("unknown") })])));
    expect(state("notes")).toBe("On the server");
    expect(at("[data-test=server-mcp-check]")!.textContent).toBe("Checking…");
    await act(async () => checked(setup([server("notes", { there: there("needs-auth") })])));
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
    await mount([server("notes", { asks: [ask(false)] }), server("other", { enabled: false })]);
    expect(send().disabled).toBe(true);
    let opened: () => void = () => {};
    ipc.mcpEnter.mockImplementation(() => new Promise<void>((r) => (opened = r)));
    const enter = button("Enter Authorization…")!;
    await press(enter);
    expect(enter.textContent).toBe("Opening…");
    await press(enter);
    // what is sent while it opens would be without it
    await press(tick("other"));
    await press(tick("notes"));
    expect(send().disabled).toBe(true);
    await press(tick("notes"));
    await act(async () => opened());
    expect(ipc.mcpEnter.mock.calls).toEqual([["h1", "claude", "notes", "header.Authorization"]]);
    expect(at("input[type=text], input[type=password]")).toBeNull();
    ipc.mcpView.mockResolvedValue(setup([server("notes", { asks: [ask(true)] })]));
    await act(async () => entryDone());
    expect(button("Replace Authorization…")).toBeDefined();
    expect(send().disabled).toBe(false);
    // one that is not sent asks for nothing
    await press(tick("notes"));
    expect(button("Replace Authorization…")).toBeUndefined();
    ipc.mcpView.mockRejectedValue("This list was closed.");
    await act(async () => entryDone());
    expect(error()).toBe("This list was closed.");
  });

  it("marks what its agent says in a way that can be read wrong, until it was looked at", async () => {
    const args = (known: boolean) => ({
      name: "args",
      label: "the arguments",
      known,
      check: true,
    });
    await mount([server("files", { asks: [args(false)] })]);
    expect([state("files"), send().disabled]).toEqual(["Not certain", true]);
    expect(button("Check the arguments…")).toBeDefined();
    ipc.mcpView.mockResolvedValue(setup([server("files", { asks: [args(true)] })]));
    await act(async () => entryDone());
    expect([state("files"), send().disabled]).toEqual(["", false]);
    expect(button("Replace the arguments…")).toBeDefined();
  });

  it("offers no check where only a chat can tell, and says why one failed", async () => {
    const on = [server("notes", { there: there("unknown") })];
    await mount(on, ["claude"], { canCheck: false });
    expect(at("[data-test=server-mcp-check]")).toBeNull();
    expect(container.textContent).toContain("The next chat on the server shows how they do.");
    ipc.mcpSend.mockResolvedValue(setup(on, { canCheck: false }));
    await press(send());
    expect(ipc.mcpCheck).not.toHaveBeenCalled();

    await act(async () => root.render(null));
    await mount(on);
    ipc.mcpCheck.mockResolvedValue(setup(on, { unchecked: "no answer" }));
    await press(at("[data-test=server-mcp-check]"));
    expect(at("[data-test=server-mcp-unchecked]")!.textContent).toContain("no answer");
    expect(state("notes")).toBe("On the server");
  });

  it("keeps the list of the server without the one of this computer, and lets a damaged one go", async () => {
    const old = server("old", { here: false, enabled: false, there: there("connected") });
    await mount([old], ["claude"], { unread: "Not installed on this computer" });
    expect(at("[data-test=server-mcp-unread]")!.textContent).toContain("Not installed");
    expect(state("old")).toBe("Connected");
    expect(button("Try again")).toBeDefined();
    expect([send().textContent, send().disabled]).toEqual(["Remove all", false]);

    await act(async () => root.render(null));
    await mount([], ["claude"], { damaged: true });
    expect(at("[data-test=server-mcp-damaged]")).not.toBeNull();
    ipc.mcpSend.mockResolvedValue(setup([]));
    await press(button("Remove all"));
    expect(ipc.mcpSend.mock.calls).toEqual([["h1", "claude", []]]);
    expect(at("[data-test=server-mcp-damaged]")).toBeNull();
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
    ipc.mcpSend.mockResolvedValue(setup([server("notes")]));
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

describe("signing in to one", () => {
  type SignIn = NonNullable<McpSetupServer["signIn"]>;
  const notes = (signIn: SignIn | null, more: Partial<McpSetupServer> = {}) =>
    server("notes", { there: there("needs-auth"), signIn, ...more });
  const inRow = (text: string) =>
    [...row("notes").querySelectorAll("button")].find((b) => b.textContent === text);
  const says = () => row("notes").querySelector("[role=status]")?.textContent ?? null;
  const why = () => row("notes").querySelector("[role=alert]")?.textContent ?? null;
  const held = () => {
    let answer: (v: McpSetup) => void = () => {};
    return [new Promise<McpSetup>((r) => (answer = r)), (v: McpSetup) => answer(v)] as const;
  };
  const waiting = setup([notes({ step: "waiting", page: "login.example.test", url: null })]);

  it("waits for the browser after one click, and shows what came of it", async () => {
    const [started, start] = held();
    ipc.mcpSignIn.mockReturnValue(started);
    await mount([notes({ step: "offer" }), server("other", { there: there("failed") })]);
    expect(row("other").querySelector("[data-test=mcp-sign-in]")).toBeNull();
    const button = inRow("Sign in")!;
    await act(async () => {
      button.click();
      button.click();
    });
    expect(says()).toBe("Starting…");
    expect(ipc.mcpSignIn.mock.calls).toEqual([["h1", "claude", "notes"]]);
    await act(async () => start(waiting));
    expect(says()).toBe("Waiting for login.example.test…");
    expect(inRow("Sign in")).toBeUndefined();
    expect(at("[data-test=mcp-sign-in-url]")).toBeNull();

    // the event of another list changes nothing
    ipc.mcpView.mockResolvedValue(setup([notes({ step: "checking" })]));
    await act(async () => signInChanged({ id: "h1", backend: "opencode" }));
    expect(ipc.mcpView).not.toHaveBeenCalled();
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    expect(says()).toBe("Checking…");
    ipc.mcpView.mockResolvedValue(setup([notes({ step: "again" }, { there: there("connected") })]));
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    expect([state("notes"), says()]).toEqual(["Connected", null]);
    expect(inRow("Sign in again")).toBeDefined();
  });

  it("can be cancelled at once, while the server still starts it", async () => {
    const [started, start] = held();
    ipc.mcpSignIn.mockReturnValue(started);
    const offer = setup([notes({ step: "offer" })]);
    ipc.mcpSignInCancel.mockResolvedValue(offer);
    await mount(offer.servers);
    await press(inRow("Sign in"));
    await press(inRow("Cancel"));
    expect(ipc.mcpSignInCancel.mock.calls).toEqual([["h1", "claude", "notes"]]);
    expect(says()).toBeNull();
    // the late answer of the one that was given up
    await act(async () => start(waiting));
    expect(inRow("Sign in")!.disabled).toBe(false);
  });

  it("takes the address when it could not be caught, and says what is wrong with it", async () => {
    const url = "https://login.example.test/authorize?state=s";
    await mount([notes({ step: "waiting", page: "login.example.test", url })]);
    expect(at("[data-test=mcp-sign-in-url]")!.textContent).toBe(url);
    const field = at<HTMLInputElement>("[aria-label='Address the browser ends on']")!;
    const go = () => inRow("Continue")!;
    expect(go().disabled).toBe(true);
    const type = (text: string) =>
      act(async () => {
        const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
        set.call(field, text);
        field.dispatchEvent(new Event("input", { bubbles: true }));
      });
    ipc.mcpSignInAnswer.mockRejectedValueOnce("this is not the address the sign-in ends on");
    await type("http://localhost/?code=c");
    await press(go());
    expect(why()).toBe("this is not the address the sign-in ends on");
    expect([field.value, says()]).toEqual([
      "http://localhost/?code=c",
      "Waiting for login.example.test…",
    ]);
    const done = setup([notes({ step: "again" }, { there: there("connected") })]);
    ipc.mcpSignInAnswer.mockResolvedValueOnce(done);
    await press(go());
    expect(ipc.mcpSignInAnswer).toHaveBeenLastCalledWith(
      "h1",
      "claude",
      "notes",
      "http://localhost/?code=c",
    );
    expect([state("notes"), why()]).toEqual(["Connected", null]);
  });

  const url = "https://login.example.test/authorize?state=s";
  const byHand = () => notes({ step: "waiting", page: "login.example.test", url });
  const field = () => at<HTMLInputElement>("[aria-label='Address the browser ends on']");
  const paste = async (text: string) => {
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(field()!, text);
      field()!.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await press(inRow("Continue"));
  };

  it("forgets what was pasted, and what was wrong with it, with the sign-in it was for", async () => {
    await mount([byHand()]);
    ipc.mcpSignInAnswer.mockRejectedValue("this is not the address the sign-in ends on");
    await paste("http://localhost/?code=c");
    expect(why()).toContain("not the address");
    // the browser ended it after all
    const done = notes({ step: "again" }, { there: there("connected") });
    ipc.mcpView.mockResolvedValueOnce(setup([done]));
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    expect([state("notes"), why()]).toEqual(["Connected", null]);

    ipc.mcpSignIn.mockImplementation(async () => setup([byHand()]));
    await press(inRow("Sign in again"));
    expect(field()!.value).toBe("");
    await paste("http://localhost/?code=d");
    ipc.mcpSignInCancel.mockResolvedValue(setup([notes({ step: "offer" })]));
    await press(inRow("Cancel"));
    await press(inRow("Sign in"));
    expect([field()!.value, why()]).toEqual(["", null]);
  });

  it("says why the answer of the browser was not taken while it waits on", async () => {
    const signInError = "this is not the address the sign-in ends on";
    await mount([
      notes({ step: "waiting", page: "login.example.test", url: null }, { signInError }),
    ]);
    expect([says(), why()]).toEqual(["Waiting for login.example.test…", signInError]);
  });

  it("does not go back to a list that is older than the one it shows", async () => {
    await mount([notes({ step: "offer" })]);
    const older = setup([notes({ step: "checking" })]);
    const newer = setup([notes({ step: "again" }, { there: there("connected") })]);
    const [late, answerLate] = held();
    ipc.mcpView.mockReturnValueOnce(late).mockResolvedValueOnce(newer);
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    expect(state("notes")).toBe("Connected");
    await act(async () => answerLate(older));
    expect([state("notes"), says()]).toEqual(["Connected", null]);

    // the same for the answer of a click
    const stale = setup([notes({ step: "checking" })]);
    ipc.mcpSignIn.mockResolvedValueOnce(
      setup([notes({ step: "waiting", page: "login.example.test", url: null })]),
    );
    const [view, answerView] = held();
    ipc.mcpView.mockReturnValueOnce(view);
    await act(async () => signInChanged({ id: "h1", backend: "claude" }));
    await press(inRow("Sign in again"));
    await act(async () => answerView(stale));
    expect(says()).toBe("Waiting for login.example.test…");
  });

  it("reports a listener that cannot be there or cannot be taken away", async () => {
    ipc.listenMcpSignIn.mockRejectedValueOnce(new Error("no events"));
    await mount([notes({ step: "offer" })]);
    const failed = ["server", "mcp-sign-in listener", expect.any(Error)];
    expect(health.reportOwnerFailure.mock.calls).toEqual([failed]);
    await act(async () => root.render(null));
    expect(health.reportOwnerFailure).toHaveBeenCalledTimes(1);
    await mount([notes({ step: "offer" })]);
    unlisten.mockImplementation(() => {
      throw new Error("gone");
    });
    await act(async () => root.render(null));
    expect(health.reportOwnerFailure.mock.calls).toEqual([failed, failed]);
  });

  it("says why one came to nothing, and stops listening with the step", async () => {
    await mount([notes({ step: "offer" }, { signInError: "this server needs a client id" })]);
    expect(why()).toBe("this server needs a client id");
    expect(inRow("Sign in")).toBeDefined();
    expect(unlisten).not.toHaveBeenCalled();
    await act(async () => root.render(null));
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(ipc.mcpSignInCancel).not.toHaveBeenCalled();
  });
});
