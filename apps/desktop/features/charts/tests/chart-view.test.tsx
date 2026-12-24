// @vitest-environment jsdom
// The chart in its tab, in a note and full screen: its states, the source link, the warnings, the
// zoom's way back, and staying current (one request at a time, an index batch that matters, an
// inactive tab that waits). ECharts is a fake that keeps the options it is given; the editor is a
// real EditorView.
import { markdown } from "@codemirror/lang-markdown";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { GFM } from "@lezer/markdown";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import type { ChartTable } from "../web/ipc";
import { series, table } from "./helpers/tables";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

type Fake = {
  options: Record<string, unknown>[];
  merged: boolean[];
  on: Record<string, (event?: unknown) => void>;
  actions: unknown[];
  zoom: { start: number; end: number; startValue?: number; endValue?: number };
  /** The dates marked on the x axis. */
  marks: unknown;
  disposed: boolean;
};
const env = vi.hoisted(() => ({
  charts: [] as Fake[],
  answer: (async () => null) as (path: string) => Promise<unknown>,
  asked: [] as string[],
  opened: [] as { path: string; intent: string }[],
  resolved: {} as Record<string, string | null>,
  resolveError: null as string | null,
  loadError: null as Error | null,
  sizes: [] as (() => void)[],
  batches: new Set<(b: unknown) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { path: string }) => {
    if (cmd !== "plugin:charts|chart_table") return undefined;
    env.asked.push(args.path);
    return structuredClone(await env.answer(args.path)); // a new object each time, as over IPC
  }),
  convertFileSrc: (p: string) => p,
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (event: string, handler: (e: { payload: unknown }) => void) => {
    const h = (payload: unknown) => handler({ payload });
    if (event === "index://changed") env.batches.add(h);
    return () => env.batches.delete(h);
  }),
}));
vi.mock("@/lib/tauri", async (importActual) => ({
  ...(await importActual<typeof import("@/lib/tauri")>()),
  resolveWikiLinkTarget: vi.fn(async (target: string) => {
    if (env.resolveError) throw env.resolveError;
    return target in env.resolved ? env.resolved[target] : `/v/${target}`;
  }),
}));
vi.mock("@/hooks/editor-api", async (importActual) => ({
  ...(await importActual<typeof import("@/hooks/editor-api")>()),
  getActiveFilePath: () => null,
  navigateToFile: vi.fn(async (path: string) => void env.opened.push({ path, intent: "current" })),
  openFileFromLink: vi.fn(async (path: string) => void env.opened.push({ path, intent: "new" })),
  openFileAsTextInNewTab: vi.fn(
    async (path: string) => void env.opened.push({ path, intent: "text" }),
  ),
}));
// the loader of the library, whose first load can fail; the library itself is a fake
vi.mock("../web/lib/echarts-loader", async () => {
  const lib = await import("../web/lib/echarts-lib");
  return {
    echartsLibrary: {
      loadOrError: async () => (env.loadError ? { error: env.loadError.message } : { lib }),
    },
  };
});
vi.mock("../web/lib/echarts-lib", () => ({
  createChart: () => {
    const fake: Fake = {
      options: [],
      merged: [],
      on: {},
      actions: [],
      zoom: { start: 0, end: 100 },
      marks: undefined,
      disposed: false,
    };
    env.charts.push(fake);
    return {
      setOption: (
        o: Record<string, unknown>,
        { notMerge = false }: { notMerge?: boolean } = {},
      ) => {
        fake.options.push(o);
        const x = o.xAxis as { axisLabel?: { customValues?: unknown } } | undefined;
        if (x?.axisLabel) fake.marks = x.axisLabel.customValues;
        fake.merged.push(!notMerge);
      },
      on: (event: string, run: (e?: unknown) => void) => (fake.on[event] = run),
      getOption: () => ({
        dataZoom: [fake.zoom],
        xAxis: [{ axisLabel: { customValues: fake.marks } }],
      }),
      dispatchAction: (a: unknown) => fake.actions.push(a),
      resize: () => {},
      dispose: () => (fake.disposed = true),
    };
  },
}));

