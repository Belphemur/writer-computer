// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({
  search: vi.fn(async (_q: string, _n?: number) => [] as { relative_path: string }[]),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@/lib/tauri", () => ({
  fuzzySearch: (q: string, n?: number) => hoisted.search(q, n),
  resolveWikiLinkTarget: vi.fn(),
  recentLogErrors: vi.fn(async () => []),
  openLogFolder: vi.fn(),
}));

import { AgentPane } from "@features/agent/web/components/agent-pane";
import { placeholder } from "@features/agent/web/components/composer";
import { ErrorCard } from "@features/agent/web/components/error-card";
import { PermissionCard } from "@features/agent/web/components/permission-card";
import { PinnedStack } from "@features/agent/web/components/pinned-stack";
import type { Chat } from "@features/agent/web/hooks/use-agent";
import { FIXTURE_ID, registerFixtureBackend } from "@features/agent/tests/helpers/fixture-backend";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  CHAT_OWNERSHIP_REFUSED_NOTICE,
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import {
  composerText,
  composerView,
  pressKey,
  typeInComposer,
} from "@features/agent/tests/helpers/agent-composer";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { createChat, reduceEvent } from "@features/agent/web/lib/reduce";
import type { AgentEvent } from "@features/agent/web/lib/events";
import type { Block, PermissionView } from "@features/agent/web/lib/transcript";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const g = goldens as unknown as Goldens;
let container: HTMLElement;
let root: Root;
let mock: ReturnType<typeof createMockAgentClient>;
const get = () => useAgentStore.getState();
const chat = () => get().chats[get().activeChatId!]!;
const flush = async (ms = 0) => act(async () => void (await new Promise((r) => setTimeout(r, ms))));
const $ = (sel: string) => document.querySelector<HTMLElement>(sel);
const $$ = (sel: string) => [...document.querySelectorAll<HTMLElement>(sel)];
const button = (name: string | RegExp) =>
  $$("button").find((b) =>
    typeof name === "string"
      ? b.textContent === name || b.getAttribute("aria-label") === name
      : name.test(b.textContent ?? "") || name.test(b.getAttribute("aria-label") ?? ""),
  )!;

const type = (_el: unknown, value: string, caret?: number) =>
  typeInComposer(composerView(container), value, caret);
function key(el: Element, k: string, init: KeyboardEventInit = {}) {
  if (el.hasAttribute("data-agent-composer")) return pressKey(composerView(container), k, init);
  act(
    () =>
      void el.dispatchEvent(
        new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init }),
      ),
  );
}

