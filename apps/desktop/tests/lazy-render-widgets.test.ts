// @vitest-environment jsdom
// The widgets while KaTeX or Pele is still loading, with the load under the test's control: a
// newer edit supersedes a pending render, a destroyed widget is left alone, fullscreen fills in,
// and a failed load shows an error and is retried by the next widget.
import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";

import { allowColdImports, waitLoaded } from "@tests/helpers/cold-import";

allowColdImports();

// The libraries are rebuilt for each test (`beforeEach`): the loaders under test are fakes over the
// real `lazyLibrary`, whose importer the test sets.
const ctl = vi.hoisted(() => ({
  pele: (() => Promise.reject(new Error("unset"))) as () => Promise<unknown>,
  katex: (() => Promise.reject(new Error("unset"))) as () => Promise<unknown>,
  peleLib: null as unknown,
  katexLib: null as unknown,
}));

vi.mock("@/components/editor-area/pele-loader", () => ({
  get peleLibrary() {
    return ctl.peleLib;
  },
}));
vi.mock("@/components/editor-area/katex-loader", () => ({
  get katexLibrary() {
    return ctl.katexLib;
  },
}));

function gate() {
  let open!: () => void;
  const opened = new Promise<void>((r) => (open = r));
  return { open, opened };
}

const FLOW = "```mermaid\nflowchart LR\n  A --> B\n```";
const PIE = '```mermaid\npie\n  "A" : 1\n```';

async function mountDoc(doc: string) {
  const { EditorState } = await import("@codemirror/state");
  const { EditorView } = await import("@codemirror/view");
  const { markdown } = await import("@codemirror/lang-markdown");
  const { GFM } = await import("@lezer/markdown");
  const { mermaidDecorations } = await import("@/components/editor-area/mermaid-decorations");
  const { withFullParse } = await import("./helpers/parsed-state");
  const parent = document.createElement("div");
  document.body.append(parent);
  const view = new EditorView({
    parent,
    state: withFullParse(
      EditorState.create({
        doc,
        extensions: [markdown({ extensions: [GFM] }), mermaidDecorations()],
      }),
    ),
  });
  return { view, cleanup: () => (view.destroy(), parent.remove()) };
}

beforeEach(async () => {
  const { lazyLibrary } = await import("@/lib/lazy-library");
  ctl.peleLib = lazyLibrary("pele", () => ctl.pele());
  ctl.katexLib = lazyLibrary("katex", () => ctl.katex());
  (await import("@/components/editor-area/mermaid-renderer")).clearMermaidCache();
  (await import("@/components/editor-area/math-renderer")).clearMathCache();
  document.body.replaceChildren();
});
afterEach(() => vi.restoreAllMocks());

describe("Mermaid widget while Pele loads", () => {
  test("an edit made before the load lands wins over the first source", async () => {
    const g = gate();
    ctl.pele = () => g.opened.then(() => import("pele"));
    const { view, cleanup } = await mountDoc(`x\n${FLOW}\ny`);
    const widget = view.dom.querySelector(".cm-mermaid-widget")!;
    expect(widget.querySelector("svg.pele")).toBeNull();

    const from = view.state.doc.toString().indexOf("```mermaid");
    view.dispatch({ changes: { from, to: from + FLOW.length, insert: PIE } });
    g.open();
    await waitLoaded(() => expect(widget.querySelector("svg.pele")).not.toBeNull());
    expect(widget.querySelector("svg.pele-pie")).not.toBeNull();
    expect(widget.querySelector("svg.pele-flowchart")).toBeNull();
    cleanup();
  });

  test("a widget destroyed before the load lands is left alone", async () => {
    const g = gate();
    ctl.pele = () => g.opened.then(() => import("pele"));
    const { view, cleanup } = await mountDoc(FLOW);
    const widget = view.dom.querySelector(".cm-mermaid-widget")!;
    cleanup();
    g.open();
    await new Promise((r) => setTimeout(r, 20));
    expect(widget.querySelector("svg.pele")).toBeNull();
  });

  test("fullscreen opens empty and fills in when the load lands", async () => {
    const g = gate();
    ctl.pele = () => g.opened.then(() => import("pele"));
    const { openMermaidFullscreen } = await import("@/components/editor-area/mermaid-fullscreen");
    openMermaidFullscreen("flowchart LR\n  A --> B", "Mermaid diagram");
    const overlay = document.querySelector(".cm-mermaid-fullscreen")!;
    expect(overlay.querySelector("svg.pele")).toBeNull();
    expect(overlay.querySelector(".cm-mermaid-canvas-error")).toBeNull();
    g.open();
    await waitLoaded(() => expect(overlay.querySelector("svg.pele-flowchart")).not.toBeNull());
  });

  test("a failed load shows the error, and the next widget retries", async () => {
    ctl.pele = () => Promise.reject(new Error("offline"));
    const first = await mountDoc(FLOW);
    await waitLoaded(() =>
      expect(first.view.dom.querySelector(".cm-mermaid-canvas-error-msg")?.textContent).toMatch(
        /pele failed to load/,
      ),
    );
    first.cleanup();

    ctl.pele = () => import("pele");
    const second = await mountDoc(FLOW);
    await waitLoaded(() =>
      expect(second.view.dom.querySelector("svg.pele-flowchart")).not.toBeNull(),
    );
    second.cleanup();
  });
});

describe("math widget while KaTeX loads", () => {
  test("a failed load shows the error, and the next widget retries", async () => {
    const { __testMathDecorations } = await import("@/components/editor-area/math-decorations");
    const view = { requestMeasure: vi.fn() } as never;

    ctl.katex = () => Promise.reject(new Error("offline"));
    const failed = new __testMathDecorations.MathWidget("x^2", false).toDOM(view);
    await waitLoaded(() => expect(failed.classList.contains("cm-math-error")).toBe(true));
    expect(failed.title).toMatch(/katex failed to load/);

    ctl.katex = () => import("katex").then((m) => m.default);
    const retried = new __testMathDecorations.MathWidget("x^2", false).toDOM(view);
    await waitLoaded(() => expect(retried.innerHTML).toContain("katex"));
  });
});

describe("warmEditorLibraries", () => {
  async function warmed() {
    const pele = vi.fn(() => new Promise<never>(() => {}));
    const katex = vi.fn(() => new Promise<never>(() => {}));
    ctl.pele = pele;
    ctl.katex = katex;
    const { warmEditorLibraries } = await import("@/components/editor-area/warm-libraries");
    return { pele, katex, warmEditorLibraries };
  }

  test("loads both libraries when the app is idle", async () => {
    const { pele, katex, warmEditorLibraries } = await warmed();
    const idle = vi.fn((cb: () => void) => cb());
    vi.stubGlobal("requestIdleCallback", idle);
    warmEditorLibraries();
    expect(idle).toHaveBeenCalledOnce();
    expect([pele.mock.calls.length, katex.mock.calls.length]).toEqual([1, 1]);
    vi.unstubAllGlobals();
  });

  test("falls back to a timer where requestIdleCallback is missing", async () => {
    const { pele, katex, warmEditorLibraries } = await warmed();
    vi.useFakeTimers();
    vi.stubGlobal("requestIdleCallback", undefined);
    warmEditorLibraries();
    expect(pele).not.toHaveBeenCalled();
    vi.runAllTimers();
    expect([pele.mock.calls.length, katex.mock.calls.length]).toEqual([1, 1]);
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
});