import building from "@shared/index-building.json";
import { editorNotePath } from "@/lib/editor-views";
import { closeFullscreen } from "@/lib/fullscreen-overlay";
import { pageSlotProps, PAGE_ACTIVE_ATTR } from "@/lib/page-visibility";
import { prosemarkMarkdownSyntaxExtensions } from "@/lib/prosemark-core/main";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { ChartView } from "../web/components/chart-view";
import { chartEmbedDecorations } from "../web/embed-decorations";
import { REDRAW_DEBOUNCE_MS } from "../web/lib/use-chart";

const SALES = table({ type: "bar" }, "text", [series("a")], [["Jan", 1]]);
/** The same chart after an edit of its data. */
const sales = (value: number) => table({ type: "bar" }, "text", [series("a")], [["Jan", value]]);
const BASE = { ...SALES, source: { link: "[[P.base#Open]]", kind: "base", path: "P.base" } };

let el: HTMLElement;
let root: Root;
let view: EditorView | null = null;

const settle = (ms = 0) => act(async () => void (await new Promise((r) => setTimeout(r, ms))));
const show = async (isActive = true, path = "/v/Sales.chart") => {
  await act(async () =>
    root.render(<ChartView location={{ kind: "chart", path }} isActive={isActive} tabId="t" />),
  );
  await settle(5);
};
const changed = (paths: string[], over: object = {}) =>
  act(async () => {
    for (const h of env.batches) h({ root: "/v", epoch: 1, paths, full: false, ...over });
  });
const redrawn = () => settle(REDRAW_DEBOUNCE_MS + 30);
const id = (name: string) => document.querySelector<HTMLElement>(`[data-testid=${name}]`);
const click = (target: Element, init: MouseEventInit = {}, type = "click") =>
  act(async () => {
    target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, ...init }));
  });

beforeEach(() => {
  env.charts.length = env.asked.length = env.opened.length = 0;
  env.resolved = {};
  env.resolveError = env.loadError = null;
  env.batches.clear();
  env.answer = async () => SALES;
  useWorkspaceStore.setState({ root: "/v", workspaceEpoch: 1 });
  el = document.createElement("div");
  document.body.append(el);
  root = createRoot(el);
});
afterEach(async () => {
  await act(async () => closeFullscreen());
  await act(async () => root.unmount());
  view?.destroy();
  view = null;
  await settle();
  document.body.replaceChildren();
});

