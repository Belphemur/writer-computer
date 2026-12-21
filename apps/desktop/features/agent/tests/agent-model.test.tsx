// @vitest-environment jsdom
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

import { AgentPane } from "@features/agent/web/components/agent-pane";
import { reduceEvent } from "@features/agent/web/lib/reduce";
import { loadBackendModels, resetBackendModelsForTests } from "@/lib/features/agent-backends";
import { backendById } from "@features/agent/web/lib/backends";
import { reportedMatches, shortModelName } from "@features/agent/web/lib/model-label";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import { useSettingsStore } from "@/stores/settings-store";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { serveClaudeModels } from "@features/agent/tests/helpers/claude-models";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("model labels", () => {
  it("shortens ids and compares aliases with the reported model", () => {
    expect(shortModelName(null, "claude")).toBe("Default");
    // no list known yet: the id made readable, and no mismatch claimed
    expect(shortModelName("opus", "claude")).toBe("Opus");
    expect(shortModelName("claude-opus-5-5", "claude")).toBe("Opus 5.5");
    expect(shortModelName("claude-fable-6-0-20270101", "claude")).toBe("Fable 6.0");
    expect(shortModelName("my/custom", "claude")).toBe("my/custom");
    expect(reportedMatches("opus", "claude-haiku-5-5", "claude")).toBe(true);
    expect(reportedMatches(null, "claude-haiku-5-5", "claude")).toBe(true);
  });

  it("names and compares models by Claude's own list once it is known", async () => {
    serveClaudeModels();
    await loadBackendModels(backendById("claude")!);
    // the list's own names, for an alias and for the id it resolves to
    expect(shortModelName("opus", "claude")).toBe("Opus 5.5");
    expect(shortModelName("claude-fable-5-2", "claude")).toBe("Fable 5.2");
    expect(shortModelName("claude-haiku-4-5-20251001", "claude")).toBe("Haiku 4.5");
    expect(shortModelName("my/custom", "claude")).toBe("my/custom");
    // an alias covers the id it resolves to, and nothing that merely contains its name
    expect(reportedMatches("opus", "claude-opus-5-5", "claude")).toBe(true);
    expect(reportedMatches("opus", "claude-opus-5-5[1m]", "claude")).toBe(true);
    expect(reportedMatches("opus", "claude-haiku-5-5", "claude")).toBe(false);
    expect(reportedMatches("opus", "claude-opus-4-1", "claude")).toBe(false);
    expect(reportedMatches("haiku", "claude-haiku-4-5-20251001", "claude")).toBe(false);
    expect(reportedMatches("claude-sonnet-5-5", "claude-sonnet-5-5", "claude")).toBe(true);
    expect(reportedMatches("default", "claude-fable-5-2", "claude")).toBe(true);
    expect(reportedMatches(null, "claude-haiku-5-5", "claude")).toBe(true);
    resetBackendModelsForTests();
  });
});

describe("model labels by backend", () => {
  it("name and compare by the list of the chat's own backend", async () => {
    serveClaudeModels();
    await loadBackendModels(backendById("claude")!);
    expect(shortModelName("opus", "claude")).toBe("Opus 5.5");
    // another backend has no list known: its ids are only made readable, and nothing is compared
    expect(shortModelName("opus", "opencode")).toBe("Opus");
    expect(reportedMatches("opus", "claude-haiku-5-5", "claude")).toBe(false);
    expect(reportedMatches("opus", "claude-haiku-5-5", "opencode")).toBe(true);
    resetBackendModelsForTests();
  });
});

