// Text dragged out of a note's editor onto the composer pins as "Add selection to chat" does:
// the source rides the drag (set at dragstart, lines from the document), the drop calls the one
// pin entry, sending shows the blockquote and the exact lines. Foreign text and files are not
// taken by the pin.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { composerText, composerView } from "@features/agent/tests/helpers/agent-composer";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { AgentPane } from "@features/agent/web/components/agent-pane";
import { UserTurnCard } from "@features/agent/web/components/user-turn-card";
import { buildPrompt } from "@features/agent/web/lib/context-text";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useEditorNoticeStore } from "@/components/editor-area/editor-notice-store";
import { MAX_SELECTION_RANGES } from "@/hooks/editor-api";
import { attachSelectionsToDraft } from "@features/agent/web/lib/attach-notes";
import { attachChatFiles } from "@features/agent/web/lib/chat-files";
import { editorNotePath } from "@/lib/editor-views";
import { editorSelectionDragExtension } from "@/components/editor-area/editor-selection-drag";
import {
  EDITOR_DRAG_MIME,
  EDITOR_DRAG_TOO_MANY_MIME,
  activeEditorDrag,
  END_BACKSTOP_MS,
  editorDragSourceOf,
} from "@/lib/editor-drag-source";
import { createOsDropHandler } from "@/lib/os-drop";
import { useEditorStore } from "@/stores/editor-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

