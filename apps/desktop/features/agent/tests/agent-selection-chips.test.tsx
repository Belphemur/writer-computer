// The chip row's selection kinds: the live chip of the active note's selection (one policy with
// the send, removable per message) and one chip per pin (removable like a mention).
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { ContextChips } from "@features/agent/web/components/context-chips";
import { useAgentStore } from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useEditorStore } from "@/stores/editor-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import type { Draft } from "@features/agent/web/hooks/use-agent";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const EMPTY_STATS = { words: 0, characters: 0, paragraphs: 0 };

function seedActiveFile(
  rel: string,
  content: string,
  selection: { from: number; to: number } | null,
) {
  const path = `/v/${rel}`;
  useEditorStore.setState((s) => {
    const openFiles = new Map(s.openFiles);
    openFiles.set(path, {
      path,
      frontmatter: null,
      content,
      title: "",
      titleSource: "none",
      diskContent: "",
      isDirty: false,
      isLoading: false,
      saveError: null,
      reloadVersion: 0,
      scrollPos: 0,
      cursorPos: 0,
      selection,
      displayDate: null,
      stats: EMPTY_STATS,
    });
    return { openFiles, activeFilePath: path } as never;
  });
}

describe("the selection chips", () => {
  let container: HTMLElement;
  let root: Root;
  let chatId: string;
  beforeEach(() => {
    useSettingsStore.setState({ settings: {} });
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null, drafts: {} });
    useWorkspaceStore.setState({ root: "/v" } as never);
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      activeTabId: null,
      activeFilePath: null,
    } as never);
    useAgentStore.getState().newChat();
    chatId = useAgentStore.getState().activeChatId!;
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  const render = () =>
    act(() => {
      const draft = useAgentStore.getState().drafts[chatId] ?? {
        text: "",
        mentions: [],
        activeNote: true,
      };
      root.render(<ContextChips chatId={chatId} draft={draft} />);
    });
  const chips = () => [...container.querySelectorAll<HTMLElement>("[data-agent-chip]")];
  const chipButton = (label: string) =>
    chips()
      .flatMap((c) => [...c.querySelectorAll("button")])
      .find((b) => b.getAttribute("aria-label") === `Remove ${label}`)!;

  it("the live chip shows the selection with its lines and size, and removing it skips the send", () => {
    seedActiveFile("Notes/Today.md", "alpha\nbeta\ngamma", { from: 6, to: 10 });
    useAgentStore.getState().setDraft(chatId, { text: "look" });
    render();
    expect(chips()).toHaveLength(2); // the active note plus the live selection
    const sel = chips()[1]!;
    expect(sel.querySelector("button")!.textContent).toBe("Today L2-2");
    expect(sel.querySelector("button")!.getAttribute("title")).toBe(
      "Notes/Today.md · lines 2-2 · ~1 tokens",
    );
    // removing it marks this message's draft, not the chat
    act(() => chipButton("Today L2-2").click());
    expect(useAgentStore.getState().drafts[chatId]!.selectionRemoved).toBe(true);
    expect(useAgentStore.getState().drafts[chatId]!.activeNote).toBe(true);
  });

  it("no live chip without a selection, when collapsed, or when the note is detached", () => {
    seedActiveFile("Notes/Today.md", "alpha\nbeta\ngamma", null);
    render();
    expect(chips()).toHaveLength(1); // the active note alone
    seedActiveFile("Notes/Today.md", "alpha\nbeta\ngamma", { from: 6, to: 10 });
    useAgentStore.getState().setDraft(chatId, { activeNote: false });
    act(() =>
      root.render(
        <ContextChips chatId={chatId} draft={useAgentStore.getState().drafts[chatId]!} />,
      ),
    );
    expect(chips()).toHaveLength(0);
  });

  it("one chip per pin, removed like a mention", () => {
    const first = {
      kind: "selection",
      path: "Notes/A.md",
      text: "one",
      fromLine: 1,
      toLine: 2,
    } as const;
    const second = {
      kind: "selection",
      path: "Other/B.md",
      text: "two bodies",
      fromLine: 5,
      toLine: 6,
    } as const;
    const draft: Draft = {
      text: "",
      mentions: [first, second],
      activeNote: false,
    };
    act(() => root.render(<ContextChips chatId={chatId} draft={draft} />));
    const labels = chips().map((c) => c.querySelector("button")!.textContent);
    expect(labels).toEqual(["A L1-2", "B L5-6"]);
    expect(chips()[1]!.querySelector("button")!.getAttribute("title")).toBe(
      "Other/B.md · lines 5-6 · ~3 tokens",
    );
    act(() => chipButton("B L5-6").click());
    const mentions = useAgentStore.getState().drafts[chatId]!.mentions;
    expect(mentions).toEqual([first]);
  });
});