describe("the tab", () => {
  it("asks for the chart by its vault path and draws the answer, interactive", async () => {
    let answer!: (t: ChartTable) => void;
    env.answer = () => new Promise((r) => (answer = r));
    await show();
    expect(env.asked).toEqual(["Sales.chart"]);
    expect(id("chart-message")!.textContent).toBe("Loading chart");
    await act(async () => answer(SALES));
    await settle(5);
    expect(env.charts).toHaveLength(1);
    expect((env.charts[0]!.options.at(-1)!.dataZoom as unknown[]).length).toBe(1);
    expect(id("chart-canvas")!.getAttribute("aria-label")).toBe(
      "Chart Sales, bar, 1 series, 1 row",
    );
    await act(async () => root.render(null));
    expect(env.charts[0]!.disposed).toBe(true);
  });

  it("the source is a link: click here, Cmd or middle click in a new tab", async () => {
    await show();
    const source = id("chart-source")!;
    expect(source.textContent).toBe("Budget#^sales");
    env.resolved = { Budget: "/v/Notes/Budget.md" };
    await click(source);
    await settle();
    await click(source, { metaKey: true, ctrlKey: true });
    await settle();
    await click(source, { button: 1 }, "auxclick");
    await settle();
    expect(env.opened).toEqual([
      { path: "/v/Notes/Budget.md", intent: "current" },
      { path: "/v/Notes/Budget.md", intent: "new" },
      { path: "/v/Notes/Budget.md", intent: "new" },
    ]);
  });

  it("lists every problem with its key", async () => {
    env.answer = async () => ({
      state: "problems",
      problems: [
        { key: "y[1].field", message: "no column" },
        { key: "source", message: "No table" },
      ],
    });
    await show();
    expect([...id("chart-problems")!.querySelectorAll("li")].map((li) => li.textContent)).toEqual([
      "y[1].fieldno column",
      "sourceNo table",
    ]);
    expect(env.charts).toHaveLength(0);
    const open = id("chart-problems")!.querySelector("button")!;
    expect(open.textContent).toBe("Open as text");
    await click(open);
    expect(env.opened).toEqual([{ path: "/v/Sales.chart", intent: "text" }]);
  });

  it("warnings are a count that opens the list", async () => {
    env.answer = async () => ({ ...SALES, warnings: ["row 2 left out", "column renamed"] });
    await show();
    expect(id("chart-warnings")!.textContent).toBe("2 warnings");
    expect(id("chart-warning-list")).toBeNull();
    await click(id("chart-warnings")!);
    expect(id("chart-warning-list")!.textContent).toBe("row 2 left outcolumn renamed");
  });

  it("no rows is No data, and no canvas", async () => {
    env.answer = async () => ({ ...SALES, rows: [] });
    await show();
    expect(id("chart-message")!.textContent).toBe("No data");
    expect(env.charts).toHaveLength(0);
  });

  it("an index being built says so and draws when it is ready", async () => {
    env.answer = async () => {
      throw `IO error: ${building.message}`;
    };
    await show();
    expect(id("chart-message")!.textContent).toContain("Indexing the vault");
    env.answer = async () => SALES;
    await changed([], { full: true });
    await redrawn();
    expect(env.charts).toHaveLength(1);
  });

  it("a failed read shows the reason, and Retry asks again", async () => {
    env.answer = async () => {
      throw "Not found: Sales.chart";
    };
    await show();
    expect(id("chart-message")!.textContent).toContain("Not found: Sales.chart");
    env.answer = async () => SALES;
    await click(id("chart-message")!.querySelector("button")!);
    await settle(5);
    expect(env.charts).toHaveLength(1);
  });

  it("a failed load of the library shows, and Retry loads it again and draws", async () => {
    env.loadError = new Error("echarts failed to load: offline");
    await show();
    const failure = () => document.querySelector<HTMLElement>("[role=alert]");
    expect(failure()!.textContent).toContain("echarts failed to load: offline");
    expect(env.charts).toHaveLength(0);
    env.loadError = null;
    await click(failure()!.querySelector("button")!);
    await settle(5);
    expect(failure()).toBeNull();
    expect(env.charts).toHaveLength(1);
    expect(env.charts[0]!.options).toHaveLength(1);
  });

  it("a series the legend switched off leaves the tooltip, until the chart is drawn from scratch", async () => {
    const two = (type: "bar" | "line") =>
      table({ type }, "text", [series("a", type), series("b", type)], [["Jan", 1, 2]]);
    env.answer = async () => two("bar");
    await show();
    const [chart] = env.charts;
    const hover = () => {
      const { formatter } = chart!.options.at(-1)!.tooltip as {
        formatter: (p: unknown) => HTMLElement;
      };
      return formatter([{ seriesIndex: 1, dataIndex: 0 }]).textContent;
    };
    expect(hover()).toBe("Jana1b2");
    await act(async () => chart!.on.legendselectchanged!({ selected: { a: false, b: true } }));
    expect(hover()).toBe("Janb2");
    env.answer = async () => two("line");
    await changed(["Sales.chart"]);
    await redrawn();
    expect(hover()).toBe("Jana1b2");
  });

  it("a new size cuts the names again without sending the data", async () => {
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(run: () => void) {
          env.sizes.push(run);
        }
        observe() {}
        disconnect() {}
      },
    );
    await show();
    const [chart] = env.charts;
    const before = chart!.options.length;
    await act(async () => env.sizes.at(-1)!());
    expect(chart!.options).toHaveLength(before + 1);
    expect(chart!.options.at(-1)).toHaveProperty("title");
    expect(chart!.options.at(-1)).not.toHaveProperty("series");
    vi.unstubAllGlobals();
  });

  it("Reset zoom is there only while zoomed, and shows the whole chart", async () => {
    await show();
    const [chart] = env.charts;
    expect(id("chart-reset-zoom")).toBeNull();
    chart!.zoom = { start: 10, end: 50 };
    await act(async () => chart!.on.datazoom!());
    await click(id("chart-reset-zoom")!);
    expect(chart!.actions).toEqual([
      { type: "dataZoom", batch: [{ dataZoomIndex: 0, start: 0, end: 100 }] },
    ]);
    chart!.zoom = { start: 0, end: 100 };
    await act(async () => chart!.on.datazoom!());
    expect(id("chart-reset-zoom")).toBeNull();
  });

  it("zoomed in between two of a few dates ECharts marks the axis, also after a redraw", async () => {
    const days = ["2026-01-31", "2026-02-28"];
    env.answer = async () =>
      table(
        { type: "bar" },
        "date",
        [series("a")],
        days.map((d): [string, number] => [d, 1]),
      );
    await show();
    const chart = env.charts[0]!;
    const own = days.map((d) => Date.parse(d));
    expect(chart.marks).toEqual(own);
    const zoom = async (from: string, to: string) => {
      chart.zoom = { start: 10, end: 50, startValue: Date.parse(from), endValue: Date.parse(to) };
      await act(async () => chart.on.datazoom!());
    };
    await zoom("2026-02-05", "2026-02-15");
    expect(chart.marks).toBeNull();
    const draws = chart.options.length;
    document.documentElement.style.setProperty("--accent", "#010203");
    await settle(5);
    expect(chart.options.length).toBeGreaterThan(draws);
    expect(chart.marks).toBeNull();
    document.documentElement.removeAttribute("style");
    await zoom("2026-01-31", "2026-02-15");
    expect(chart.marks).toEqual(own);
  });

  it("a theme change recolours the same chart, merged", async () => {
    await show();
    document.documentElement.style.setProperty("--accent", "#010203");
    await settle(5);
    expect(env.charts).toHaveLength(1);
    expect((env.charts[0]!.options.at(-1)!.color as string[])[0]).toBe("rgb(1, 2, 3)");
    expect(env.charts[0]!.merged.at(-1)).toBe(true);
    document.documentElement.removeAttribute("style");
  });
});

