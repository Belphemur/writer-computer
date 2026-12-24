// Search in a view (SPECs/obsidian-bases-spec.md "Search in a view"): the pure filter, then the base
// tab's box over every view type, Escape, the Cmd+F command and that nothing is ever written.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("../web/lib/row-index", async (orig) => {
  const real = await orig<typeof import("../web/lib/row-index")>();
  return { ...real, indexRows: vi.fn(real.indexRows) };
});
vi.mock("@/lib/content-search", { spy: true });
vi.mock("../web/ipc", () => ({
  baseList: vi.fn(),
  baseRead: vi.fn(),
  baseQuery: vi.fn(),
  baseQueryText: vi.fn(),
  noteProperties: vi.fn(),
  notePropertySet: vi.fn(),
  notePropertyRemove: vi.fn(),
  baseEval: vi.fn(),
  indexProperties: vi.fn(),
  baseWriteText: vi.fn(),
}));

import { BaseView } from "../web/view";
import { useBaseEdits } from "../web/view/use-base-edits";
import { REQUERY_DEBOUNCE_MS } from "../web/view/use-base-query";
import * as rowIndex from "../web/lib/row-index";
import { filterResult, summariesMasked } from "../web/lib/row-search";
import { activeSearch } from "../web/lib/search-controller";
import * as ipc from "../web/ipc";
import { onIndexChanged, type IndexChangedPayload } from "@/lib/content-search";
import type { BaseQueryResult, Row } from "../web/lib/types";
import { useEditorStore } from "@/stores/editor-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import {
  BASE_PATH,
  baseDocument,
  baseView,
  column,
  str,
  date,
  nul,
  taskResult,
} from "./helpers/bases-fixtures";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** Rows: name, status, note. Two carry accents; the file name differs from the first cell. */
function rowsResult(type = "table", grouped = false): BaseQueryResult {
  const columns = [column("file.name", "Name"), column("status", "Status"), column("note", "Note")];
  const rows: Row[] = [
    { path: "Notes/cafe-au-lait.md", cells: [str("Café"), str("open"), str("blue")] },
    { path: "Notes/mate.md", cells: [str("Maté"), str("open"), str("green")] },
    { path: "Notes/tea.md", cells: [str("Tea"), str("done"), str("green leaf")] },
  ];
  return {
    view: { name: "V", type, index: 0 },
    availableViews: ["V"],
    columns,
    rows,
    groups: grouped
      ? [
          {
            key: str("open"),
            start: 0,
            len: 2,
            summaries: [{ type: "number", value: 2, display: "2" }, null, null],
          },
          { key: str("done"), start: 2, len: 1, summaries: [null, null, null] },
        ]
      : null,
    summaries: [null, null, null],
    totalMatched: rows.length,
    error: null,
    warnings: [],
  };
}

describe("filterResult", () => {
  const result = rowsResult();
  const names = (q: string) => filterResult(result, 3, q).rows.map((r) => r.path);

  it("keeps the same object for a blank query", () => {
    expect(filterResult(result, 3, "  ")).toBe(result);
  });
  it("ignores case and accents in text and query", () => {
    expect(names("CAFE")).toEqual(["Notes/cafe-au-lait.md"]);
    expect(names("café")).toEqual(["Notes/cafe-au-lait.md"]);
    expect(names("mate")).toEqual(["Notes/mate.md"]);
  });
  it("needs every word, found in different columns", () => {
    expect(names("open blue")).toEqual(["Notes/cafe-au-lait.md"]);
    expect(names("green open")).toEqual(["Notes/mate.md"]);
    expect(names("open done")).toEqual([]);
  });
  it("matches the file name", () => {
    expect(names("au lait")).toEqual(["Notes/cafe-au-lait.md"]);
  });
  it("searches only the shown columns", () => {
    expect(filterResult(rowsResult(), 2, "blue").rows).toEqual([]);
  });
  it("narrows groups, drops empty ones and masks summaries", () => {
    const grouped = rowsResult("table", true);
    const out = filterResult(grouped, 3, "tea");
    expect(out.groups).toEqual([
      expect.objectContaining({ start: 0, len: 1, summaries: [null, null, null] }),
    ]);
    const open = filterResult(grouped, 3, "mate");
    expect(open.groups!.map((g) => [g.key.display, g.start, g.len])).toEqual([["open", 0, 1]]);
    expect(open.groups![0]!.summaries).toEqual([null, null, null]);
    expect(open.summaries.every((x) => x === null)).toBe(true);
    expect(summariesMasked(open)).toBe(true);
    expect(summariesMasked(grouped)).toBe(false);
  });
});

let host: HTMLDivElement;
let root: Root;
let current: BaseQueryResult;

