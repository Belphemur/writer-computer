// @vitest-environment jsdom
// A token pasted into the composer is held before sending (ADR 2026-12-02, addendum 3, point 5):
// a bar offers Save as secret, Send anyway or Edit, and nothing is sent until the person chooses.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@/lib/tauri", () => ({
  fuzzySearch: async () => [],
  resolveWikiLinkTarget: vi.fn(),
  recentLogErrors: vi.fn(async () => []),
  openLogFolder: vi.fn(),
}));

import {
  composerView,
  pressKey,
  typeInComposer,
} from "@features/agent/tests/helpers/agent-composer";
import { AgentPane } from "@features/agent/web/components/agent-pane";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const TOKEN = "ghp_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE1";

describe("the composer holds a message that holds a token", () => {
  let container: HTMLElement;
  let root: Root;
  let mock: ReturnType<typeof createMockAgentClient>;
  let send: ReturnType<typeof vi.fn>;
  let steer: ReturnType<typeof vi.fn>;
  let opened: { projectPath: string | null; suggestedName: string | null; value: string }[];
  const $ = (sel: string) => document.querySelector<HTMLElement>(sel);
  const button = (label: string) =>
    [...document.querySelectorAll("button")].find((b) => b.textContent === label)!;
  const flush = async (ms = 0) =>
    act(async () => void (await new Promise((r) => setTimeout(r, ms))));
  const ta = () => composerView(container);
  const draftText = () =>
    useAgentStore.getState().drafts[useAgentStore.getState().activeChatId!]!.text;

  beforeEach(async () => {
    opened = [];
    mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
    send = vi.fn(async () => {});
    steer = vi.fn(async () => {});
    configureAgentRuntimeForTests({
      ...mock,
      send,
      steer,
      listSkills: async () => [],
      openSecretEntryWithValue: async (a: (typeof opened)[number]) => {
        opened.push(a);
      },
    } as unknown as typeof mock);
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({
      chats: {},
      order: [],
      activeChatId: null,
      drafts: {},
      queued: {},
      modes: {},
      notes: {},
      resuming: {},
      skills: {},
      cliCatalog: null,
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
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    act(() => useAgentStore.getState().openPane());
    await act(async () => root.render(<AgentPane />));
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("sends a message without a token at once, with no bar", async () => {
    typeInComposer(ta(), "Please summarise the notes from last Tuesday");
    pressKey(ta(), "Enter");
    await flush(5);
    expect(send).toHaveBeenCalledTimes(1);
    expect($("[data-agent-secret-hold]")).toBeNull();
  });

  it("holds a message with a token: the bar names its kind, shows no value and nothing is sent", async () => {
    typeInComposer(ta(), `my token is ${TOKEN}, please use it`);
    pressKey(ta(), "Enter");
    await flush(5);
    expect(send).not.toHaveBeenCalled();
    const bar = $("[data-agent-secret-hold]")!;
    expect(bar.textContent).toContain("This looks like a GitHub token.");
    expect(bar.textContent).toContain("Nothing is sent until you choose.");
    expect(bar.textContent).not.toContain(TOKEN);
    expect(bar.textContent).not.toContain("ghp_");
    const labels = [...bar.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).toEqual(["Save as secret", "Send anyway", "Edit"]);
    // sending again is held again, never sent
    pressKey(ta(), "Enter");
    await flush(5);
    expect(send).not.toHaveBeenCalled();
  });

  it("holds a private key cut off before its END line, with no Save as secret", async () => {
    typeInComposer(ta(), "key: -----BEGIN OPENSSH PRIVATE KEY----- b3BlbnNzaC1rZXk");
    pressKey(ta(), "Enter");
    await flush(5);
    expect(send).not.toHaveBeenCalled();
    const bar = $("[data-agent-secret-hold]")!;
    expect(bar.textContent).toContain("cut off");
    expect([...bar.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Send anyway",
      "Edit",
    ]);
  });

  it("holds the send-now chord too (Cmd+Enter), and sends it now when told to anyway", async () => {
    typeInComposer(ta(), `use ${TOKEN}`);
    pressKey(ta(), "Enter", { metaKey: true });
    await flush(5);
    expect(steer).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
    expect($("[data-agent-secret-hold]")).not.toBeNull();
    await act(async () => button("Send anyway").click());
    await flush(5);
    // as the person pressed it: into the running turn (a plain send on an idle chat)
    expect(send.mock.calls.length + steer.mock.calls.length).toBe(1);
    expect($("[data-agent-secret-hold]")).toBeNull();
  });

  it("Send anyway sends the message as written", async () => {
    const text = `use ${TOKEN} please`;
    typeInComposer(ta(), text);
    pressKey(ta(), "Enter");
    await flush(5);
    await act(async () => button("Send anyway").click());
    await flush(5);
    expect(send).toHaveBeenCalledTimes(1);
    expect((send.mock.calls[0] as unknown as [{ text: string }])[0].text).toBe(text);
    expect($("[data-agent-secret-hold]")).toBeNull();
  });

  it("Edit drops the bar and keeps the text", async () => {
    typeInComposer(ta(), `use ${TOKEN}`);
    pressKey(ta(), "Enter");
    await flush(5);
    await act(async () => button("Edit").click());
    expect($("[data-agent-secret-hold]")).toBeNull();
    expect(draftText()).toBe(`use ${TOKEN}`);
    expect(send).not.toHaveBeenCalled();
  });

  it("Escape drops the bar too, and typing something else drops it", async () => {
    typeInComposer(ta(), `use ${TOKEN}`);
    pressKey(ta(), "Enter");
    await flush(5);
    pressKey(ta(), "Escape");
    expect($("[data-agent-secret-hold]")).toBeNull();
    pressKey(ta(), "Enter");
    await flush(5);
    expect($("[data-agent-secret-hold]")).not.toBeNull();
    typeInComposer(ta(), "use the key from the settings instead");
    await flush(5);
    expect($("[data-agent-secret-hold]")).toBeNull();
  });

  it("Save as secret hands the value to the entry window and takes it out of the composer", async () => {
    typeInComposer(ta(), `my token is ${TOKEN} thanks`);
    pressKey(ta(), "Enter");
    await flush(5);
    await act(async () => button("Save as secret").click());
    await flush(5);
    expect(opened).toEqual([{ projectPath: null, suggestedName: "GITHUB_TOKEN", value: TOKEN }]);
    expect(draftText()).toBe("my token is thanks");
    expect(draftText()).not.toContain("ghp_");
    expect($("[data-agent-secret-hold]")).toBeNull();
    expect(send).not.toHaveBeenCalled();
  });

  it("keeps the message and says so when the window could not open", async () => {
    configureAgentRuntimeForTests({
      ...mock,
      send,
      listSkills: async () => [],
      openSecretEntryWithValue: async () => {
        throw new Error("no window");
      },
    } as unknown as typeof mock);
    typeInComposer(ta(), `use ${TOKEN}`);
    pressKey(ta(), "Enter");
    await flush(5);
    await act(async () => button("Save as secret").click());
    await flush(5);
    expect(draftText()).toBe(`use ${TOKEN}`);
    expect($("[data-agent-secret-hold]")).not.toBeNull();
  });

  it("with two tokens, one is moved at a time and the next send holds again for the other", async () => {
    const aws = "AKIAIOSFODNN7EXAMPLE";
    typeInComposer(ta(), `${TOKEN} and ${aws}`);
    pressKey(ta(), "Enter");
    await flush(5);
    expect($("[data-agent-secret-hold-text]")?.textContent).toContain("2 things");
    await act(async () => button("Save as secret").click());
    await flush(5);
    expect(draftText()).toBe(`and ${aws}`);
    pressKey(ta(), "Enter");
    await flush(5);
    expect($("[data-agent-secret-hold-text]")?.textContent).toContain("AWS access key");
    expect(send).not.toHaveBeenCalled();
  });
});