describe("staying current", () => {
  it("over a table: its note or the chart's file, never another file; merged into the same chart", async () => {
    await show();
    await changed(["Notes/Other.md"]);
    await redrawn();
    expect(env.asked).toHaveLength(1);
    env.answer = async () => sales(2);
    await changed(["Notes/Budget.md"]);
    await changed(["Notes/Budget.md"]);
    await redrawn();
    expect(env.asked).toHaveLength(2); // a burst is one request
    env.answer = async () => sales(3);
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.asked).toHaveLength(3);
    expect(env.charts).toHaveLength(1);
    expect(env.charts[0]!.merged).toEqual([false, true, true]);
  });

  it("an answer equal to the one on screen draws nothing", async () => {
    await show();
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.asked).toHaveLength(2);
    expect(env.charts[0]!.options).toHaveLength(1);
  });

  it("a batch during a request is not judged by the source the chart is leaving", async () => {
    await show();
    let answer!: (t: ChartTable) => void;
    env.answer = () => new Promise((r) => (answer = r));
    await changed(["Sales.chart"]); // now it names a table of another note
    await redrawn();
    const source = { link: "[[Plan#^t]]", kind: "table", path: "Notes/Plan.md" };
    await changed(["Notes/Plan.md"]);
    await act(async () => answer({ ...SALES, source }));
    await redrawn();
    expect(env.asked).toHaveLength(3);
  });

  it("over a base: any file", async () => {
    env.answer = async () => BASE;
    await show();
    await changed(["Projects/A.md"]);
    await redrawn();
    expect(env.asked).toHaveLength(2);
  });

  it("another structure is drawn from scratch", async () => {
    await show();
    env.answer = async () => ({
      ...SALES,
      look: { ...SALES.look, type: "line" },
      series: [series("a", "line")],
    });
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.charts[0]!.merged).toEqual([false, false]);
  });

  it("a batch of a workspace that is gone is not this one's", async () => {
    await show();
    await changed(["Sales.chart"], { epoch: 0 });
    await redrawn();
    expect(env.asked).toHaveLength(1);
  });

  it("one request at a time: a change during it asks once more, and the last answer stays", async () => {
    const pending: ((t: ChartTable) => void)[] = [];
    env.answer = () => new Promise((r) => pending.push(r));
    await show();
    await changed(["Sales.chart"]);
    await redrawn();
    await changed(["Sales.chart"]);
    await redrawn();
    expect(pending).toHaveLength(1);
    await act(async () => pending[0]!(SALES));
    await settle(5);
    expect(pending).toHaveLength(2);
    await act(async () => pending[1]!({ ...SALES, warnings: ["newer"] }));
    await settle(5);
    expect(id("chart-warnings")!.textContent).toBe("1 warning");
    expect(pending).toHaveLength(2);
  });

  it("another chart in the tab: the answer of the first is dropped", async () => {
    const pending: Record<string, (t: ChartTable) => void> = {};
    env.answer = (path) => new Promise((r) => (pending[path] = r));
    await show();
    await show(true, "/v/Two.chart");
    await act(async () => pending["Two.chart"]!({ ...SALES, warnings: ["two"] }));
    await act(async () => pending["Sales.chart"]!(SALES));
    await settle(5);
    expect(id("chart-warnings")).not.toBeNull();
  });

  it("an inactive tab waits, and reads once when shown", async () => {
    await show();
    await show(false);
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.asked).toHaveLength(1);
    await show(true);
    expect(env.asked).toHaveLength(2);
    await show(false);
    await show(true);
    expect(env.asked).toHaveLength(2);
  });
});

