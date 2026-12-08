// The page visibility rule, at its owner (`EditorArea`): only the active tab's page is drawn,
// whatever its view does with `isActive`. The stand-in views below ignore `isActive` on purpose,
// like the Tasks and Graph views once did (the Graph tab showed the Tasks page over it), and the
// activation log line names kinds only.
// @vitest-environment jsdom
import { act, useEffect, useRef } from "react";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
const logged = vi.hoisted(() => ({ lines: [] as string[] }));
vi.mock("@/lib/logger", () => ({
  logger: { log: (l: string, _s: string, m: string) => logged.lines.push(`${l} ${m}`) },
}));
// A note stand-in mounts a real CodeMirror editor with the shared focus-on-reveal extension and
// registers it as the note editor registry does; the other kinds are plain bodies.
function NoteBody({ location, tabId }: { location: { path: string }; tabId: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const view = new EditorView({
      parent: ref.current!,
      state: EditorState.create({ doc: tabId, extensions: [focusOnReveal(() => false)] }),
    });
    const off = registerEditorView(view, () => location.path);
    return () => {
      off();
      view.destroy();
    };
  }, [location.path, tabId]);
  return <div ref={ref} data-pane data-testid={`note-${tabId}`} />;
}
vi.mock("@/components/editor-area/page-kinds/views", () => ({
  pageKindView: (l: { kind: string }) => ({
    Component:
      l.kind === "file" ? NoteBody : () => <div data-testid={`body-${l.kind}`}>{l.kind}</div>,
  }),
}));
vi.mock("@/components/editor-area/editor-search-overlay", () => ({
  EditorSearchOverlay: () => null,
}));
vi.mock("@/components/editor-area/editor-notice-banner", () => ({
  EditorNoticeBanner: () => null,
}));
vi.mock("@/lib/os-drop", () => ({ registerOsDropTarget: () => () => {}, useOsDrop: () => {} }));

import { EditorArea } from "@/components/editor-area";
import { useEditorStore } from "@/stores/editor-store";
import { focusOnReveal } from "@/lib/page-visibility";
import { findEditorView, registerEditorView } from "@/lib/editor-views";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const LOC = {
  tasks: { kind: "tasks" },
  graph: { kind: "graph" },
  note: { kind: "file", path: "/v/a.md" },
} as const;

let host: HTMLElement;
let root: Root;

function open(order: (keyof typeof LOC)[], active: number) {
  const tabs = order.map((k, i) => ({
    id: `t${i}`,
    location: LOC[k] as never,
    back: [],
    forward: [],
  }));
  act(() => useEditorStore.setState({ tabs, activeTabId: `t${active}` } as never));
}

/** The active slot stays in the flow, the others do not. */
function inFlow() {
  return [...host.querySelectorAll<HTMLElement>("[data-page-kind]")]
    .filter((el) => /\bh-full\b/.test(el.className) && !/\babsolute\b/.test(el.className))
    .map((el) => el.dataset.pageKind);
}

/** The kinds whose slot is drawn (the active one: not inert, not invisible). */
function drawn() {
  return [...host.querySelectorAll<HTMLElement>("[data-page-kind]")]
    .filter((el) => !el.hasAttribute("inert") && !/\binvisible\b/.test(el.className))
    .map((el) => el.dataset.pageKind);
}

beforeEach(() => {
  logged.lines.length = 0;
  useEditorStore.setState({ tabs: [], activeTabId: null } as never);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  act(() => root.render(<EditorArea showFooter={false} />));
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

describe("only the active page is drawn", () => {
  it.each([
    ["tasks", "graph", ["tasks", "graph"]],
    ["graph", "tasks", ["graph", "tasks"]],
  ] as const)("%s then %s", (a, b, order) => {
    open([...order], 1);
    expect(drawn()).toEqual([b]);
    expect(inFlow()).toEqual([b]);
    open([...order], 0);
    expect(drawn()).toEqual([a]);
    expect(inFlow()).toEqual([a]);
  });

  it("an inactive page hides every descendant too, so a child cannot set itself visible", () => {
    // Excalidraw's footer sets `visibility: visible` (`.zen-mode-visibility`), which escapes an
    // inherited `hidden`: the slot forces its whole subtree hidden (`**:invisible!`).
    open(["tasks", "graph"], 1);
    const slot = (kind: string) => host.querySelector<HTMLElement>(`[data-page-kind=${kind}]`)!;
    expect(slot("tasks").className.split(" ")).toContain("**:invisible!");
    expect(slot("graph").className.split(" ")).not.toContain("**:invisible!");
  });

  it("a note between two kept-alive pages", () => {
    open(["tasks", "note", "graph"], 2);
    expect(drawn()).toEqual(["graph"]);
    // Kept alive, so mounted, and hidden.
    expect(host.querySelector("[data-testid=body-tasks]")).not.toBeNull();
    open(["tasks", "note", "graph"], 1);
    expect(drawn()).toEqual(["file"]);
  });

  it("two tabs on one note: findEditorView returns the active one, and focus follows a tab switch", async () => {
    open(["note", "note"], 0);
    const editorIn = (tab: string) =>
      host.querySelector<HTMLElement>(`[data-testid=note-${tab}] .cm-editor`)!;
    expect(findEditorView("/v/a.md")!.dom).toBe(editorIn("t0"));
    open(["note", "note"], 1);
    expect(findEditorView("/v/a.md")!.dom).toBe(editorIn("t1"));
    // The reveal focus runs from a MutationObserver: let it settle.
    await act(async () => {});
    expect(editorIn("t1").contains(document.activeElement)).toBe(true);
    open(["note", "note"], 0);
    await act(async () => {});
    expect(findEditorView("/v/a.md")!.dom).toBe(editorIn("t0"));
    expect(editorIn("t0").contains(document.activeElement)).toBe(true);
  });

  it("logs the activation once per change, with kinds only", () => {
    open(["tasks", "graph"], 0);
    open(["tasks", "graph"], 1);
    open(["tasks", "graph"], 1);
    expect(logged.lines).toEqual([
      "debug page activate: kind=tasks tab=1 of 2 mounted=tasks,graph visible=tasks",
      "debug page activate: kind=graph tab=2 of 2 mounted=tasks,graph visible=graph",
    ]);
    expect(logged.lines.join()).not.toContain("/v/");
  });
});
