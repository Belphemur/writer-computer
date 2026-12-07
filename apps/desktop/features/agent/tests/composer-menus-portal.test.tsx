// @vitest-environment jsdom
// The composer's popovers (`/` and `@` menus, chip menus, Skills, context ring) are portalled to
// the body, so the new chat page's scroller (and any other) never clips them (design.md section 4).
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({ search: vi.fn(async () => []), scroll: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ revealItemInDir: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@/lib/scroll-into", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/scroll-into")>()),
  scrollIntoScroller: hoisted.scroll,
}));
vi.mock("@/lib/tauri", () => ({
  fuzzySearch: hoisted.search,
  resolveWikiLinkTarget: vi.fn(),
  recentLogErrors: vi.fn(async () => []),
  openLogFolder: vi.fn(),
}));

import {
  composerText,
  composerView,
  pressKey,
  typeInComposer,
} from "@features/agent/tests/helpers/agent-composer";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { AgentPane } from "@features/agent/web/components/agent-pane";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("composer popovers escape the page scroller", () => {
  let container: HTMLElement;
  let root: Root;
  const flush = async (ms = 0) =>
    act(async () => void (await new Promise((r) => setTimeout(r, ms))));
  const ta = () => composerView(document);
  const listbox = () => document.querySelector<HTMLElement>("[role=listbox]");
  const options = () => [...document.querySelectorAll<HTMLElement>("[role=option]")];

  beforeEach(async () => {
    hoisted.search.mockResolvedValue([
      { relative_path: "Notes/A.md" },
      { relative_path: "Notes/B.md" },
    ] as never);
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens, delayMs: 0 }),
    );
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({
      chats: {},
      order: [],
      activeChatId: null,
      drafts: {},
      view: "chat",
      backend: "tauri",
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
    hoisted.search.mockResolvedValue([] as never);
  });

  /** The page of a new chat is one scroller; the docked chat has a transcript instead. */
  const layouts = {
    centered: async () => {},
    docked: async () =>
      await act(async () => {
        const id = useAgentStore.getState().activeChatId!;
        useAgentStore.setState((s) => ({
          chats: { ...s.chats, [id]: { ...s.chats[id]!, turns: [{ blocks: [] } as never] } },
        }));
      }),
  };

  for (const [name, setup] of Object.entries(layouts)) {
    describe(`${name} layout`, () => {
      beforeEach(async () => {
        await setup();
        await flush();
      });

      it("the / menu is portalled to the body, outside the page and the composer", async () => {
        const centered = name === "centered";
        expect(!!document.querySelector("[data-agent-chat-body][data-centered]")).toBe(centered);
        typeInComposer(ta(), "/");
        await flush(5);
        const menu = listbox()!;
        expect(menu).not.toBeNull();
        expect(menu.parentElement).toBe(document.body);
        expect(document.querySelector("[data-agent-chat-body]")!.contains(menu)).toBe(false);
        expect(menu.style.position).toBe("fixed");
        // the combobox still points at it
        const input = ta().contentDOM;
        expect(input.getAttribute("aria-controls")).toBe(menu.id);
        expect(document.getElementById(input.getAttribute("aria-activedescendant")!)).toBe(
          options()[0],
        );
      });

      it("arrows move the active row and Enter inserts it; a mouse pick keeps focus", async () => {
        typeInComposer(ta(), "@Notes/");
        await flush(5);
        expect(listbox()!.parentElement).toBe(document.body);
        const rows = options().map((o) => o.textContent!);
        const b = rows.findIndex((r) => r.includes("B"));
        for (let i = 0; i < b; i++) pressKey(ta(), "ArrowDown");
        expect(options()[b]!.getAttribute("aria-selected")).toBe("true");
        pressKey(ta(), "Enter");
        await flush();
        expect(composerText(ta())).toBe("@B ");
        expect(listbox()).toBeNull();

        typeInComposer(ta(), "@Notes/");
        await flush(5);
        const a = options().findIndex((o) => o.textContent!.includes("A"));
        const down = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
        act(() => {
          options()[a]!.dispatchEvent(down);
        });
        expect(down.defaultPrevented).toBe(true); // the editor never blurs
        await flush();
        expect(composerText(ta())).toBe("@A ");
        expect(listbox()).toBeNull();
      });

      it("opens upward with room above the composer, downward without, never over it", async () => {
        const rect = (top: number) =>
          vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue({
            top,
            bottom: top + 100,
            left: 10,
            right: 1000,
            width: 990,
            height: 100,
            x: 10,
            y: top,
            toJSON: () => ({}),
          });
        const open = async () => {
          typeInComposer(ta(), "");
          await flush();
          typeInComposer(ta(), "/");
          await flush(5);
          return listbox()!;
        };
        let spy = rect(500);
        const up = await open();
        expect(up.style.bottom).toBe(`${window.innerHeight - 500 + 4}px`);
        expect(up.style.top).toBe("");
        spy.mockRestore();
        pressKey(ta(), "Escape");
        await flush();
        spy = rect(60);
        const down = await open();
        expect(down.style.top).toBe("164px"); // 4px under the composer's bottom (160)
        expect(down.style.bottom).toBe("");
        spy.mockRestore();
      });

      it("starts at the caret's left edge", async () => {
        const spy = vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue({
          top: 500,
          bottom: 600,
          left: 10,
          right: 1000,
          width: 990,
          height: 100,
          x: 10,
          y: 500,
          toJSON: () => ({}),
        });
        vi.spyOn(ta(), "coordsAtPos").mockReturnValue({ left: 200 } as never);
        typeInComposer(ta(), "/");
        await flush(5);
        expect(listbox()!.style.left).toBe("200px");
        spy.mockRestore();
      });

      it("closes when the editor loses focus to another control, and that control opens", async () => {
        ta().contentDOM.focus();
        typeInComposer(ta(), "/");
        await flush(5);
        expect(listbox()).not.toBeNull();
        const chip = document.querySelector<HTMLElement>("[aria-haspopup=menu]")!;
        act(() => {
          chip.focus();
          chip.click();
        });
        expect(listbox()).toBeNull();
        expect(document.querySelector("[role=menu]")).not.toBeNull();
      });

      it("the arrows scroll the active row into the menu's view (the helper, not scrollIntoView)", async () => {
        typeInComposer(ta(), "/");
        await flush(5);
        hoisted.scroll.mockClear();
        pressKey(ta(), "ArrowDown");
        pressKey(ta(), "ArrowDown");
        const active = options().find((o) => o.getAttribute("aria-selected") === "true")!;
        expect(active).toBe(options()[2]);
        const last = hoisted.scroll.mock.calls.at(-1)!;
        expect(last[0]).toBe(active);
        expect(last[1]).toEqual({ block: "nearest" });
      });

      it("losing the window's focus keeps the menu, losing the editor's closes it", async () => {
        typeInComposer(ta(), "/");
        await flush(5);
        const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
        act(() => {
          ta().contentDOM.dispatchEvent(new FocusEvent("blur"));
        });
        expect(listbox()).not.toBeNull();
        hasFocus.mockReturnValue(true);
        act(() => {
          ta().contentDOM.dispatchEvent(new FocusEvent("blur"));
        });
        expect(listbox()).toBeNull();
        hasFocus.mockRestore();
      });

      it("a press on the menu's padding does not move focus, one outside closes it", async () => {
        typeInComposer(ta(), "/");
        await flush(5);
        const pad = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
        act(() => {
          listbox()!.dispatchEvent(pad);
        });
        expect(pad.defaultPrevented).toBe(true);
        expect(listbox()).not.toBeNull();
        act(() => {
          document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
        });
        expect(listbox()).toBeNull();
      });

      it("the Skills chip and a chip menu open portalled too", async () => {
        act(() => {
          document.querySelector<HTMLElement>("[data-agent-skills-chip]")!.click();
        });
        const skills = document.querySelector("[data-agent-skills-popover]")!;
        expect(skills.closest("[role=dialog]")!.parentElement).toBe(document.body);
        act(() => {
          document.querySelector<HTMLElement>("[data-agent-skills-chip]")!.click();
        });
        const chip = document.querySelector<HTMLElement>("[aria-haspopup=menu]")!;
        act(() => chip.click());
        const menu = document.querySelector<HTMLElement>("[role=menu]")!;
        expect(menu.parentElement).toBe(document.body);
        expect(document.querySelector("[data-agent-chat-body]")!.contains(menu)).toBe(false);
      });

      it("a composition that never ends (Escape cancels a dead key) does not block the menus", async () => {
        act(() => {
          ta().contentDOM.dispatchEvent(
            new CompositionEvent("compositionstart", { bubbles: true }),
          );
        });
        typeInComposer(ta(), "/");
        await flush(5);
        expect(listbox()).not.toBeNull();
        pressKey(ta(), "Escape");
        await flush();
        expect(listbox()).toBeNull();
        typeInComposer(ta(), "");
        typeInComposer(ta(), "@");
        await flush(5);
        expect(listbox()).not.toBeNull();
      });
    });
  }
});