describe("in a note", () => {
  let touched = 0;
  const note = async (doc: string, at = 0) => {
    touched = 0;
    view = new EditorView({
      parent: el,
      state: EditorState.create({
        doc,
        selection: EditorSelection.single(at),
        extensions: [
          markdown({ extensions: [GFM, prosemarkMarkdownSyntaxExtensions] }),
          editorNotePath.of(() => "/v/Note.md"),
          chartEmbedDecorations(),
          EditorView.updateListener.of((u) => {
            if (u.docChanged || u.selectionSet) touched += 1;
          }),
        ],
      }),
    });
    await settle(5);
    await settle(5);
  };
  const pictures = () => [
    ...document.querySelectorAll<HTMLElement>("[data-chart-embed][role=link]"),
  ];
  const full = () => document.querySelectorAll<HTMLElement>(".writer-chart-fullscreen");

  it("only a line of its own is an embed; a note without one never loads ECharts", async () => {
    await note("- ![[a.chart]]\n\n> ![[a.chart]]\n\nsee ![[a.chart]]\n\n```\n![[a.chart]]\n```\n");
    expect(document.querySelector("[data-chart-embed]")).toBeNull();
    expect(env.asked).toEqual([]);
  });

  it("is a picture: no zoom, no tooltip, no pointer; the box has one height in every state", async () => {
    await note("text\n\n![[Sales.chart|Our sales]]\n\n![[Gone.chart]]\n");
    const [picture] = pictures();
    expect(env.charts[0]!.options[0]).toMatchObject({ dataZoom: [], tooltip: { show: false } });
    expect(id("chart-canvas")!.className).toContain("pointer-events-none");
    expect(id("chart-source")).toBeNull();
    expect(picture!.style.height).toBe("320px");
    env.resolved = { "Missing.chart": null };
    view!.destroy();
    await note("text\n\n![[Missing.chart]]\n");
    const missing = document.querySelector<HTMLElement>("[data-chart-embed]")!;
    expect(missing.textContent).toBe("Chart not found: Missing.chart");
    expect(missing.style.height).toBe("320px");
    // created later: it appears by itself
    env.resolved = {};
    await changed(["Missing.chart"]);
    await settle(10);
    expect(pictures()).toHaveLength(1);
  });

  it("an index being built is a state of its own, and the picture comes with the first scan's end", async () => {
    env.resolveError = `IO error: ${building.message}`;
    await note("text\n\n![[Sales.chart]]\n");
    const box = document.querySelector<HTMLElement>("[data-chart-embed]")!;
    expect(box.textContent).toBe("Indexing the vault");
    env.resolveError = null;
    await changed([], { full: true });
    await settle(10);
    expect(pictures()).toHaveLength(1);
  });

  it("in a tab that is not shown it only remembers it is stale, and asks once when shown", async () => {
    for (const [name, value] of Object.entries(pageSlotProps("file", false))) {
      el.setAttribute(name, String(value));
    }
    await note("text\n\n![[Sales.chart]]\n");
    expect(env.asked).toHaveLength(1);
    await changed(["Sales.chart"]);
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.asked).toHaveLength(1);
    el.setAttribute(PAGE_ACTIVE_ATTR, "true");
    await settle(10);
    expect(env.asked).toHaveLength(2);
    await changed(["Sales.chart"]);
    await redrawn();
    expect(env.asked).toHaveLength(3);
  });

  it("the source line shows, with the picture under it, while the caret is on it", async () => {
    await note("text\n\n![[Sales.chart]]\n", 8);
    expect(view!.dom.querySelector(".cm-content")!.textContent).toContain("![[Sales.chart]]");
    expect(pictures()).toHaveLength(1);
  });

  it("click or Enter opens it full screen, interactive, and Esc closes it; the note is untouched", async () => {
    await note("text\n\n![[Sales.chart]]\n");
    await click(pictures()[0]!);
    await settle(10);
    expect(full()).toHaveLength(1);
    expect(full()[0]!.getAttribute("aria-label")).toBe("Chart Sales");
    expect(env.charts).toHaveLength(2);
    expect((env.charts[1]!.options[0]!.dataZoom as unknown[]).length).toBe(1);
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(full()).toHaveLength(0);
    expect(env.charts[1]!.disposed).toBe(true);
    await act(async () => {
      pictures()[0]!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
      );
    });
    expect(full()).toHaveLength(1);
    expect(touched).toBe(0);
    expect(env.opened).toEqual([]);
  });

  it("Cmd or Ctrl click and middle click open the tab, no full screen", async () => {
    await note("text\n\n![[Sales.chart]]\n");
    await click(pictures()[0]!, { metaKey: true, ctrlKey: true });
    await click(pictures()[0]!, { button: 1 }, "auxclick");
    await settle();
    expect(env.opened).toEqual([
      { path: "/v/Sales.chart", intent: "new" },
      { path: "/v/Sales.chart", intent: "new" },
    ]);
    expect(full()).toHaveLength(0);
  });

  it("the full screen closes when its source opens, and with its note", async () => {
    await note("text\n\n![[Sales.chart]]\n");
    env.resolved = { Budget: "/v/Notes/Budget.md" };
    await click(pictures()[0]!);
    await settle(10);
    await click(full()[0]!.querySelector("[data-testid=chart-source]")!);
    await settle();
    expect(full()).toHaveLength(0);
    expect(env.opened).toEqual([{ path: "/v/Notes/Budget.md", intent: "current" }]);
    await click(pictures()[0]!);
    expect(full()).toHaveLength(1);
    await act(async () => view!.destroy());
    expect(full()).toHaveLength(0);
  });
});