function stubLayout(height = 400, width = 900) {
  for (const [name, value] of [
    ["clientHeight", height],
    ["clientWidth", width],
  ] as const)
    Object.defineProperty(HTMLElement.prototype, name, { configurable: true, get: () => value });
}
async function flush(ms = 0) {
  await act(async () => {
    await new Promise((r) => setTimeout(r, ms));
  });
}
async function mount(result: BaseQueryResult, active = true) {
  current = result;
  vi.mocked(ipc.baseRead).mockResolvedValue({
    text: "views: []\n",
    document: baseDocument({ views: [baseView({ type: result.view.type, name: "V" })] }),
    error: null,
  });
  vi.mocked(ipc.baseQuery).mockImplementation(async () => current);
  await act(async () => {
    root.render(
      <BaseView location={{ kind: "base", path: BASE_PATH }} isActive={active} tabId="tab-1" />,
    );
  });
  await flush();
  await flush();
}
async function type(value: string) {
  const el = input();
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await flush();
}
async function escape() {
  await act(async () => {
    input().dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
  });
  await flush();
}
const input = () => host.querySelector<HTMLInputElement>("[data-base-search]")!;
const text = () => host.querySelector("[data-base-view]")!.textContent ?? "";
const count = () => host.querySelector("[data-base-count]")?.textContent;

beforeEach(() => {
  vi.clearAllMocks();
  stubLayout();
  vi.mocked(onIndexChanged).mockResolvedValue(() => {});
  vi.mocked(ipc.indexProperties).mockResolvedValue([]);
  vi.mocked(ipc.noteProperties).mockResolvedValue({
    properties: {},
    order: [],
    types: {},
    error: null,
  });
  useWorkspaceStore.setState({ root: "/vault", workspaceEpoch: 1 });
  useEditorStore.setState({
    openFiles: new Map(),
    tabs: [{ id: "tab-1", location: { kind: "base", path: BASE_PATH }, back: [], forward: [] }],
    activeTabId: "tab-1",
    activeFilePath: null,
  });
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
});

describe.each(["table", "cards", "list"])("search box in a %s view", (type_) => {
  it("filters the rows live and restores them when cleared", async () => {
    await mount(rowsResult(type_));
    expect(text()).toContain("Tea");
    expect(count()).toBe("3 results");
    await type("cafe");
    expect(text()).toContain("Café");
    expect(text()).not.toContain("Tea");
    expect(text()).not.toContain("Maté");
    expect(count()).toBe("1 of 3");
    await type("green leaf");
    expect(text()).toContain("Tea");
    expect(text()).not.toContain("Maté");
    await type("");
    expect(text()).toContain("Maté");
    expect(text()).toContain("Tea");
  });

  it("says No matches in the body", async () => {
    await mount(rowsResult(type_));
    await type("zzz");
    expect(host.querySelector("[data-base-no-matches]")?.textContent).toBe("No matches");
    expect(text()).not.toContain("Tea");
    expect(host.querySelector("[data-base-toolbar]")).not.toBeNull();
  });
});

