// The editor's selection mirror (`storeSyncExtension` → the store's per-file `selections` entry)
// and the accessor the agent's auto path reads (`getActiveSelections`): lines and text from the
// in-memory document, null once collapsed, and never a stale entry from a tab switched away.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import {
  getActiveSelections,
  openFileSelections,
  selectionsOf,
  updateSelections,
  type OpenFile,
} from "@/hooks/editor-api";
import { EditorPane } from "@/components/editor-area/editor-pane";
import { storeSyncExtension } from "@/components/editor-area/editor-extensions";
import { editorNotePath, liveEditorViews } from "@/lib/editor-views";
import { selectionRefsOfView } from "@features/agent/web/lib/selection";
import { useEditorStore } from "@/stores/editor-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const views: EditorView[] = [];
afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  useEditorStore.setState({
    openFiles: new Map(),
    tabs: [],
    activeTabId: null,
    activeFilePath: null,
  } as never);
});

function seedFile(path: string, content: string, selections: OpenFile["selections"] = []) {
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
      selections,
      displayDate: null,
      stats: { words: 0, characters: 0, paragraphs: 0 },
    });
    return { openFiles };
  });
}

const entry = (path: string) => useEditorStore.getState().openFiles.get(path)!;
const setActive = (path: string | null) =>
  useEditorStore.setState({ activeFilePath: path } as never);

function editor(doc: string, getPath: () => string): EditorView {
  const view = new EditorView({
    state: EditorState.create({ doc, extensions: [storeSyncExtension(getPath)] }),
    parent: document.body,
  });
  views.push(view);
  return view;
}

describe("the selection mirror", () => {
  it("reports a selection on selectionSet and clears it on collapse", () => {
    seedFile("/v/a.md", "one\ntwo\nthree");
    setActive("/v/a.md");
    let path = "/v/a.md";
    const view = editor("one\ntwo\nthree", () => path);
    view.dispatch({ selection: { anchor: 4, head: 7 } }); // "two"
    expect(entry("/v/a.md").selections).toEqual([{ from: 4, to: 7 }]);
    expect(getActiveSelections()).toEqual([
      { path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" },
    ]);
    view.dispatch({ selection: { anchor: 4 } });
    expect(entry("/v/a.md").selections).toEqual([]);
    expect(getActiveSelections()).toEqual([]);
  });

  it("takes the lines and text from the in-memory document, so unsaved edits count", () => {
    seedFile("/v/a.md", "one\ntwo\nthree", [{ from: 4, to: 7 }]);
    setActive("/v/a.md");
    // the document grew after the selection was mirrored (an edit without a selection change)
    seedFile("/v/a.md", "one\ntwo\nthree\nfour", [{ from: 4, to: 7 }]);
    expect(getActiveSelections()).toEqual([
      { path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" },
    ]);
  });

  it("a swap clears the outgoing and the incoming mirror, so nothing stale ships", () => {
    seedFile("/v/a.md", "alpha beta");
    seedFile("/v/b.md", "x y");
    setActive("/v/a.md");
    let path = "/v/a.md";
    const view = editor("alpha beta", () => path);
    view.dispatch({ selection: { anchor: 0, head: 5 } });
    expect(entry("/v/a.md").selections).toEqual([{ from: 0, to: 5 }]);
    // the tab switch: one swap transaction, a "writer" userEvent, the caret restored collapsed
    path = "/v/b.md";
    setActive("/v/b.md");
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: "x y" },
      selection: { anchor: 1 },
      userEvent: "writer.swap",
    });
    expect(entry("/v/a.md").selections).toEqual([]);
    expect(entry("/v/b.md").selections).toEqual([]);
    expect(getActiveSelections()).toEqual([]);
  });

  it("the swap skip keeps a restore from writing a selection", () => {
    seedFile("/v/b.md", "x y");
    setActive("/v/b.md");
    let path = "/v/b.md";
    const view = editor("x y", () => path);
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: "x y z" },
      selection: { anchor: 0, head: 5 },
      userEvent: "writer.swap",
    });
    expect(entry("/v/b.md").selections).toEqual([]);
  });

  it("clears when the store is told the view went away", () => {
    seedFile("/v/a.md", "alpha beta", [{ from: 0, to: 5 }]);
    setActive("/v/a.md");
    expect(getActiveSelections()).toHaveLength(1);
    updateSelections("/v/a.md", []);
    expect(getActiveSelections()).toEqual([]);
  });
});