vi.mock("@features/agent/web/lib/chat-files", async (orig) => ({
  ...(await orig<typeof import("@features/agent/web/lib/chat-files")>()),
  attachChatFiles: vi.fn(async () => ({
    refs: [],
    mentions: [{ kind: "note", path: "assets/a.png" }],
    notices: [],
  })),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** The part of DataTransfer the code reads. */
function transfer(data: Record<string, string> = {}, files: File[] = []) {
  const store = new Map(Object.entries(data));
  return {
    setData: (k: string, v: string) => void store.set(k, v),
    getData: (k: string) => store.get(k) ?? "",
    setDragImage: () => {},
    get types() {
      return [...store.keys(), ...(files.length ? ["Files"] : [])];
    },
    files,
    items: [],
    effectAllowed: "all",
  } as unknown as DataTransfer;
}
function dragEvent(type: string, dataTransfer: DataTransfer) {
  const e = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(e, "dataTransfer", { value: dataTransfer });
  return e;
}

describe("drag editor text onto the composer", () => {
  let container: HTMLElement;
  let root: Root;
  let mock: ReturnType<typeof createMockAgentClient>;
  const box = () => container.querySelector<HTMLElement>("[data-agent-composer-box]")!;
  const id = () => useAgentStore.getState().activeChatId!;
  const mentions = () => useAgentStore.getState().drafts[id()]?.mentions ?? [];

  /** An editor over `doc` with the ranges selected (`[from, to]` pairs), the drag started on
   *  `target` (default the content): the drag's data. */
  function dragFromEditor(
    doc: string,
    ranges: [number, number][],
    path = "/v/Notes/Plan.md",
    target?: (view: EditorView) => Element,
  ) {
    const view = new EditorView({
      state: EditorState.create({
        doc,
        selection: EditorSelection.create(ranges.map(([a, b]) => EditorSelection.range(a, b))),
        extensions: [
          EditorState.allowMultipleSelections.of(true),
          editorNotePath.of(() => path),
          editorSelectionDragExtension(),
        ],
      }),
      parent: document.body,
    });
    const dt = transfer({
      "text/plain": doc.slice(ranges[0]![0], ranges[0]![1]),
      Text: doc.slice(ranges[0]![0], ranges[0]![1]),
    });
    (target?.(view) ?? view.contentDOM).dispatchEvent(dragEvent("dragstart", dt));
    view.destroy();
    return dt;
  }
  const drop = (target: Element, dt: DataTransfer) => {
    const e = dragEvent("drop", dt);
    act(() => void target.dispatchEvent(e));
    return e;
  };

  beforeEach(async () => {
    mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
    configureAgentRuntimeForTests(mock);
    act(() => {
      useWorkspaceStore.setState({ root: "/v" } as never);
      useEditorStore.setState({ activeFilePath: null } as never);
    });
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null, drafts: {}, notes: {} });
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

  it("a drag from the editor carries the source: path, 1-based lines, the text", () => {
    const doc = "one\ntwo words\nthree\nfour";
    const dt = dragFromEditor(doc, [[8, 19]]); // "words\nthree" starts mid-line 2
    expect(dt.getData(EDITOR_DRAG_MIME)).not.toBe("");
    expect(editorDragSourceOf(dt)).toEqual([
      { path: "/v/Notes/Plan.md", fromLine: 2, toLine: 3, text: "words\nthree" },
    ]);
    expect(dt.getData("text/plain")).toBe("words\nthree"); // the plain flavour stays
  });

  it("a collapsed selection adds no source", () => {
    expect(dragFromEditor("abc", [[1, 1]]).getData(EDITOR_DRAG_MIME)).toBe("");
  });

  it("a drag of a draggable element (an image widget) adds no source", () => {
    const dt = dragFromEditor("alpha beta", [[0, 5]], "/v/Notes/Plan.md", (view) => {
      const img = document.createElement("img");
      img.draggable = true;
      view.contentDOM.appendChild(img);
      return img;
    });
    expect(dt.getData(EDITOR_DRAG_MIME)).toBe("");
  });

  it("an armed press (macOS: the content element made draggable) still carries the source", () => {
    const dt = dragFromEditor("alpha beta", [[0, 5]], "/v/Notes/Plan.md", (view) => {
      view.contentDOM.draggable = true;
      return view.contentDOM;
    });
    expect(editorDragSourceOf(dt)).toEqual([
      { path: "/v/Notes/Plan.md", fromLine: 1, toLine: 1, text: "alpha" },
    ]);
  });

  it("a note outside the vault adds no source, so its drop is plain text", () => {
    const dt = dragFromEditor("alpha", [[0, 3]], "/elsewhere/x.md");
    expect(dt.getData(EDITOR_DRAG_MIME)).toBe("");
    const view = composerView(container);
    view.posAtCoords = () => 0;
    drop(view.contentDOM, dt);
    expect(mentions()).toEqual([]);
    expect(composerText(view)).toBe("alp");
  });

  it("the decoder refuses a payload whose lines disagree with its text", () => {
    const bad = (p: object) =>
      editorDragSourceOf(transfer({ [EDITOR_DRAG_MIME]: JSON.stringify([p]) }));
    const ok = { path: "/v/a.md", fromLine: 2, toLine: 3, text: "a\nb" };
    expect(bad(ok)).toHaveLength(1);
    expect(bad({ ...ok, toLine: 2 })).toEqual([]); // two lines of text, one line claimed
    expect(bad({ ...ok, toLine: 4 })).toEqual([]);
    expect(bad({ ...ok, fromLine: 0 })).toEqual([]);
    expect(editorDragSourceOf(transfer({ [EDITOR_DRAG_MIME]: JSON.stringify(ok) }))).toEqual([]); // not a list
  });

  it("dropping on the composer pins with the exact lines, then sending shows the blockquote", async () => {
    const dt = dragFromEditor("one\ntwo words\nthree\nfour", [[8, 19]]);
    const enter = dragEvent("dragenter", dt);
    act(() => void box().dispatchEvent(enter));
    const over = dragEvent("dragover", dt);
    act(() => void box().dispatchEvent(over));
    expect(over.defaultPrevented).toBe(true);
    expect(box().hasAttribute("data-drop-active")).toBe(true);

    const e = drop(box(), dt);
    expect(e.defaultPrevented).toBe(true);
    expect(box().hasAttribute("data-drop-active")).toBe(false);
    const pin = {
      kind: "selection",
      path: "Notes/Plan.md",
      text: "words\nthree",
      fromLine: 2,
      toLine: 3,
    };
    expect(mentions()).toEqual([pin]);
    expect(composerText(composerView(container))).toBe(""); // nothing inserted

    // same snapshot dropped twice is one pin
    drop(box(), dt);
    expect(mentions()).toEqual([pin]);

    const send = vi.spyOn(mock, "send");
    useAgentStore.getState().setDraft(id(), { text: "tighten", activeNote: false });
    await act(async () => await useAgentStore.getState().sendMessage("tighten"));
    expect(send.mock.calls[0]![0].context).toEqual([pin]);
    const prompt = buildPrompt({ text: "tighten", refs: [pin as never], cwd: "/v" });
    expect(prompt).toContain("lines 2-3:\n  words\n  three");

    const card = document.createElement("div");
    document.body.appendChild(card);
    const cardRoot = createRoot(card);
    act(() =>
      cardRoot.render(
        <UserTurnCard
          message={{ messageId: "m", text: "tighten", context: [pin], ts: 0 } as never}
        />,
      ),
    );
    const quote = card.querySelector("[data-agent-selection]")!;
    expect(quote.querySelector("button")!.textContent).toBe("Plan L2-3");
    expect(quote.textContent).toContain("words\nthree");
    act(() => cardRoot.unmount());
    card.remove();
    await mock.idle(id());
  });

  // The real window gives the webview no HTML5 drag events (wry answers the OS drag itself): the
  // drop arrives as Tauri's drag-drop event, a position and no paths. jsdom's rects are all zero,
  // so (0, 0) is "over the composer".
  describe("through the OS drop dispatcher (what a real window delivers)", () => {
    const osDrop = (type: "enter" | "over" | "drop") =>
      createOsDropHandler("macos")({ type, paths: [], position: { x: 0, y: 0 } } as never);

    it("a drop with no paths pins the dragged note text, with its exact lines", () => {
      dragFromEditor("one\ntwo words\nthree\nfour", [[8, 19]]);
      act(() => osDrop("enter"));
      expect(box().hasAttribute("data-drop-active")).toBe(true);
      act(() => osDrop("drop"));
      expect(box().hasAttribute("data-drop-active")).toBe(false);
      expect(mentions()).toEqual([
        {
          kind: "selection",
          path: "Notes/Plan.md",
          text: "words\nthree",
          fromLine: 2,
          toLine: 3,
        },
      ]);
    });

    // dragstart, then dragend with the drag's drop effect, as WebKit orders them
    function dragAndEnd(effect: string) {
      const view = new EditorView({
        state: EditorState.create({
          doc: "abc",
          selection: EditorSelection.single(0, 3),
          extensions: [editorNotePath.of(() => "/v/Notes/Plan.md"), editorSelectionDragExtension()],
        }),
        parent: document.body,
      });
      view.contentDOM.dispatchEvent(dragEvent("dragstart", transfer()));
      const dt = transfer();
      Object.assign(dt, { dropEffect: effect });
      view.contentDOM.dispatchEvent(dragEvent("dragend", dt));
      view.destroy();
    }

    it("dragend before the OS drop (a copy) still pins: the order is not guaranteed", () => {
      dragAndEnd("copy");
      expect(activeEditorDrag()).not.toBeNull();
      act(() => osDrop("drop"));
      expect(mentions()).toHaveLength(1);
    });

    it("dragend with no drop effect (Escape, a refused drop) clears it: nothing pins", () => {
      dragAndEnd("none");
      expect(activeEditorDrag()).toBeNull();
      act(() => osDrop("drop"));
      expect(mentions()).toEqual([]);
    });

    it("one drag is one drop: a second OS drop pins nothing more", () => {
      dragAndEnd("copy");
      act(() => osDrop("drop"));
      act(() => osDrop("drop"));
      expect(mentions()).toHaveLength(1);
      expect(activeEditorDrag()).toBeNull();
    });

    it("a press clears a drag whose source was detached mid-drag (no dragend ever came)", () => {
      const view = new EditorView({
        state: EditorState.create({
          doc: "abc",
          selection: EditorSelection.single(0, 3),
          extensions: [editorNotePath.of(() => "/v/Notes/Plan.md"), editorSelectionDragExtension()],
        }),
        parent: document.body,
      });
      view.contentDOM.dispatchEvent(dragEvent("dragstart", transfer()));
      view.destroy();
      expect(activeEditorDrag()).not.toBeNull();
      document.body.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
      expect(activeEditorDrag()).toBeNull();
      act(() => osDrop("drop"));
      expect(mentions()).toEqual([]);
    });

    it("after the backstop a pathless drop pins nothing (the drop went outside the window)", () => {
      vi.useFakeTimers();
      try {
        dragAndEnd("copy");
        vi.advanceTimersByTime(END_BACKSTOP_MS + 1);
        expect(activeEditorDrag()).toBeNull();
        act(() => osDrop("drop"));
        expect(mentions()).toEqual([]);
      } finally {
        vi.useRealTimers();
      }
    });

    it("a drag of more ranges than the cap pins nothing and says why", () => {
      const doc = Array.from({ length: MAX_SELECTION_RANGES + 1 }, (_, i) => `l${i}`).join("\n");
      dragFromEditor(
        doc,
        Array.from(
          { length: MAX_SELECTION_RANGES + 1 },
          (_, i) => [i * 3, i * 3 + 2] as [number, number],
        ),
      );
      act(() => osDrop("drop"));
      expect(mentions()).toEqual([]);
      expect(useEditorNoticeStore.getState().message).toMatch(/At most/);
    });
  });

  it("the highlight survives dragenter/dragleave over children and clears on the last leave", () => {
    const dt = dragFromEditor("alpha", [[0, 5]]);
    const fire = (type: string, el: Element) =>
      act(() => void el.dispatchEvent(dragEvent(type, dt)));
    const child = composerView(container).contentDOM;
    fire("dragenter", box());
    fire("dragenter", child); // into a child: a leave of the box follows
    fire("dragleave", box());
    expect(box().hasAttribute("data-drop-active")).toBe(true);
    fire("dragleave", child);
    expect(box().hasAttribute("data-drop-active")).toBe(false);
  });

  it("a multi-range drag pins every range, in order, one blockquote each", () => {
    const doc = "one\ntwo words\nthree\nfour";
    const dt = dragFromEditor(doc, [
      [20, 24], // "four" (given out of order: the selection sorts them)
      [4, 7], // "two"
    ]);
    expect(editorDragSourceOf(dt).map((r) => [r.fromLine, r.toLine, r.text])).toEqual([
      [2, 2, "two"],
      [4, 4, "four"],
    ]);
    drop(box(), dt);
    expect(mentions()).toEqual([
      { kind: "selection", path: "Notes/Plan.md", text: "two", fromLine: 2, toLine: 2 },
      { kind: "selection", path: "Notes/Plan.md", text: "four", fromLine: 4, toLine: 4 },
    ]);
  });

  it("dropping inside the composer text is claimed, not inserted as plain text", () => {
    const dt = dragFromEditor("alpha\nbeta", [[6, 10]]);
    const e = drop(composerView(container).contentDOM, dt);
    expect(e.defaultPrevented).toBe(true);
    expect(composerText(composerView(container))).toBe("");
    expect(mentions()).toHaveLength(1);
    expect(mentions()[0]).toMatchObject({ path: "Notes/Plan.md", fromLine: 2, toLine: 2 });
  });

  it("a foreign text drop is not a pin and still reaches the editor", () => {
    const view = composerView(container);
    view.posAtCoords = () => 0;
    const e = drop(view.contentDOM, transfer({ "text/plain": "plain words", Text: "plain words" }));
    expect(mentions()).toEqual([]);
    expect(composerText(view)).toBe("plain words");
    expect(e.defaultPrevented).toBe(true); // CodeMirror's own insert took it
  });

  it("a file drop is not a pin: the file still attaches", async () => {
    const file = new File(["x"], "a.png", { type: "image/png" });
    const over = dragEvent("dragover", transfer({}, [file]));
    act(() => void box().dispatchEvent(over));
    expect(over.defaultPrevented).toBe(false);
    expect(box().hasAttribute("data-drop-active")).toBe(false);
    await act(async () => void drop(composerView(container).contentDOM, transfer({}, [file])));
    expect(attachChatFiles).toHaveBeenCalledTimes(1);
    expect(vi.mocked(attachChatFiles).mock.calls[0]![0]).toEqual([{ kind: "file", file }]);
    expect(mentions()).toMatchObject([{ kind: "note", path: "assets/a.png" }]); // attached, not pinned
  });

  it("dropping into another note's editor still inserts there and leaves the source intact", () => {
    const source = "alpha beta";
    const dt = dragFromEditor(source, [[0, 5]]);
    expect(dt.getData(EDITOR_DRAG_MIME)).not.toBe("");
    const target = new EditorView({
      state: EditorState.create({ doc: "target" }),
      parent: document.body,
    });
    target.posAtCoords = () => 6;
    drop(target.contentDOM, dt);
    expect(target.state.doc.toString()).toBe("targetalpha");
    expect(mentions()).toEqual([]);
    target.destroy();
  });

  describe("the cap, enforced once", () => {
    const limit = `At most ${MAX_SELECTION_RANGES} selections per message`;
    const many = (n: number) => {
      const doc = Array.from({ length: n }, (_, i) => `w${i}`).join(" ");
      const ranges: [number, number][] = [];
      let at = 0;
      for (let i = 0; i < n; i++) {
        ranges.push([at, at + `w${i}`.length]);
        at += `w${i}`.length + 1;
      }
      return { doc, ranges };
    };
    const ref = (text: string) =>
      ({ kind: "selection", path: "Notes/Plan.md", text, fromLine: 1, toLine: 1 }) as const;
    beforeEach(() => useEditorNoticeStore.getState().dismissNotice());
    const notice = () => useEditorNoticeStore.getState().message;

    it("a dragstart of more ranges than the cap carries the marker, not the list", () => {
      const { doc, ranges } = many(MAX_SELECTION_RANGES + 1);
      const dt = dragFromEditor(doc, ranges);
      expect(dt.getData(EDITOR_DRAG_MIME)).toBe("");
      expect(dt.getData(EDITOR_DRAG_TOO_MANY_MIME)).toBe(String(MAX_SELECTION_RANGES + 1));
      // at the cap it still carries the list
      const ok = many(MAX_SELECTION_RANGES);
      expect(editorDragSourceOf(dragFromEditor(ok.doc, ok.ranges))).toHaveLength(
        MAX_SELECTION_RANGES,
      );
    });

    it("dropping the marker inserts nothing, pins nothing and shows the notice", () => {
      const { doc, ranges } = many(MAX_SELECTION_RANGES + 1);
      const dt = dragFromEditor(doc, ranges);
      const e = drop(composerView(container).contentDOM, dt);
      expect(e.defaultPrevented).toBe(true);
      expect(composerText(composerView(container))).toBe("");
      expect(mentions()).toEqual([]);
      expect(notice()).toBe(limit);
    });

    it("pinning more than the cap (the right-click item's path) shows the notice and leaves the draft", () => {
      const sels = Array.from({ length: MAX_SELECTION_RANGES + 1 }, (_, i) => ref(`w${i}`));
      act(() => attachSelectionsToDraft(sels));
      expect(mentions()).toEqual([]);
      expect(notice()).toBe(limit);
      act(() => attachSelectionsToDraft([ref("one")]));
      expect(mentions()).toEqual([ref("one")]);
    });

    it("the same snapshot twice in one call is one pin", () => {
      act(() => attachSelectionsToDraft([ref("a"), ref("a")]));
      expect(mentions()).toEqual([ref("a")]);
    });
  });
});