beforeEach(() => {
  mock = createMockAgentClient({ goldens: g, delayMs: 0 });
  configureAgentRuntimeForTests(mock);
  usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
  useAgentStore.setState({
    chats: {},
    order: [],
    activeChatId: null,
    drafts: {},
    queued: {},
    written: {},
    modes: {},
    view: "chat",
    backend: "tauri",
    binaries: {
      claude: {
        found: true,
        path: "/x",
        version: "1",
        source: "path",
        searched: [],
        authenticated: true,
        account: null,
      },
    },
  });
  hoisted.search.mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function openPane() {
  act(() => get().openPane());
  await act(async () => root.render(<AgentPane />));
}

describe("AgentPane", () => {
  it("is a labelled complementary landmark with tabs, an empty state and a focused composer", async () => {
    await openPane();
    const pane = $("[data-agent-pane]")!;
    expect(pane.getAttribute("role")).toBe("complementary");
    expect(pane.getAttribute("aria-label")).toBe("Agent");
    expect($("[role=tablist]")).not.toBeNull();
    expect($$("[role=tab]")).toHaveLength(1);
    expect($("[data-agent-empty]")).not.toBeNull();
    const ta = $("[data-agent-composer]")!;
    expect($(".cm-placeholder")!.textContent).toBe(
      "Ask anything, @ to add context, / for commands",
    );
    expect(ta.getAttribute("role")).toBe("textbox");
    expect(ta.getAttribute("aria-multiline")).toBe("true");
    expect(ta.getAttribute("aria-label")).toBe("Message the agent");
    expect(document.activeElement).toBe(ta);
  });

  it("shows the read-only placeholder after an ownership refusal", () => {
    const refused = {
      ...createChat("refused"),
      state: "ended" as const,
      ownershipRefused: true,
    };
    expect(placeholder(refused, false)).toBe(CHAT_OWNERSHIP_REFUSED_NOTICE);
  });

  it("renders nothing while closed", async () => {
    await act(async () => root.render(<AgentPane />));
    expect($("[data-agent-pane]")).toBeNull();
  });

  it("typing fills the composer; Enter sends; Shift+Enter does not", async () => {
    await openPane();
    type(null, "Summarize the note I have open");
    const ta = $("[data-agent-composer]")!;
    expect(composerText(composerView(container))).toContain("Summarize");
    key(ta, "Enter", { shiftKey: true });
    expect(chat().turns).toHaveLength(0);
    key(ta, "Enter");
    await flush(5);
    expect(chat().turns).toHaveLength(1);
    expect($("[data-agent-user-turn]")!.textContent).toContain("Summarize the note");
    await act(async () => mock.idle(get().activeChatId!));
    await flush(5);
    expect($("[data-agent-text]")!.textContent!.trim()).toBe("ok");
    expect($("[data-agent-footer]")!.textContent).toMatch(/Worked for/);
  });

  it("opens an @ menu from the search, picks a note into a removable chip", async () => {
    hoisted.search.mockResolvedValue([{ relative_path: "Notes/Plan.md" }]);
    await openPane();
    const ta = $("[data-agent-composer]")!;
    type(ta, "see @pl");
    await flush(5);
    expect(hoisted.search).toHaveBeenCalledWith("pl", 40);
    const options = $$("[role=option]");
    expect(options.map((o) => o.textContent)).toContain("·Plan" + "Notes");
    key(ta, "Enter");
    await flush();
    expect(get().drafts[get().activeChatId!]!.mentions).toEqual([
      { kind: "note", path: "Notes/Plan.md", label: "Plan" },
    ]);
    expect(composerText(composerView(container))).toBe("see @Plan ");
    const chip = $("[data-agent-chip]")!;
    expect(chip.textContent).toContain("Plan");
    act(() => button("Remove Plan").click());
    expect(get().drafts[get().activeChatId!]!.mentions).toEqual([]);
  });

  it("Esc closes the menu first, and does not stop anything", async () => {
    hoisted.search.mockResolvedValue([{ relative_path: "a.md" }]);
    await openPane();
    const ta = $("[data-agent-composer]")!;
    type(ta, "@");
    await flush(5);
    expect($("[role=listbox]")).not.toBeNull();
    key(ta, "Escape");
    expect($("[role=listbox]")).toBeNull();
  });

  it("'/' lists the session's slash commands", async () => {
    await openPane();
    await act(async () => await get().sendMessage("hello"));
    await act(async () => mock.idle(get().activeChatId!));
    await flush(5);
    const ta = $("[data-agent-composer]")!;
    type(ta, "/co");
    expect($$("[role=option]").map((o) => o.textContent)).toEqual(["//compactCommandfrom Claude"]);
  });

  it("the mode chip lists the CLI modes and switches without offering bypass", async () => {
    await openPane();
    act(() => button(/Permission mode: Ask before edit/).click());
    const items = $$("[role=menuitemradio]").map((b) => b.textContent);
    expect(items.some((t) => /bypass/i.test(t ?? ""))).toBe(false);
    expect(items).toHaveLength(5);
    await act(async () => button(/Plan only/).click());
    expect(get().modes[get().activeChatId!]).toBe("plan");
  });

  it("send turns into stop while the agent works; Esc in the composer stops it", async () => {
    await openPane();
    await act(async () => await get().sendMessage("write"));
    await flush(10);
    expect(chat().state).toBe("awaiting-permission");
    expect(button("Stop")).toBeDefined();
    key($("[data-agent-composer]")!, "Escape");
    await flush(10);
    await act(async () => mock.idle(get().activeChatId!));
    await flush(10);
    expect(chat().turns[0]!.status).toBe("interrupted");
    expect($("[data-agent-footer]")!.textContent).toMatch(/Stopped/);
  });

  it("an idle chat with a run going: the Stop button shows, but Esc stops nothing", async () => {
    await openPane();
    const id = get().activeChatId!;
    act(() => get().ingest(id, [{ type: "runs-in-flight", count: 1 }], 1));
    await flush(10);
    expect(chat().state).toBe("idle");
    const cancel = vi.spyOn(mock, "cancel");
    expect(button("Stop")).toBeDefined();
    key($("[data-agent-composer]")!, "Escape");
    await flush(10);
    expect(cancel).not.toHaveBeenCalled();
    // the button still stops the run
    await act(async () => button("Stop").click());
    await flush(10);
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  describe("Cmd+Enter: send now", () => {
    async function running() {
      await openPane();
      await act(async () => await get().sendMessage("write"));
      await flush(10);
      expect(chat().state).toBe("awaiting-permission");
    }

    it("steers the typed text into the running turn; the card says Steer", async () => {
      await running();
      // the permission card owns Cmd+Enter while it shows: use a turn with no card open
      act(() =>
        useAgentStore.setState((s) => {
          const c = s.chats[s.activeChatId!]!;
          const next = { ...c, pendingPermissions: [], state: "running" as const };
          return { chats: { ...s.chats, [c.chatId]: next } };
        }),
      );
      const steer = vi.spyOn(mock, "steer");
      type(null, "use the other one");
      key($("[data-agent-composer]")!, "Enter", { metaKey: true });
      await flush(10);
      expect(steer).toHaveBeenCalledTimes(1);
      expect(get().queued[get().activeChatId!]).toBeUndefined();
      const card = $("[data-agent-steer]")!;
      expect(card.textContent).toContain("Steer");
      expect(card.textContent).toContain("use the other one");
      expect(composerText(composerView(container))).toBe("");
    });

    it("with an empty composer sends the queued message; the chip's Send now does the same", async () => {
      await running();
      await act(async () => await get().sendMessage("queued one"));
      expect($("[data-agent-queued]")!.textContent).toContain("queued one");
      const steer = vi.spyOn(mock, "steer");
      await act(async () => button("Send now").click());
      await flush(10);
      expect(steer).toHaveBeenCalledTimes(1);
      expect($("[data-agent-queued]")).toBeNull();
    });

    it("while a permission card shows, Cmd+Enter still allows once", async () => {
      await running();
      const steer = vi.spyOn(mock, "steer");
      type(null, "typed");
      key($("[data-agent-composer]")!, "Enter", { metaKey: true });
      await flush(10);
      expect(steer).not.toHaveBeenCalled();
      expect(chat().pendingPermissions[0]?.tool).not.toBe("Write");
    });

    it("Cmd+Shift+Enter on a card that cannot save Always allow does nothing", async () => {
      await running();
      const tooLong = {
        type: "addRules" as const,
        behavior: "allow" as const,
        destination: "localSettings" as const,
        proposal: "exact" as const,
        rules: [{ toolName: "Bash", ruleContent: "x".repeat(1500) }],
      };
      act(() =>
        useAgentStore.setState((s) => {
          const c = s.chats[s.activeChatId!]!;
          const pending = c.pendingPermissions.map((p) => ({ ...p, suggestions: [tooLong] }));
          return { chats: { ...s.chats, [c.chatId]: { ...c, pendingPermissions: pending } } };
        }),
      );
      const permission = vi.spyOn(mock, "permission");
      key($("[data-agent-composer]")!, "Enter", { metaKey: true, shiftKey: true });
      await flush(10);
      expect(permission).not.toHaveBeenCalled();
      expect(chat().pendingPermissions).toHaveLength(1);
      // Cmd+Enter still allows once
      key($("[data-agent-composer]")!, "Enter", { metaKey: true });
      await flush(10);
      expect(permission).toHaveBeenCalledTimes(1);
    });

    it("is a plain send while idle, and the send button's tooltip names the shortcut", async () => {
      await openPane();
      type(null, "hello");
      key($("[data-agent-composer]")!, "Enter", { metaKey: true });
      await flush(10);
      expect(chat().turns[0]!.user?.text).toBe("hello");
      expect($("[data-agent-steer]")).toBeNull();
      await act(async () => mock.idle(get().activeChatId!));
      await running();
      type(null, "x");
      // a permission card owns Cmd+Enter: no steer hint while it shows
      expect(button("Queue message").title).toBe("Send");
      expect($("[data-agent-composer]")!.getAttribute("aria-placeholder") ?? "").not.toContain(
        "Cmd+Enter",
      );
      act(() =>
        useAgentStore.setState((st) => {
          const c = st.chats[st.activeChatId!]!;
          return {
            chats: {
              ...st.chats,
              [c.chatId]: { ...c, pendingPermissions: [], state: "running" as const },
            },
          };
        }),
      );
      expect(button("Queue message").title).toContain("Cmd+Enter");
    });
  });

  describe("Enter while a turn runs", () => {
    async function running() {
      await openPane();
      await act(async () => await get().sendMessage("write"));
      await flush(10);
      expect(chat().state).toBe("awaiting-permission");
    }

    it("a second Enter shows the merged text in the chip, wrapped rather than cut to one line", async () => {
      await running();
      for (const text of ["first long message", "second one"]) {
        type(null, text);
        key($("[data-agent-composer]")!, "Enter");
        await flush(10);
      }
      const chip = $("[data-agent-queued]")!;
      expect(chip.textContent).toContain("first long message");
      expect(chip.textContent).toContain("second one");
      expect(chip.querySelector(".truncate")).toBeNull();
    });

    it("writes the line to the CLI and shows the Queued chip; the receipt turns it into a card with no Steer mark", async () => {
      await running();
      const queue = vi.spyOn(mock, "queue");
      type(null, "also the tagged ones");
      key($("[data-agent-composer]")!, "Enter");
      await flush(10);
      expect(queue).toHaveBeenCalledTimes(1);
      expect($("[data-agent-queued]")!.textContent).toContain("also the tagged ones");
      expect(composerText(composerView(container))).toBe("");
      const id = get().activeChatId!;
      const chipId = get().queued[id]!.id!;
      act(() => get().ingest(id, [{ type: "message-received", messageId: chipId }], 5));
      expect($("[data-agent-queued]")).toBeNull();
      const cards = $$("[data-agent-user-turn]").map((c) => c.textContent ?? "");
      expect(cards.some((t) => t.includes("also the tagged ones") && !t.includes("Steer"))).toBe(
        true,
      );
      expect($("[data-agent-steer]")).toBeNull();
    });

    it("Esc on the composer takes a waiting message back and never stops the turn", async () => {
      await running();
      const unqueue = vi.spyOn(mock, "unqueue");
      type(null, "never mind");
      key($("[data-agent-composer]")!, "Enter");
      await flush(10);
      expect($("[data-agent-queued]")).not.toBeNull();
      key($("[data-agent-composer]")!, "Escape");
      await flush(10);
      expect(unqueue).toHaveBeenCalledTimes(1);
      expect($("[data-agent-queued]")).toBeNull();
      expect(chat().state).toBe("awaiting-permission");
    });

    it("the chip's x takes it back the same way", async () => {
      await running();
      const unqueue = vi.spyOn(mock, "unqueue");
      type(null, "never mind");
      key($("[data-agent-composer]")!, "Enter");
      await flush(10);
      await act(async () => button("Remove queued message").click());
      await flush(10);
      expect(unqueue).toHaveBeenCalledTimes(1);
      expect($("[data-agent-queued]")).toBeNull();
    });

    it("the hint says the message lands at the next step", async () => {
      await running();
      type(null, "x");
      act(() =>
        useAgentStore.setState((st) => {
          const c = st.chats[st.activeChatId!]!;
          return {
            chats: {
              ...st.chats,
              [c.chatId]: { ...c, pendingPermissions: [], state: "running" as const },
            },
          };
        }),
      );
      expect($("[data-agent-composer]")!.getAttribute("aria-placeholder") ?? "").toContain(
        "Enter sends at the next step",
      );
      expect(button("Queue message").title).toContain("Enter sends at the next step");
    });
  });

  it("disables the composer for a blocking error and shows the fix", async () => {
    await openPane();
    act(() =>
      useAgentStore.setState((s) => {
        const c = s.chats[s.activeChatId!]!;
        return {
          chats: {
            ...s.chats,
            [c.chatId]: {
              ...c,
              state: "error",
              error: { kind: "binary-not-found", message: "x", retryable: false, at: 0 },
            },
          },
        };
      }),
    );
    expect($("[data-agent-composer]")!.getAttribute("contenteditable")).toBe("false");
    expect($("[data-agent-error=binary-not-found]")!.textContent).toContain("Choose binary");
  });

  it("an ended chat keeps a usable composer: the next message resumes it", async () => {
    await openPane();
    act(() =>
      useAgentStore.setState((s) => {
        const c = s.chats[s.activeChatId!]!;
        return { chats: { ...s.chats, [c.chatId]: { ...c, state: "ended" } } };
      }),
    );
    expect($("[data-agent-composer]")!.getAttribute("contenteditable")).not.toBe("false");
    expect($(".cm-placeholder")!.textContent).not.toContain("ended");
  });

  it("an auth error asks to sign in with /login and offers Retry", async () => {
    await openPane();
    act(() =>
      useAgentStore.setState((s) => {
        const c = s.chats[s.activeChatId!]!;
        return {
          chats: {
            ...s.chats,
            [c.chatId]: {
              ...c,
              state: "error",
              error: { kind: "auth", message: "Not logged in", retryable: false, at: 0 },
            },
          },
        };
      }),
    );
    const card = $("[data-agent-error=auth]")!;
    expect(card.textContent).toContain("Sign in required");
    expect(card.textContent).toContain("/login");
    expect(card.textContent).toContain("Copy command");
    expect(card.textContent).toContain("Retry");
  });

  it("tab keys: arrows move focus, Cmd+Shift+N opens a chat, the close button closes", async () => {
    await openPane();
    act(() => void get().newChat());
    expect($$("[role=tab]")).toHaveLength(2);
    const [first, second] = $$("[role=tab]");
    expect(second!.getAttribute("aria-selected")).toBe("true");
    key(second!, "ArrowLeft");
    expect($$("[role=tab]")[0]!.getAttribute("aria-selected")).toBe("true");
    key($("[data-agent-composer]")!, "N", { metaKey: true, shiftKey: true });
    expect($$("[role=tab]")).toHaveLength(3);
    expect(first).toBeDefined();
  });
});

const REQ: PermissionView = {
  requestId: "r1",
  toolCallId: "t1",
  tool: "Bash",
  displayName: "Bash",
  input: { command: "python3 -c 'print(1)'", description: "Run" },
  description: "Run",
  decisionReason: "This command requires approval",
  suggestions: [
    {
      type: "addRules",
      behavior: "allow",
      destination: "localSettings",
      rules: [{ toolName: "Bash", ruleContent: "python3 -c 'print(1)'" }],
    },
  ],
};

// An answer the store could not take (a refusal of "Always allow") is the card's own error: Retry
// would send the turn's message again, so it is never offered, and the error ends with its card.
describe("ErrorCard Retry", () => {
  const withError = (answering: boolean, state: Chat["state"] = "idle"): Chat => ({
    ...createChat("c"),
    state,
    error: {
      kind: "unknown",
      message: "Too long to save",
      retryable: !answering,
      ...(answering ? { answering: "r1" } : {}),
      at: 0,
    },
  });
  it("is not offered for an answer that could not be saved, in any state", async () => {
    await act(async () => root.render(<ErrorCard chat={withError(false)} />));
    expect(button("Retry")).toBeDefined();
    for (const state of ["idle", "awaiting-permission"] as const) {
      await act(async () => root.render(<ErrorCard chat={withError(true, state)} />));
      expect($("[data-agent-error]")!.textContent).toContain("Too long to save");
      expect(button("Retry")).toBeUndefined();
    }
  });
  it("a refused answer is that error, and it goes with the card and the turn", async () => {
    configureAgentRuntimeForTests({
      ...mock,
      permission: async () => {
        throw "Too long to always allow";
      },
    } as typeof mock);
    useAgentStore.setState({ activeChatId: "c" });
    const open = (ids: string[]): Chat => ({
      ...createChat("c"),
      pendingPermissions: ids.map((id) => ({ ...REQ, requestId: id })),
    });
    useAgentStore.setState({ chats: { c: open(["r1", "r2"]) } });
    await useAgentStore.getState().decidePermission("r1", "allow", "project");
    const refused = useAgentStore.getState().chats.c!.error!;
    expect(refused).toMatchObject({ message: "Too long to always allow", answering: "r1" });
    expect(refused.retryable).toBe(false);
    expect(refused.answering).toBe("r1");
    // another card resolving does not take the failed card's explanation away
    const other1 = reduceEvent(
      { ...open(["r1", "r2"]), error: refused },
      { type: "permission-resolved", requestId: "r2", resolution: "allowed" } as AgentEvent,
      1,
    );
    expect(other1.error).toEqual(refused);
    // a rejection that arrives after its card is gone leaves nothing behind
    useAgentStore.setState({ chats: { c: open(["r2"]) } });
    await useAgentStore.getState().decidePermission("r1", "allow", "project");
    expect(useAgentStore.getState().chats.c!.error).toBeNull();
    // the card resolves (answered again, or by the turn): the error is gone
    const resolved = reduceEvent(
      { ...open(["r1"]), error: refused },
      { type: "permission-resolved", requestId: "r1", resolution: "allowed" } as AgentEvent,
      1,
    );
    expect(resolved.error).toBeNull();
    // and a turn that ends first takes it too
    const finished = reduceEvent(
      { ...createChat("c"), error: refused },
      {
        type: "turn-finished",
        reason: "completed",
        durationMs: 1,
        isError: false,
        errors: [],
      } as AgentEvent,
      1,
    );
    expect(finished.error).toBeNull();
    // an ordinary error stays
    const { answering: _answering, ...other } = { ...refused, retryable: true };
    expect(
      reduceEvent(
        { ...createChat("c"), error: other },
        { type: "permission-resolved", requestId: "r1", resolution: "allowed" } as AgentEvent,
        1,
      ).error,
    ).toEqual(other);
  });
});

describe("PermissionCard", () => {
  let decided: unknown[][];
  beforeEach(() => {
    decided = [];
    configureAgentRuntimeForTests({
      ...mock,
      permission: async (a) =>
        void decided.push(
          a.rules
            ? [a.decision, a.persist, a.requestId, a.rules]
            : [a.decision, a.persist, a.requestId],
        ),
    } as typeof mock);
    useAgentStore.setState({ activeChatId: "c" });
  });
  const mount = async (req = REQ, more = 0) =>
    act(async () => root.render(<PermissionCard request={req} more={more} />));

  it("announces itself, names the command and the type, and offers three choices", async () => {
    await mount(REQ, 2);
    const card = $("[data-agent-permission]")!;
    expect(card.getAttribute("role")).toBe("alert");
    expect(card.textContent).toContain("Permission required");
    expect(card.textContent).toContain("The agent wants to run Bash: python3 -c 'print(1)'");
    expect(card.textContent).toContain("Type: Run a command");
    expect(card.textContent).toContain("+2 more");
    expect(button("Allow once")).toBeDefined();
    expect(button("Always allow")).toBeDefined();
    expect(button("Deny")).toBeDefined();
  });

  it("offers no Always allow for a command too long to save, and presses nothing", async () => {
    const long = {
      ...REQ,
      suggestions: [
        {
          type: "addRules" as const,
          behavior: "allow" as const,
          destination: "localSettings" as const,
          proposal: "exact" as const,
          rules: [{ toolName: "Bash", ruleContent: "x".repeat(1500) }],
        },
      ],
    };
    await mount(long);
    const always = button("Always allow") as HTMLButtonElement;
    expect(always.disabled).toBe(true);
    expect($("[data-agent-permission]")!.textContent).toContain("Too long to always allow.");
    // no other choice here, so no arrow over an empty menu, and the hint names no choice
    expect(button("More always-allow choices")).toBeUndefined();
    expect($("[data-agent-permission]")!.textContent).not.toContain("this chat");
    await act(async () => always.click());
    expect(decided).toEqual([]);
    // an ordinary command keeps it, with no hint
    await mount();
    expect((button("Always allow") as HTMLButtonElement).disabled).toBe(false);
    expect($("[data-agent-permission]")!.textContent).not.toContain("Too long");
  });

  // ADR 2026-12-16: a Writer tool's card reads as before the registry described its rows
  it("a Writer tool's card reads as it did: its use, its argument and its type", async () => {
    const writer = (tool: string, input: Record<string, string>) => ({
      ...REQ,
      tool: `mcp__writer__${tool}`,
      displayName: null,
      input,
      suggestions: [],
    });
    await mount(writer("delete", { path: "Plan.md" }));
    let card = $("[data-agent-permission]")!;
    expect(card.textContent).toContain("The agent wants to use mcp__writer__delete: Plan.md");
    expect(card.textContent).toContain("Type: Other");
    expect($("[data-agent-permission-shell-warning]")).toBeNull();
    await mount(writer("base_create", { file: "Tasks.base", content: "x" }));
    card = $("[data-agent-permission]")!;
    expect(card.textContent).toContain(
      "The agent wants to use mcp__writer__base_create: Tasks.base",
    );
    expect(card.textContent).toContain("Type: Search");
  });

  it("a shell request says what approving it means; the backend adds its own sentence", async () => {
    await mount();
    const warning = () => $("[data-agent-permission-shell-warning]")?.textContent;
    expect(warning()).toBe("Runs with your full account rights.");
    await act(async () =>
      root.render(<PermissionCard request={REQ} more={0} shellNote="It reaches the server." />),
    );
    expect(warning()).toBe("Runs with your full account rights. It reaches the server.");
    // not a shell command (a read, or stopping one: the same kind, another role): no warning
    await mount({ ...REQ, tool: "Read", input: { file_path: "a.md" } });
    expect(warning()).toBeUndefined();
    await mount({ ...REQ, tool: "KillShell", input: { shell_id: "s1" } });
    expect(warning()).toBeUndefined();
  });

  it("the card of a chat takes the sentence of that chat's backend, and Claude's has none", async () => {
    const unregister = registerFixtureBackend({ shellNote: "It reaches the fixture server." });
    try {
      const chat = (backendId: string) =>
        ({ chatId: "c1", turns: [], pendingPermissions: [REQ], backendId }) as unknown as Chat;
      const warning = () => $("[data-agent-permission-shell-warning]")?.textContent;
      await act(async () =>
        root.render(<PinnedStack chat={chat(FIXTURE_ID)} queued={undefined} />),
      );
      expect(warning()).toBe("Runs with your full account rights. It reaches the fixture server.");
      await act(async () => root.render(<PinnedStack chat={chat("claude")} queued={undefined} />));
      expect(warning()).toBe("Runs with your full account rights.");
    } finally {
      unregister();
    }
  });

  it("buttons answer: allow once, always (project), deny", async () => {
    await mount();
    await act(async () => button("Allow once").click());
    await act(async () => button("Always allow").click());
    await act(async () => button("Deny").click());
    expect(decided).toEqual([
      ["allow", undefined, "r1"],
      ["allow", "project", "r1", ["Bash(python3 -c 'print(1)')"]],
      ["deny", undefined, "r1"],
    ]);
  });

  it("the split menu lists only what the CLI suggested, with the rule text", async () => {
    await mount();
    act(() => button("More always-allow choices").click());
    const items = $$("[role=menuitem]");
    expect(items.map((i) => i.textContent)).toEqual([
      "In this projectBash(python3 -c 'print(1)')",
      "For this chatBash(python3 -c 'print(1)')",
    ]);
    await act(async () => items[1]!.click());
    expect(decided).toEqual([["allow", "session", "r1", ["Bash(python3 -c 'print(1)')"]]]);
  });

  describe("Writer's Bash proposal", () => {
    const proposed: PermissionView = {
      ...REQ,
      input: { command: "git status && git diff" },
      suggestions: [
        {
          type: "addRules",
          behavior: "allow",
          proposal: "prefix",
          rules: [
            { toolName: "Bash", ruleContent: "git status:*" },
            { toolName: "Bash", ruleContent: "git diff:*" },
          ],
        },
        {
          type: "addRules",
          behavior: "allow",
          proposal: "exact",
          rules: [{ toolName: "Bash", ruleContent: "git status && git diff" }],
        },
      ],
    };
    const chips = () => $$("[data-agent-permission-rule]");
    const box = (i: number) => chips()[i]!.querySelector<HTMLInputElement>("input")!;

    it("shows the proposed rules as ticked chips", async () => {
      await mount(proposed);
      expect(chips().map((c) => c.textContent)).toEqual(["git status:*", "git diff:*"]);
      expect(chips().every((c) => c.querySelector("input")!.checked)).toBe(true);
    });

    it("Always allow saves every ticked rule in the project", async () => {
      await mount(proposed);
      await act(async () => button("Always allow").click());
      expect(decided).toEqual([["allow", "project", "r1", ["git status:*", "git diff:*"]]]);
    });

    it("an unticked rule is left out, for the project and for the chat", async () => {
      await mount(proposed);
      await act(async () => box(0).click());
      expect(box(0).checked).toBe(false);
      await act(async () => button("Always allow").click());
      act(() => button("More always-allow choices").click());
      await act(async () => $$("[role=menuitem]")[1]!.click());
      expect(decided).toEqual([
        ["allow", "project", "r1", ["git diff:*"]],
        ["allow", "session", "r1", ["git diff:*"]],
      ]);
    });

    it("at least one rule stays ticked", async () => {
      await mount(proposed);
      await act(async () => box(0).click());
      expect(box(1).disabled).toBe(true);
      await act(async () => box(0).click()); // ticked again
      expect(box(1).disabled).toBe(false);
    });

    it("This exact command saves the whole command alone", async () => {
      await mount(proposed);
      act(() => button("More always-allow choices").click());
      const items = $$("[role=menuitem]");
      expect(items.map((i) => i.textContent)).toEqual([
        "In this projectBash(git status:*), Bash(git diff:*)",
        "For this chatBash(git status:*), Bash(git diff:*)",
        "This exact commandBash(git status && git diff)",
      ]);
      await act(async () => items[2]!.click());
      expect(decided).toEqual([["allow", "project", "r1", ["git status && git diff"]]]);
    });

    it("when no prefix rule is safe only the exact command is offered", async () => {
      await mount({ ...proposed, suggestions: [proposed.suggestions[1]!] });
      expect(chips()).toHaveLength(0);
      act(() => button("More always-allow choices").click());
      expect($$("[role=menuitem]").map((i) => i.textContent)).toEqual([
        "This exact commandBash(git status && git diff)",
      ]);
      await act(async () => button("Always allow").click());
      expect(decided).toEqual([["allow", "project", "r1", ["git status && git diff"]]]);
    });

    it("Enter still allows once, with a rule focused", async () => {
      await mount(proposed);
      key(box(0), "Enter");
      await flush();
      expect(decided).toEqual([["allow", undefined, "r1"]]);
    });
  });

  it("no Always allow when the CLI sent no suggestion", async () => {
    await mount({ ...REQ, suggestions: [] });
    expect($$("button").some((b) => b.textContent === "Always allow")).toBe(false);
  });

  it("keyboard only: Enter allows once and Esc denies, from the card", async () => {
    await mount();
    const card = $("[data-agent-permission]")!;
    key(card, "Enter");
    key(card, "Escape");
    await flush();
    expect(decided).toEqual([
      ["allow", undefined, "r1"],
      ["deny", undefined, "r1"],
    ]);
  });

  it("Enter on a focused button keeps its own meaning (Deny stays Deny)", async () => {
    await mount();
    const deny = button("Deny");
    key(deny, "Enter"); // the browser turns this into a click on the button; the card must not allow
    expect(decided).toEqual([]);
  });

  it("says which sub-agent asks, and nothing for the main agent", async () => {
    await mount();
    expect($("[data-agent-permission-by]")).toBeNull();
    await mount({ ...REQ, by: "worker" });
    expect($("[data-agent-permission-by]")!.textContent).toBe("asked by worker");
  });

  it("Show details reveals the reason and the full input", async () => {
    await mount();
    expect($("pre")).toBeNull();
    act(() => button("Show details").click());
    expect($("[data-agent-permission]")!.textContent).toContain("This command requires approval");
    expect($("pre")!.textContent).toContain("python3 -c 'print(1)'");
  });

  it("Edit/Write requests preview the content", async () => {
    await mount({
      ...REQ,
      tool: "Write",
      input: { file_path: "a.md", content: "hello" },
      suggestions: [{ type: "setMode", mode: "acceptEdits", destination: "session" }],
    });
    expect($("[data-agent-permission]")!.textContent).toContain("The agent wants to write a.md");
    act(() => button("Show details").click());
    expect($$("pre").map((p) => p.textContent)).toContain("hello");
    act(() => button("More always-allow choices").click());
    expect($$("[role=menuitem]")[0]!.textContent).toBe("Auto-edit files this chat");
  });
});

describe("transcript timeline", () => {
  it("groups tool rows, expands a row to input and output, and announces only final text", async () => {
    await openPane();
    await act(async () => await get().sendMessage("read my notes"));
    await act(async () => mock.idle(get().activeChatId!));
    await flush(5);
    const group = $("[data-agent-group] button[aria-expanded]")!;
    expect(group.getAttribute("aria-expanded")).toBe("false"); // collapsed once the turn finished
    act(() => group.click());
    expect(group.getAttribute("aria-expanded")).toBe("true");
    const row = $("[data-agent-tool] button")!;
    expect(row.getAttribute("aria-expanded")).toBe("false");
    act(() => row.click());
    expect($("[data-agent-tool] pre")).not.toBeNull();
    expect($("[role=log]")!.getAttribute("aria-live")).toBe("off");
    expect($("[data-agent-live]")!.getAttribute("aria-live")).toBe("polite");
    expect($("[data-agent-live]")!.textContent).toBe(
      chat()
        .turns[0]!.blocks.filter((b: Block) => b.kind === "text")
        .map((b: Block) => (b as { text: string }).text)
        .pop(),
    );
  });

  it("while a card is pending the group stays open and the row says it waits", async () => {
    await openPane();
    await act(async () => await get().sendMessage("write"));
    await flush(10);
    expect($("[data-agent-tool]")!.getAttribute("data-status")).toBe("waiting");
    expect($("[data-agent-tool]")!.textContent).toContain("Waiting for permission");
    expect($("[data-agent-permission]")).not.toBeNull();
    // the card precedes the composer in DOM order, so Tab from the composer's start reaches it
    const pos = $("[data-agent-permission]")!.compareDocumentPosition($("[data-agent-composer]")!);
    expect(pos & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(document.activeElement).toBe($("[data-agent-composer]"));
    await act(async () => get().stop());
    await act(async () => mock.idle(get().activeChatId!));
  });

  describe("composer pills", () => {
    const draft = () => get().drafts[get().activeChatId!]!;
    const pills = () => $$("[data-agent-composer] .agent-pill");
    async function pickPlanInMiddle() {
      hoisted.search.mockResolvedValue([{ relative_path: "Notes/Plan.md" }]);
      await openPane();
      type(null, "see @pl and more", 7);
      await flush(5);
      expect($$("[role=option]")).not.toHaveLength(0); // the menu opens from a caret inside text
      key($("[data-agent-composer]")!, "Enter");
      await flush();
    }

    it("a pick replaces the token under the caret with a pill, text stays the token", async () => {
      await pickPlanInMiddle();
      expect(composerText(composerView(container))).toBe("see @Plan and more");
      expect(pills().map((p) => p.textContent)).toEqual(["Plan"]);
      expect(pills()[0]!.getAttribute("aria-label")).toBe("Note: Plan");
      expect(draft().mentions).toEqual([{ kind: "note", path: "Notes/Plan.md", label: "Plan" }]);
    });

    it("Backspace removes the whole pill and detaches its chip; undo brings both back", async () => {
      await pickPlanInMiddle();
      const view = composerView(container);
      act(() => view.dispatch({ selection: { anchor: "see @Plan".length } }));
      key($("[data-agent-composer]")!, "Backspace");
      await flush();
      expect(composerText(view)).toBe("see  and more");
      expect(pills()).toHaveLength(0);
      expect(draft().mentions).toEqual([]);
      expect($("[data-agent-chip]")).toBeNull();
      key($("[data-agent-composer]")!, "z", { ctrlKey: true }); // Mod+Z (Ctrl under jsdom)
      await flush();
      expect(composerText(view)).toBe("see @Plan and more");
      expect(pills()).toHaveLength(1);
      expect(draft().mentions).toHaveLength(1);
      expect($("[data-agent-chip]")!.textContent).toContain("Plan");
    });

    it("Cmd+Z right after a pick restores the typed token", async () => {
      await pickPlanInMiddle();
      key($("[data-agent-composer]")!, "z", { ctrlKey: true });
      await flush(5);
      expect(composerText(composerView(container))).toBe("see @pl and more");
      expect(pills()).toHaveLength(0);
      expect(draft().mentions).toEqual([]);
    });

    it("a token with no attached note is a muted pill once the caret leaves it", async () => {
      await openPane();
      type(null, "see @Ghost");
      expect(pills()).toHaveLength(0);
      act(() => composerView(container).dispatch({ selection: { anchor: 0 } }));
      expect(pills().map((p) => [p.textContent, p.dataset.resolved])).toEqual([["Ghost", "false"]]);
      expect($("[data-agent-unattached-hint]")).not.toBeNull();
    });

    it("Shift+Enter keeps typing on a new line and sends nothing", async () => {
      await openPane();
      type(null, "one");
      key($("[data-agent-composer]")!, "Enter", { shiftKey: true });
      expect(composerText(composerView(container))).toBe("one\n");
      expect(chat().turns).toHaveLength(0);
    });
  });
});