describe("two panes on one file (editors are per tab, the mirror is per path)", () => {
  let container: HTMLElement;
  let root: Root;
  const seed = (path: string) => seedFile(path, "one\ntwo\nthree");
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("activating a pane re-asserts its own selection, so the hidden twin cannot ship", () => {
    seed("/v/a.md");
    setActive("/v/a.md");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    const before = liveEditorViews.size;
    const render = (firstActive: boolean) =>
      act(() =>
        root.render(
          <>
            <EditorPane path="/v/a.md" isActive={firstActive} />
            <EditorPane path="/v/a.md" isActive={!firstActive} />
          </>,
        ),
      );
    render(true);
    const [first, second] = [...liveEditorViews.keys()].slice(before);
    act(() => first!.dispatch({ selection: { anchor: 4, head: 7 } }));
    expect(getActiveSelections()).toEqual([
      { path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" },
    ]);
    // the twin tab is switched to: its editor holds no selection, so nothing ships
    render(false);
    expect(getActiveSelections()).toEqual([]);
    // back to the first pane: its own selection is re-asserted, not remembered stale
    render(true);
    expect(getActiveSelections()).toEqual([
      { path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" },
    ]);
    // the second pane's own selection wins once it is the active one
    act(() => second!.dispatch({ selection: { anchor: 0, head: 3 } }));
    render(false);
    expect(getActiveSelections()).toEqual([
      { path: "/v/a.md", fromLine: 1, toLine: 1, text: "one" },
    ]);
  });
});

describe("openFileSelections", () => {
  it("clamps offsets that an earlier edit shrank past and skips collapsed ranges", () => {
    const file = { path: "/v/a.md", content: "ab" };
    expect(openFileSelections({ ...file, selections: [{ from: 1, to: 5 }] })).toEqual([
      { path: "/v/a.md", fromLine: 1, toLine: 1, text: "b" },
    ]);
    expect(openFileSelections({ ...file, selections: [{ from: 2, to: 2 }] })).toEqual([]);
    expect(openFileSelections({ ...file, selections: [] })).toEqual([]);
  });

  it("counts lines of a multi-line range and keeps one entry per range, in order", () => {
    expect(
      openFileSelections({
        path: "/v/a.md",
        content: "one\ntwo\nthree\nfour",
        selections: [
          { from: 4, to: 13 },
          { from: 14, to: 18 },
        ],
      }),
    ).toEqual([
      { path: "/v/a.md", fromLine: 2, toLine: 3, text: "two\nthree" },
      { path: "/v/a.md", fromLine: 4, toLine: 4, text: "four" },
    ]);
  });
});

const one = (content: string, r: { from: number; to: number }) =>
  selectionsOf("/v/a.md", content, [r])[0]!;

describe("lines for many ranges", () => {
  const range = (i: number) => ({ from: i * 4, to: i * 4 + 3 });

  it("counts every range's lines in one pass, in order, matching the single-range answer", () => {
    const content = Array.from({ length: 20 }, (_, i) => `l${String(i).padStart(2, "0")}`).join(
      "\n",
    );
    const ranges = Array.from({ length: 20 }, (_, i) => range(i));
    const all = selectionsOf("/v/a.md", content, ranges);
    expect(all.map((s) => s.fromLine)).toEqual(ranges.map((_, i) => i + 1));
    all.forEach((s, i) => expect(s).toEqual(one(content, ranges[i]!)));
    // two ranges on one line keep their own text
    expect(
      selectionsOf("/v/a.md", "alpha beta gamma", [
        { from: 0, to: 5 },
        { from: 11, to: 16 },
      ]).map((s) => [s.fromLine, s.toLine, s.text]),
    ).toEqual([
      [1, 1, "alpha"],
      [1, 1, "gamma"],
    ]);
  });
});

describe("several ranges in one note", () => {
  it("mirrors every non-empty range in document order and drops the empty ones", () => {
    seedFile("/v/a.md", "one\ntwo\nthree\nfour");
    setActive("/v/a.md");
    const view = new EditorView({
      state: EditorState.create({
        doc: "one\ntwo\nthree\nfour",
        extensions: [
          EditorState.allowMultipleSelections.of(true),
          storeSyncExtension(() => "/v/a.md"),
          editorNotePath.of(() => "/v/a.md"),
        ],
      }),
      parent: document.body,
    });
    views.push(view);
    view.dispatch({
      selection: EditorSelection.create([
        EditorSelection.range(14, 18), // "four"
        EditorSelection.range(4, 7), // "two"
        EditorSelection.cursor(0),
      ]),
    });
    expect(entry("/v/a.md").selections).toEqual([
      { from: 4, to: 7 },
      { from: 14, to: 18 },
    ]);
    expect(getActiveSelections().map((s) => [s.fromLine, s.text])).toEqual([
      [2, "two"],
      [4, "four"],
    ]);
    expect(selectionRefsOfView(view, "/v").map((r) => [r.fromLine, r.toLine, r.text])).toEqual([
      [2, 2, "two"],
      [4, 4, "four"],
    ]);
  });
});

describe("selectionsOf, the one line computation", () => {
  it("numbers CRLF content like LF and both call paths agree", () => {
    const content = "one\r\ntwo\r\nthree";
    const from = content.indexOf("two");
    expect(one(content, { from, to: from + 3 })).toMatchObject({
      fromLine: 2,
      toLine: 2,
    });
    // the store mirror and the pin's view both go through it
    expect(one(content, { from, to: from + 3 })).toEqual({
      path: "/v/a.md",
      fromLine: 2,
      toLine: 2,
      text: "two",
    });
    const view = new EditorView({
      state: EditorState.create({
        doc: "one\ntwo\nthree",
        extensions: [storeSyncExtension(() => "/v/a.md"), editorNotePath.of(() => "/v/a.md")],
      }),
    });
    views.push(view);
    const inView = view.state.doc.toString().indexOf("two");
    view.dispatch({ selection: { anchor: inView, head: inView + 3 } });
    expect(selectionRefsOfView(view, "/v")).toEqual([
      { kind: "selection", path: "a.md", text: "two", fromLine: 2, toLine: 2 },
    ]);
  });
});
