// The editor's selection mirror (`storeSyncExtension` → the store's per-file `selection` entry)
// and the accessor the agent's auto path reads (`getActiveSelection`): lines and text from the
// in-memory document, null once collapsed, and never a stale entry from a tab switched away.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import {
  getActiveSelection,
  openFileSelection,
  selectionLines,
  updateSelection,
  type OpenFile,
} from "@/hooks/editor-api";
import { EditorPane } from "@/components/editor-area/editor-pane";
import { storeSyncExtension } from "@/components/editor-area/editor-extensions";
import { editorNotePath, liveEditorViews } from "@/lib/editor-views";
import { selectionRefOfView } from "@features/agent/web/lib/selection";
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

function seedFile(path: string, content: string, selection: OpenFile["selection"] = null) {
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
    expect(entry("/v/a.md").selection).toEqual({ from: 4, to: 7 });
    expect(getActiveSelection()).toEqual({
      path: "/v/a.md",
      fromLine: 2,
      toLine: 2,
      text: "two",
    });
    view.dispatch({ selection: { anchor: 4 } });
    expect(entry("/v/a.md").selection).toBeNull();
    expect(getActiveSelection()).toBeNull();
  });

  it("takes the lines and text from the in-memory document, so unsaved edits count", () => {
    seedFile("/v/a.md", "one\ntwo\nthree", { from: 4, to: 7 });
    setActive("/v/a.md");
    // the document grew after the selection was mirrored (an edit without a selection change)
    seedFile("/v/a.md", "one\ntwo\nthree\nfour", { from: 4, to: 7 });
    expect(getActiveSelection()).toEqual({
      path: "/v/a.md",
      fromLine: 2,
      toLine: 2,
      text: "two",
    });
  });

  it("a swap clears the outgoing and the incoming mirror, so nothing stale ships", () => {
    seedFile("/v/a.md", "alpha beta");
    seedFile("/v/b.md", "x y");
    setActive("/v/a.md");
    let path = "/v/a.md";
    const view = editor("alpha beta", () => path);
    view.dispatch({ selection: { anchor: 0, head: 5 } });
    expect(entry("/v/a.md").selection).toEqual({ from: 0, to: 5 });
    // the tab switch: one swap transaction, a "writer" userEvent, the caret restored collapsed
    path = "/v/b.md";
    setActive("/v/b.md");
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: "x y" },
      selection: { anchor: 1 },
      userEvent: "writer.swap",
    });
    expect(entry("/v/a.md").selection).toBeNull();
    expect(entry("/v/b.md").selection).toBeNull();
    expect(getActiveSelection()).toBeNull();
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
    expect(entry("/v/b.md").selection).toBeNull();
  });

  it("clears when the store is told the view went away", () => {
    seedFile("/v/a.md", "alpha beta", { from: 0, to: 5 });
    setActive("/v/a.md");
    expect(getActiveSelection()).not.toBeNull();
    updateSelection("/v/a.md", null);
    expect(getActiveSelection()).toBeNull();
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
    expect(getActiveSelection()).toEqual({ path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" });
    // the twin tab is switched to: its editor holds no selection, so nothing ships
    render(false);
    expect(getActiveSelection()).toBeNull();
    // back to the first pane: its own selection is re-asserted, not remembered stale
    render(true);
    expect(getActiveSelection()).toEqual({ path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" });
    // the second pane's own selection wins once it is the active one
    act(() => second!.dispatch({ selection: { anchor: 0, head: 3 } }));
    render(false);
    expect(getActiveSelection()).toEqual({ path: "/v/a.md", fromLine: 1, toLine: 1, text: "one" });
  });
});

describe("openFileSelection", () => {
  it("clamps offsets that an earlier edit shrank past and refuses a collapsed range", () => {
    expect(
      openFileSelection({ path: "/v/a.md", content: "ab", selection: { from: 1, to: 5 } }),
    ).toEqual({ path: "/v/a.md", fromLine: 1, toLine: 1, text: "b" });
    expect(
      openFileSelection({ path: "/v/a.md", content: "ab", selection: { from: 2, to: 2 } }),
    ).toBeNull();
    expect(openFileSelection({ path: "/v/a.md", content: "ab", selection: null })).toBeNull();
  });

  it("counts lines of a multi-line selection", () => {
    expect(
      openFileSelection({
        path: "/v/a.md",
        content: "one\ntwo\nthree\nfour",
        selection: { from: 4, to: 13 },
      }),
    ).toEqual({ path: "/v/a.md", fromLine: 2, toLine: 3, text: "two\nthree" });
  });
});

describe("selectionLines, the one line computation", () => {
  it("numbers CRLF content like LF and both call paths agree", () => {
    const content = "one\r\ntwo\r\nthree";
    const from = content.indexOf("two");
    expect(selectionLines(content, from, from + 3)).toEqual({ fromLine: 2, toLine: 2 });
    // the store mirror and the pin's view both go through it
    expect(
      openFileSelection({ path: "/v/a.md", content, selection: { from, to: from + 3 } }),
    ).toEqual({ path: "/v/a.md", fromLine: 2, toLine: 2, text: "two" });
    const view = new EditorView({
      state: EditorState.create({
        doc: "one\ntwo\nthree",
        extensions: [storeSyncExtension(() => "/v/a.md"), editorNotePath.of(() => "/v/a.md")],
      }),
    });
    views.push(view);
    const inView = view.state.doc.toString().indexOf("two");
    view.dispatch({ selection: { anchor: inView, head: inView + 3 } });
    expect(selectionRefOfView(view, "/v")).toEqual({
      kind: "selection",
      path: "a.md",
      text: "two",
      fromLine: 2,
      toLine: 2,
    });
  });
});