describe("the model chip with no list kept (first launch after the update)", () => {
  let container: HTMLElement;
  let root: Root;
  const flush = async (ms = 0) =>
    act(async () => void (await new Promise((r) => setTimeout(r, ms))));
  const mount = async () => {
    root = createRoot(container);
    await act(async () => root.render(<AgentPane />));
    await flush();
  };
  beforeEach(async () => {
    const mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
    configureAgentRuntimeForTests(mock);
    useSettingsStore.setState({ settings: {}, setSetting: vi.fn(async () => {}) } as never);
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({
      chats: {},
      order: [],
      activeChatId: null,
      drafts: {},
      queued: {},
      modes: {},
      chatModels: {},
      modelPending: {},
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
    act(() => useAgentStore.getState().openPane());
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("asks the CLI once, and keeps the list it gets", async () => {
    const served = serveClaudeModels({ kept: null });
    await mount();
    expect(served.asked).toHaveBeenCalledTimes(1);
    act(() => root.unmount());
    await mount();
    expect(served.asked).toHaveBeenCalledTimes(1);
    act(() => document.querySelector<HTMLElement>("[data-agent-model-chip]")!.click());
    expect(document.body.textContent).toContain("Opus 5.5");
  });

  it("after a failure it is never asked again by the chip: Default and the custom models stay", async () => {
    const served = serveClaudeModels({
      kept: null,
      listed: new Error("the program did not answer"),
    });
    useSettingsStore.setState({
      settings: { "agent.claude.custom-models": ["my-model"] },
    } as never);
    await mount();
    expect(served.asked).toHaveBeenCalledTimes(1);
    for (let i = 0; i < 3; i++) {
      act(() => root.unmount());
      await mount();
    }
    expect(served.asked).toHaveBeenCalledTimes(1);
    act(() => document.querySelector<HTMLElement>("[data-agent-model-chip]")!.click());
    const labels = [...document.querySelectorAll("[role=menuitemradio]")].map(
      (b) => b.textContent ?? "",
    );
    expect(labels.some((l) => l.includes("Default"))).toBe(true);
    expect(labels.some((l) => l.includes("my-model"))).toBe(true);
    expect(labels.some((l) => l.includes("Opus"))).toBe(false);
  });
});

describe("the model chip", () => {
  let container: HTMLElement;
  let root: Root;
  let setModel: ReturnType<typeof vi.fn>;
  let start: ReturnType<typeof vi.fn>;
  let setSetting: ReturnType<typeof vi.fn>;
  let served: ReturnType<typeof serveClaudeModels>;
  const $ = (sel: string) => document.querySelector<HTMLElement>(sel);
  const $$ = (sel: string) => [...document.querySelectorAll<HTMLElement>(sel)];
  const flush = async (ms = 0) =>
    act(async () => void (await new Promise((r) => setTimeout(r, ms))));
  const key = (el: Element, k: string) =>
    act(
      () =>
        void el.dispatchEvent(
          new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }),
        ),
    );
  const chip = () => $("[data-agent-model-chip]")!;
  const chatId = () => useAgentStore.getState().activeChatId!;
  const choose = async (label: RegExp) => {
    act(() => chip().click());
    const item = $$("[role=menuitemradio]").find((b) =>
      label.test((b.textContent ?? "").replace("✓ ", "")),
    )!;
    act(() => item.click());
    await flush();
  };
  const sendHello = async () => {
    await act(async () => await useAgentStore.getState().sendMessage("hello"));
    await flush(20);
  };

  beforeEach(async () => {
    served = serveClaudeModels();
    const mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
    setModel = vi.fn(async () => {});
    start = vi.fn(mock.start);
    setSetting = vi.fn(async () => {});
    configureAgentRuntimeForTests({ ...mock, setModel, start } as typeof mock);
    useSettingsStore.setState({ settings: {}, setSetting } as never);
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({
      chats: {},
      order: [],
      activeChatId: null,
      drafts: {},
      queued: {},
      modes: {},
      chatModels: {},
      modelPending: {},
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
    await flush(); // the list loads
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("shows Default and lists the enabled models, the current one checked", () => {
    expect(chip().textContent).toContain("Default");
    act(() => chip().click());
    const labels = $$("[role=menuitemradio]").map((b) => b.textContent);
    expect(labels.some((l) => l!.includes("Opus"))).toBe(true);
    expect($("[role=menuitemradio][aria-checked=true]")!.textContent).toContain("Default");
  });

  it("reads the list Writer kept and never runs the CLI for the chip", async () => {
    expect(served.known).toHaveBeenCalled();
    expect(served.asked).not.toHaveBeenCalled();
    // opening the menu, another chat's chip and a new mount ask nothing either
    act(() => chip().click());
    act(() => root.unmount());
    root = createRoot(container);
    await act(async () => root.render(<AgentPane />));
    await flush();
    expect(chip()).not.toBeNull();
    expect(served.asked).not.toHaveBeenCalled();
  });

  it("switching a model off in settings updates the open menu at once", () => {
    act(() => chip().click());
    const labels = () => $$("[role=menuitemradio]").map((b) => b.textContent ?? "");
    const switchedOff = (list: string[]) =>
      act(() =>
        useSettingsStore.setState({ settings: { "agent.claude.disabled-models": list } } as never),
      );
    expect(labels().some((l) => l.includes("Opus"))).toBe(true);
    switchedOff(["opus"]);
    expect(labels().some((l) => l.includes("Opus"))).toBe(false);
    switchedOff([]);
    expect(labels().some((l) => l.includes("Opus"))).toBe(true);
  });

  it("says off only of the model it names, not of a default the chat does not run", () => {
    // after a restart the chat has no own choice: the request is the default model (off here),
    // while the chat still reports the model it runs (on)
    act(() =>
      useSettingsStore.setState({
        settings: {
          "agent.model": "opus",
          "agent.claude.disabled-models": ["opus"],
        },
      } as never),
    );
    act(() =>
      useAgentStore.setState((s) => ({
        chats: {
          ...s.chats,
          [chatId()]: { ...s.chats[chatId()]!, reportedModel: "claude-sonnet-5-5" },
        },
      })),
    );
    expect(chip().textContent).toContain("Sonnet 5.5");
    expect(chip().textContent).not.toContain("off");
  });

  it("a chat restored with the id its alias runs is not called off", () => {
    // the note saved what the CLI reported; Settings enables the alias of its family
    act(() =>
      useSettingsStore.setState({
        settings: { "agent.claude.disabled-models": ["opus"] },
      } as never),
    );
    act(() =>
      useAgentStore.setState((s) => ({
        chatModels: { ...s.chatModels, [chatId()]: { model: "claude-sonnet-5-5", effort: null } },
      })),
    );
    expect(chip().textContent).toContain("Sonnet 5.5");
    expect(chip().textContent).not.toContain("off");
    act(() =>
      useSettingsStore.setState({
        settings: { "agent.claude.disabled-models": ["sonnet"] },
      } as never),
    );
    expect(chip().textContent).toContain("Sonnet 5.5, off");
  });

  it("switching while idle before the first message sets the next start, no live call", async () => {
    await choose(/^Opus 5\.5$/);
    expect(setModel).not.toHaveBeenCalled();
    expect(chip().textContent).toContain("Opus");
    await sendHello();
    expect(start.mock.calls[0]![0].settings.model).toBe("opus");
  });

  it("switching in a running session calls set_model live", async () => {
    await sendHello();
    expect(useAgentStore.getState().chats[chatId()]!.session).not.toBeNull();
    await choose(/^Haiku 5\.5$/);
    expect(setModel).toHaveBeenCalledWith({ chatId: chatId(), model: "haiku", effort: null });
    expect(useAgentStore.getState().chatModels[chatId()]!.model).toBe("haiku");
  });

  it("a failing live switch shows the error and reverts the chip to the old model", async () => {
    await sendHello();
    const before = chip().textContent;
    setModel.mockRejectedValueOnce(new Error("nope"));
    await choose(/^Opus 5\.5$/);
    expect(useAgentStore.getState().chatModels[chatId()]).toBeUndefined();
    expect(useAgentStore.getState().modelPending[chatId()]).toBeUndefined();
    expect(chip().textContent).toBe(before);
    expect(useAgentStore.getState().chats[chatId()]!.error?.message).toContain("nope");
  });

  it("a live switch shows the new model at once, pending, until the CLI confirms it", async () => {
    await sendHello();
    let release!: () => void;
    setModel.mockImplementationOnce(() => new Promise<void>((r) => (release = r)));
    await choose(/^Opus 5\.5$/);
    // selected, request still in flight: the chip already reads Opus, with the pending hint
    expect(chip().textContent).toContain("Opus");
    expect(chip().hasAttribute("data-pending")).toBe(true);
    act(() => chip().click());
    expect($("[data-agent-model-footer]")!.textContent).toBe("Switching to Opus 5.5…");
    act(() => chip().click());
    await act(async () => release());
    expect(chip().hasAttribute("data-pending")).toBe(true); // sent, not yet confirmed
    // the CLI's next report naming the model settles it
    const id = chatId();
    act(() =>
      useAgentStore.getState().ingest(
        id,
        [
          {
            type: "usage",
            scope: "turn",
            inputTokens: 1,
            outputTokens: 1,
            cacheReadTokens: 0,
            cacheCreationTokens: 0,
            costUsd: null,
            contextWindow: null,
            model: "claude-opus-5-5",
          },
        ],
        useAgentStore.getState().chats[id]!.lastSeq + 1,
      ),
    );
    expect(chip().hasAttribute("data-pending")).toBe(false);
    expect(chip().textContent).toContain("Opus 5.5");
  });

  it("an effort change is pending too", async () => {
    await sendHello();
    act(() => chip().click());
    act(() => $("[aria-label='Effort high']")!.click());
    await flush();
    expect(chip().hasAttribute("data-pending")).toBe(true);
  });

  it("shows the model the CLI reports, even when it differs from the request", async () => {
    await choose(/^Opus 5\.5$/);
    const id = chatId();
    act(() =>
      useAgentStore.setState((s) => ({
        chats: {
          ...s.chats,
          [id]: reduceEvent(
            s.chats[id]!,
            {
              type: "usage",
              scope: "turn",
              inputTokens: 1,
              outputTokens: 1,
              cacheReadTokens: 0,
              cacheCreationTokens: 0,
              costUsd: null,
              contextWindow: null,
              model: "claude-haiku-5-5",
            },
            Date.now(),
          ),
        },
      })),
    );
    expect(chip().textContent).toContain("Haiku 5.5");
    expect(chip().getAttribute("title")).toContain("Requested Opus");
  });

  it("a model refused by the organization is dropped: chip shows the real model, notice, no retry", async () => {
    let handler: ((e: unknown) => void) | undefined;
    const base = createMockAgentClient({ goldens: goldens as unknown as Goldens });
    configureAgentRuntimeForTests({
      ...base,
      setModel,
      subscribe: async (h: (e: unknown) => void) => {
        handler = h;
        return base.subscribe(h as never);
      },
    } as never);
    await sendHello();
    await choose(/^Opus 5\.5$/);
    expect(useAgentStore.getState().chatModels[chatId()]!.model).toBe("opus");
    const seq = useAgentStore.getState().chats[chatId()]!.lastSeq + 1;
    await act(async () => {
      handler!({
        chatId: chatId(),
        seq,
        event: { type: "model-refused", requested: "opus", using: "claude-haiku-5-5" },
      });
      await new Promise((r) => setTimeout(r, 30));
    });
    expect(useAgentStore.getState().chatModels[chatId()]!.model).toBe("claude-haiku-5-5");
    expect(chip().textContent).toContain("Haiku 5.5");
    expect($("[data-agent-banner]")!.textContent).toBe(
      "Model opus is not available in your organization; using claude-haiku-5-5",
    );
  });

  it("is keyboard accessible: arrows move, Enter picks, Escape closes", async () => {
    act(() => chip().click());
    const first = document.activeElement as HTMLElement;
    expect(first.getAttribute("role")).toBe("menuitemradio");
    key($("[role=menu]")!, "ArrowDown");
    expect(document.activeElement).not.toBe(first);
    key($("[role=menu]")!, "ArrowUp");
    expect(document.activeElement).toBe(first);
    key($("[role=menu]")!, "Escape");
    expect($("[role=menu]")).toBeNull();
    act(() => chip().click());
    key($("[role=menu]")!, "ArrowDown");
    act(() => (document.activeElement as HTMLElement).click()); // Enter on a button is a click
    await flush();
    expect(useAgentStore.getState().chatModels[chatId()]).toBeDefined();
  });

  it("offers the effort levels the list names, hides it for a model with none, and applies it via set_model", async () => {
    await sendHello();
    act(() => chip().click());
    // the default row says it takes low to xhigh: those and "Default"
    expect($$("[aria-label^='Effort ']").map((e) => e.getAttribute("aria-label"))).toEqual([
      "Effort Default",
      "Effort low",
      "Effort medium",
      "Effort high",
      "Effort xhigh",
    ]);
    act(() => $("[aria-label='Effort high']")!.click());
    await flush();
    expect(setModel).toHaveBeenCalledWith({ chatId: chatId(), model: null, effort: "high" });
    // the CLI's list gives Haiku 4.5 no effort
    await choose(/^Haiku 4\.5$/);
    act(() => chip().click());
    expect($$("[aria-label^='Effort ']").length).toBe(0);
  });

  it("Set as default writes agent.model and agent.effort", async () => {
    await choose(/^Sonnet 5\.5$/);
    act(() => chip().click());
    act(() =>
      $$("[role=menuitem]")
        .find((b) => b.textContent === "Set as default")!
        .click(),
    );
    await flush();
    expect(setSetting).toHaveBeenCalledWith("agent.model", "sonnet");
    expect(setSetting).toHaveBeenCalledWith("agent.effort", "default");
  });

  it("keeps the picked model through the send, the running turn and the next send", async () => {
    await sendHello();
    const id = chatId();
    // an earlier turn reported Sonnet
    act(() =>
      useAgentStore.getState().ingest(
        id,
        [
          {
            type: "usage",
            scope: "turn",
            inputTokens: 1,
            outputTokens: 1,
            cacheReadTokens: 0,
            cacheCreationTokens: 0,
            costUsd: null,
            contextWindow: null,
            model: "claude-sonnet-5-5",
          },
        ],
        useAgentStore.getState().chats[id]!.lastSeq + 1,
      ),
    );
    expect(chip().textContent).toContain("Sonnet 5.5");
    await choose(/^Opus 5\.5$/);
    expect(chip().textContent).toContain("Opus 5.5");
    // the CLI confirms the switch without a turn report: the stale Sonnet report must not return
    act(() =>
      useAgentStore.setState((s) => ({
        modelPending: { ...s.modelPending, [id]: undefined } as never,
      })),
    );
    act(() =>
      useAgentStore.setState((s) => {
        const { [id]: _p, ...rest } = s.modelPending;
        return { modelPending: rest };
      }),
    );
    expect(chip().textContent).toContain("Opus");
    expect(chip().textContent).not.toContain("Sonnet");
    expect(chip().hasAttribute("data-pending")).toBe(false);
    await sendHello(); // the mock CLI then reports its own model: that one may show, the pick stays
    expect(useAgentStore.getState().chatModels[id]!.model).toBe("opus");
  });

  it("picking a model after a finished turn on an ended session shows it, not the old report", async () => {
    await sendHello();
    const id = chatId();
    act(() =>
      useAgentStore.setState((s) => ({
        chats: {
          ...s.chats,
          [id]: {
            ...s.chats[id]!,
            reportedModel: "claude-sonnet-5-5",
            session: null,
            state: "idle",
          },
        },
      })),
    );
    await choose(/^Opus 5\.5$/);
    expect(chip().textContent).toContain("Opus");
    expect(chip().textContent).not.toContain("Sonnet");
    await sendHello();
    expect(start.mock.calls.at(-1)![0].settings.model).toBe("opus");
  });

  it("the permission mode stays on the pick through a send", async () => {
    await sendHello();
    await act(async () => await useAgentStore.getState().setPermissionMode("plan"));
    await sendHello();
    expect(useAgentStore.getState().modes[chatId()]).toBe("plan");
  });

  it("a chat without its own choice follows the agent.model setting", () => {
    act(() => useSettingsStore.setState({ settings: { "agent.model": "opus" } } as never));
    expect(chip().textContent).toContain("Opus");
  });
});