describe("search box behaviour", () => {
  it("Escape clears the text first, then leaves the field", async () => {
    await mount(rowsResult());
    input().focus();
    await type("tea");
    await escape();
    expect(input().value).toBe("");
    expect(document.activeElement).toBe(input());
    expect(text()).toContain("Maté");
    await escape();
    expect(document.activeElement).not.toBe(input());
    expect(document.activeElement).toBe(host.querySelector("[data-base-view]"));
  });

  it("the Search in base command focuses the box of the active tab only", async () => {
    await mount(rowsResult());
    expect(activeSearch()).not.toBeNull();
    act(() => activeSearch()!.focus());
    expect(document.activeElement).toBe(input());
  });

  it("an inactive tab registers no command target", async () => {
    await mount(rowsResult(), false);
    expect(activeSearch()).toBeNull();
  });

  it("keeps the filter across a real requery and never writes anything", async () => {
    let onIndex: ((e: IndexChangedPayload) => void) | null = null;
    vi.mocked(onIndexChanged).mockImplementation(async (h) => {
      onIndex = h;
      return () => {};
    });
    await mount(taskResult());
    await type("beta");
    expect(host.querySelectorAll("[data-row-path]").length).toBe(1);
    const base = taskResult();
    current = {
      ...base,
      rows: [
        ...base.rows,
        {
          path: "Tasks/betamax.md",
          cells: [str("betamax"), str("open"), nul(), nul(), nul(), nul()],
        },
        { path: "Tasks/delta.md", cells: [str("delta"), str("open"), nul(), nul(), nul(), nul()] },
      ],
    };
    const queries = vi.mocked(ipc.baseQuery).mock.calls.length;
    await act(async () => onIndex!({ epoch: 1, root: "/vault", paths: [], full: true }));
    await flush(REQUERY_DEBOUNCE_MS + 100);
    expect(vi.mocked(ipc.baseQuery).mock.calls.length).toBeGreaterThan(queries);
    expect(
      [...host.querySelectorAll("[data-row-path]")].map((r) => r.getAttribute("data-row-path")),
    ).toEqual(["Tasks/beta.md", "Tasks/betamax.md"]);
    expect(input().value).toBe("beta");
    expect(ipc.baseWriteText).not.toHaveBeenCalled();
    expect(ipc.notePropertySet).not.toHaveBeenCalled();
    expect(ipc.notePropertyRemove).not.toHaveBeenCalled();
  });

  it("another base opened in the tab starts with an empty box", async () => {
    await mount(rowsResult());
    await type("tea");
    expect(text()).not.toContain("Maté");
    await act(async () => {
      root.render(
        <BaseView location={{ kind: "base", path: "/vault/Other.base" }} isActive tabId="tab-1" />,
      );
    });
    await flush();
    await flush();
    expect(input().value).toBe("");
    expect(text()).toContain("Maté");
    expect(text()).toContain("Tea");
  });

  it("builds no index while the box is empty, and one per result when typing", async () => {
    const indexRows = vi.mocked(rowIndex.indexRows);
    indexRows.mockClear();
    await mount(rowsResult());
    expect(indexRows).not.toHaveBeenCalled();
    await type("t");
    await type("te");
    await type("tea");
    expect(indexRows).toHaveBeenCalledTimes(1);
  });

  it("the count reads N of M while searching, and keeps the limit's total otherwise", async () => {
    await mount({ ...rowsResult(), totalMatched: 10 });
    expect(count()).toBe("3 results of 10");
    await type("tea");
    expect(count()).toBe("1 of 3");
    await type("");
    expect(count()).toBe("3 results of 10");
  });

  it("summaries stay as a muted dash with a tooltip while searching", async () => {
    const grouped = rowsResult("table", true);
    const withFooter = {
      ...grouped,
      columns: grouped.columns.map((c, i) => (i === 0 ? { ...c, summary: "Count" } : c)),
      groups: null,
      summaries: [{ type: "number" as const, value: 3, display: "3" }, null, null],
    };
    await mount(withFooter);
    expect(host.querySelector("[data-summary-cell]")?.textContent).toContain("3");
    await type("tea");
    const cell = host.querySelector("[data-summary-cell]")!;
    expect(cell.textContent).toContain("—");
    expect(cell.getAttribute("title")).toBe("Summaries cover all rows");
  });
});

describe("cell edits on a filtered view", () => {
  let edits: ReturnType<typeof useBaseEdits>;
  function Harness({ full, shown }: { full: BaseQueryResult; shown: BaseQueryResult }) {
    edits = useBaseEdits({ result: shown, fullResult: full, refresh: async () => {} });
    return null;
  }
  async function mountHarness(full: BaseQueryResult, query: string) {
    const shown = filterResult(full, full.columns.length, query);
    await act(async () => root.render(<Harness full={full} shown={shown} />));
  }

  it("writes to the note of the filtered row", async () => {
    await mountHarness(taskResult(), "beta");
    await act(async () => void edits.commitText(0, 1, "text", "waiting"));
    await flush();
    expect(ipc.notePropertySet).toHaveBeenCalledWith(
      expect.objectContaining({ path: "/vault/Tasks/beta.md", name: "status", value: "waiting" }),
    );
  });

  it("guesses an empty cell's type from all rows, not the visible ones", async () => {
    const columns = [column("file.name", "Name"), column("due", "Due")];
    const full: BaseQueryResult = {
      ...taskResult(),
      columns,
      rows: [
        { path: "Notes/a.md", cells: [str("a"), date("2024-01-05")] },
        { path: "Notes/b.md", cells: [str("b"), nul()] },
        { path: "Notes/c.md", cells: [str("c"), nul()] },
      ],
      summaries: [null, null],
    };
    await mountHarness(full, "b");
    let begun: Awaited<ReturnType<typeof edits.beginEdit>> | undefined;
    await act(async () => {
      begun = await edits.beginEdit(0, 1);
    });
    expect(begun).toMatchObject({ ok: true, kind: "date" });
    await act(async () => void edits.commitText(0, 1, "date", "2024-03-01"));
    await flush();
    expect(ipc.notePropertySet).toHaveBeenCalledWith(
      expect.objectContaining({ path: "/vault/Notes/b.md", name: "due", valueType: "date" }),
    );
  });
});
