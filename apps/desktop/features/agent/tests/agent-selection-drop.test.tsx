// Text dragged out of a note's editor onto the composer is quoted into the text, as "Add
// selection to chat" does: the source rides the drag (set at dragstart, lines from the document),
// the drop calls the one entry, which puts a blockquote at the drop point with the caret on the
// comment line under it; sending carries the text once, in order, and the card shows the quote
// with the comment under it. Foreign text and files are not taken.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { deleteCharBackward, deleteCharForward } from "@codemirror/commands";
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
import { parseQuotes } from "@features/agent/web/lib/inline-quote";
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
  /** The composer's text (the editor is the source of truth while it is mounted). */
  const typed = () => composerText(composerView(container));
  const ref = (text: string) =>
    ({ kind: "selection", path: "Notes/Plan.md", text, fromLine: 1, toLine: 1 }) as const;
  const block = (from: number, to: number, ...lines: string[]) =>
    [
      `> [from @Notes/Plan.md, lines ${from}-${to}]`,
      ...lines.map((l) => (l ? `> ${l}` : ">")),
    ].join("\n");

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
    // jsdom has no layout: a drop point maps to the end of the text unless a test says otherwise
    const view = composerView(container);
    view.posAtCoords = () => view.state.doc.length;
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

  it("dropping on the composer quotes the exact lines inline, the caret on the comment line", async () => {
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
    const quote = `${block(2, 3, "words", "three")}\n`;
    expect(typed()).toBe(quote);
    expect(useAgentStore.getState().drafts[id()]!.text).toBe(quote); // the store follows the editor
    expect(mentions()).toEqual([]); // no chip: the text is the quote
    // the caret is on the empty line under the block, the composer focused
    expect(composerView(container).state.selection.main.head).toBe(quote.length);
    // drawn as one block widget with the label, the verbatim text and a remove button
    const widget = container.querySelector("[data-agent-quote]")!;
    expect(widget.querySelector(".agent-quote-label")!.textContent).toBe("Plan L2-3");
    expect(widget.querySelector(".agent-quote-text")!.textContent).toBe("words\nthree");
    expect(widget.querySelector("[aria-label='Remove quote']")).not.toBeNull();

    // the same snapshot dropped twice is one quote
    drop(box(), dt);
    expect(typed()).toBe(quote);

    // type the comment under it and send: the text reaches the agent once, in order
    const view = composerView(container);
    act(() => view.dispatch({ changes: { from: quote.length, insert: "tighten" } }));
    const send = vi.spyOn(mock, "send");
    useAgentStore.getState().setDraft(id(), { activeNote: false });
    await act(async () => await useAgentStore.getState().sendMessage(typed()));
    const sent = send.mock.calls[0]![0];
    expect(sent.context).toEqual([
      { kind: "selection", path: "Notes/Plan.md", text: "", fromLine: 2, toLine: 3 },
    ]);
    expect(
      sent.text.startsWith("> [from @Notes/Plan.md, lines 2-3]\n> words\n> three\n\ntighten"),
    ).toBe(true);
    expect(sent.text.match(/words/g)).toHaveLength(1);
    expect(sent.text).toContain("- selection in @Notes/Plan.md, lines 2-3 (quoted in the message)");

    // the card: the quote where it was typed, the comment under it, no stacked copy
    const card = document.createElement("div");
    document.body.appendChild(card);
    const cardRoot = createRoot(card);
    act(() =>
      cardRoot.render(
        <UserTurnCard
          message={
            { messageId: "m", text: `${quote}tighten`, context: sent.context, ts: 0 } as never
          }
        />,
      ),
    );
    const quotes = card.querySelectorAll("[data-agent-selection]");
    expect(quotes).toHaveLength(1);
    expect(quotes[0]!.querySelector("button")!.textContent).toBe("Plan L2-3");
    expect(quotes[0]!.textContent).toContain("words\nthree");
    expect(card.querySelector("[data-agent-selections]")).toBeNull();
    const body = card.querySelector(".break-words")!;
    expect(body.children[0]!.querySelector("[data-agent-selection]")).not.toBeNull();
    expect(body.textContent!.trim().endsWith("tighten")).toBe(true);
    act(() => cardRoot.unmount());
    card.remove();
    await mock.idle(id());
  });

  it("the card interleaves each quote with the comment typed under it; old messages keep the stack", () => {
    const text = `intro\n${block(1, 1, "alpha")}\nfirst comment\n\n${block(4, 5, "four", "five")}\nsecond comment`;
    const card = document.createElement("div");
    document.body.appendChild(card);
    const cardRoot = createRoot(card);
    const render = (message: object) =>
      act(() => cardRoot.render(<UserTurnCard message={message as never} />));
    render({ messageId: "m", text, context: [], ts: 0 });
    const body = card.querySelector(".break-words")!;
    expect(
      [...body.children].map((c) => (c.querySelector("[data-agent-selection]") ? "quote" : "text")),
    ).toEqual(["text", "quote", "text", "quote", "text"]);
    expect(body.children[0]!.textContent).toContain("intro");
    expect(body.children[2]!.textContent).toContain("first comment");
    expect(body.children[4]!.textContent).toContain("second comment");
    expect(card.querySelectorAll("[data-agent-selection]")[1]!.textContent).toContain("four\nfive");
    // a message from before (a ref with its text, plain message text) still shows the stacked quote
    render({ messageId: "m", text: "tighten", context: [ref("old")], ts: 0 });
    expect(card.querySelector("[data-agent-selections] [data-agent-selection]")).not.toBeNull();
    // an empty-text ref no block of the text backs is a pin like any other: it still renders
    render({ messageId: "m", text: "tighten", context: [ref("")], ts: 0 });
    expect(card.querySelector("[data-agent-selections] [data-agent-selection]")).not.toBeNull();
    act(() => cardRoot.unmount());
    card.remove();
  });

  it("a drop lands where the pointer is, a block of its own, the rest of the line after it", () => {
    const view = composerView(container);
    act(() => view.dispatch({ changes: { from: 0, insert: "first part second part" } }));
    view.posAtCoords = () => 10; // between the two words
    drop(box(), dragFromEditor("alpha", [[0, 5]]));
    expect(typed()).toBe(`first part\n${block(1, 1, "alpha")}\n second part`);
    // the caret is on the line under the block, before what followed the drop
    expect(view.state.selection.main.head).toBe(`first part\n${block(1, 1, "alpha")}\n`.length);
  });

  it("with no drop point the quote goes at the caret of a focused composer, else the end", () => {
    const view = composerView(container);
    act(() =>
      view.dispatch({ changes: { from: 0, insert: "abc\ndef" }, selection: { anchor: 3 } }),
    );
    // not focused: the end of the text
    Object.defineProperty(view, "hasFocus", { value: false, configurable: true });
    act(() => attachSelectionsToDraft([ref("one")]));
    expect(typed()).toBe(`abc\ndef\n${block(1, 1, "one")}\n`);
    // focused: where the caret is
    Object.defineProperty(view, "hasFocus", { value: true, configurable: true });
    act(() => view.dispatch({ selection: { anchor: 3 } }));
    act(() => attachSelectionsToDraft([ref("two")]));
    expect(typed().startsWith(`abc\n${block(1, 1, "two")}\n\ndef`)).toBe(true);
  });

  it("a quote is atomic: Backspace removes the whole block, the button too", () => {
    const view = composerView(container);
    act(() => attachSelectionsToDraft([ref("one"), ref("two")]));
    // two selections are two blocks with a comment line between them
    expect(typed()).toBe(`${block(1, 1, "one")}\n\n${block(1, 1, "two")}\n`);
    expect(container.querySelectorAll("[data-agent-quote]")).toHaveLength(2);
    // the caret is on the empty line under the last block: the first Backspace takes the newline
    act(() => void deleteCharBackward(view));
    expect(typed()).toBe(`${block(1, 1, "one")}\n\n${block(1, 1, "two")}`);
    act(() => void deleteCharBackward(view)); // the caret now touches the block: all of it goes
    expect(typed()).toBe(`${block(1, 1, "one")}\n\n`);
    // the remove button of the remaining block
    act(() =>
      container
        .querySelector<HTMLElement>("[aria-label='Remove quote']")!
        .dispatchEvent(new MouseEvent("click", { bubbles: true })),
    );
    expect(typed()).toBe("\n"); // the comment line stays
    expect(container.querySelector("[data-agent-quote]")).toBeNull();
  });

  describe("input never changes or grows a block", () => {
    const b = block(1, 1, "alpha");
    /** The composer over `text` (set programmatically), then a typed edit as the keyboard makes it. */
    const setup = (text: string) => {
      const view = composerView(container);
      act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
      return view;
    };
    const type = (at: number, insert: string, to = at) =>
      act(() => {
        const view = composerView(container);
        view.dispatch({
          changes: { from: at, to, insert },
          selection: { anchor: at + insert.length },
          userEvent: "input.type",
        });
      });
    const intact = () => {
      expect(parseQuotes(typed()).map((q) => q.text)).toEqual(["alpha"]);
      expect(container.querySelectorAll("[data-agent-quote]")).toHaveLength(1);
    };

    it("typing at the block's end goes to the comment line, not into the quote", () => {
      setup(`${b}\ncomment`);
      type(b.length, "X");
      expect(typed()).toBe(`${b}\nXcomment`);
      intact();
    });

    it("typing at the end of a block that ends the text starts the comment line", () => {
      setup(b);
      type(b.length, "X");
      expect(typed()).toBe(`${b}\nX`);
      intact();
    });

    it("typing at the block's start goes on a line above it", () => {
      setup(`${b}\ncomment`);
      type(0, "X");
      expect(typed()).toBe(`X\n${b}\ncomment`);
      intact();
    });

    it("typing over a range from the block's end into the comment keeps the quote", () => {
      setup(`${b}\nmy comment`);
      type(b.length, "X", b.length + 4); // selected: the newline and "my "
      expect(typed()).toBe(`${b}\nXcomment`);
      intact();
    });

    it("typing into the middle of a block is refused", () => {
      setup(`${b}\ncomment`);
      type(b.length - 3, "X");
      expect(typed()).toBe(`${b}\ncomment`);
    });

    it("typing '> note' under a block does not join it", () => {
      setup(`${b}\n`);
      type(b.length + 1, ">");
      expect(typed()).toBe(`${b}\n\n>`);
      type(typed().length, " note");
      expect(typed()).toBe(`${b}\n\n> note`);
      intact();
    });

    it("Backspace at the start of a typed comment line does not join it to the quote", () => {
      const view = setup(`${b}\nfix this`);
      act(() => view.dispatch({ selection: { anchor: b.length + 1 } }));
      act(() => void deleteCharBackward(view));
      expect(typed()).toBe("fix this"); // the whole block goes, the comment stays
      expect(parseQuotes(typed())).toEqual([]);
    });

    it("Delete at the end of a block takes the whole block too", () => {
      const view = setup(`${b}\nfix this`);
      act(() => view.dispatch({ selection: { anchor: b.length } }));
      act(() => void deleteCharForward(view));
      expect(typed()).toBe("fix this");
    });

    it("Delete at the end of the line above does not glue the header to it", () => {
      const view = setup(`intro\n${b}`);
      act(() => view.dispatch({ selection: { anchor: 5 } }));
      act(() => void deleteCharForward(view));
      expect(typed()).toBe(`intro\n${b}`);
      intact();
    });

    it("a caret the user moves never rests on a block's edge", () => {
      const intro = "intro\n";
      const view = setup(`${intro}${b}\ncomment`);
      const q = parseQuotes(typed())[0]!;
      const select = (anchor: number) =>
        act(() => view.dispatch({ selection: { anchor }, userEvent: "select" }));
      const head = () => view.state.selection.main.head;
      // arriving on the near side: the end goes to the comment line, the start to the line above
      select(0);
      select(q.to);
      expect(head()).toBe(q.to + 1);
      select(q.to + 4);
      select(q.from);
      expect(head()).toBe(q.from - 1);
      // stepping over, from anywhere on the far side (Up and Down are one press): backward from the
      // middle of the comment line passes the block, forward from the middle of the line above too
      select(q.to + 4);
      select(q.to);
      expect(head()).toBe(q.from - 1);
      select(2);
      select(q.from);
      expect(head()).toBe(q.to + 1);
      select(q.to + 1);
      select(q.to);
      expect(head()).toBe(q.from - 1);
      select(q.from - 1);
      select(q.from);
      expect(head()).toBe(q.to + 1);
      // a programmatic selection (no user event) is left alone
      act(() => view.dispatch({ selection: { anchor: q.to } }));
      expect(head()).toBe(q.to);
    });

    it("the quote's own insertion and the composer's text push are not blocked", () => {
      setup("intro");
      act(() => attachSelectionsToDraft([ref("one")]));
      expect(parseQuotes(typed())).toHaveLength(1);
      // dropped at the start, at the block's end and inside it: always a clean block
      const view = composerView(container);
      for (const at of [0, typed().length]) {
        view.posAtCoords = () => at;
        act(() => attachSelectionsToDraft([ref(`at${at}`)], { x: 0, y: 0 }));
      }
      expect(parseQuotes(typed())).toHaveLength(3);
    });
  });

  it("a token inside a quote is not a pill and does not warn as unattached", () => {
    act(() =>
      attachSelectionsToDraft([
        {
          kind: "selection",
          path: "Notes/Plan.md",
          text: "see @ghost and /run",
          fromLine: 1,
          toLine: 1,
        },
      ]),
    );
    expect(container.querySelector("[data-agent-token]")).toBeNull();
    expect(container.querySelector("[data-agent-unattached-hint]")).toBeNull();
  });

  // The real window gives the webview no HTML5 drag events (wry answers the OS drag itself): the
  // drop arrives as Tauri's drag-drop event, a position and no paths. jsdom's rects are all zero,
  // so (0, 0) is "over the composer".
  describe("through the OS drop dispatcher (what a real window delivers)", () => {
    const osDrop = (type: "enter" | "over" | "drop") =>
      createOsDropHandler("macos")({ type, paths: [], position: { x: 0, y: 0 } } as never);

    it("a drop with no paths quotes the dragged note text, with its exact lines", () => {
      dragFromEditor("one\ntwo words\nthree\nfour", [[8, 19]]);
      act(() => osDrop("enter"));
      expect(box().hasAttribute("data-drop-active")).toBe(true);
      act(() => osDrop("drop"));
      expect(box().hasAttribute("data-drop-active")).toBe(false);
      expect(typed()).toBe(`${block(2, 3, "words", "three")}\n`);
      expect(mentions()).toEqual([]);
    });

    it("the OS drop lands at the point the dispatcher reports", () => {
      const view = composerView(container);
      act(() => view.dispatch({ changes: { from: 0, insert: "ab" } }));
      const at = vi.fn(() => 1);
      view.posAtCoords = at;
      dragFromEditor("alpha", [[0, 5]]);
      act(() => osDrop("drop"));
      expect(at).toHaveBeenCalledWith({ x: 0, y: 0 }, false);
      expect(typed()).toBe(`a\n${block(1, 1, "alpha")}\nb`);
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

    it("dragend before the OS drop (a copy) still quotes: the order is not guaranteed", () => {
      dragAndEnd("copy");
      expect(activeEditorDrag()).not.toBeNull();
      act(() => osDrop("drop"));
      expect(parseQuotes(typed())).toHaveLength(1);
    });

    it("dragend with no drop effect (Escape, a refused drop) clears it: nothing is quoted", () => {
      dragAndEnd("none");
      expect(activeEditorDrag()).toBeNull();
      act(() => osDrop("drop"));
      expect(typed()).toBe("");
    });

    it("one drag is one drop: a second OS drop quotes nothing more", () => {
      dragAndEnd("copy");
      act(() => osDrop("drop"));
      act(() => osDrop("drop"));
      expect(parseQuotes(typed())).toHaveLength(1);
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
      expect(typed()).toBe("");
    });

    it("after the backstop a pathless drop quotes nothing (the drop went outside the window)", () => {
      vi.useFakeTimers();
      try {
        dragAndEnd("copy");
        vi.advanceTimersByTime(END_BACKSTOP_MS + 1);
        expect(activeEditorDrag()).toBeNull();
        act(() => osDrop("drop"));
        expect(typed()).toBe("");
      } finally {
        vi.useRealTimers();
      }
    });

    it("a drag of more ranges than the cap quotes nothing and says why", () => {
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

  it("a multi-range drag quotes every range, in order, one block each with a comment line between", () => {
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
    expect(typed()).toBe(`${block(2, 2, "two")}\n\n${block(4, 4, "four")}\n`);
    expect(mentions()).toEqual([]);
  });

  it("dropping inside the composer text is claimed, not inserted as plain text", () => {
    const dt = dragFromEditor("alpha\nbeta", [[6, 10]]);
    const e = drop(composerView(container).contentDOM, dt);
    expect(e.defaultPrevented).toBe(true);
    expect(typed()).toBe(`${block(2, 2, "beta")}\n`); // the quote, not the plain words
    expect(mentions()).toEqual([]);
  });

  it("a foreign text drop is not a quote and still reaches the editor", () => {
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

    it("dropping the marker inserts nothing, quotes nothing and shows the notice", () => {
      const { doc, ranges } = many(MAX_SELECTION_RANGES + 1);
      const dt = dragFromEditor(doc, ranges);
      const e = drop(composerView(container).contentDOM, dt);
      expect(e.defaultPrevented).toBe(true);
      expect(typed()).toBe("");
      expect(mentions()).toEqual([]);
      expect(notice()).toBe(limit);
    });

    it("quoting more than the cap (the right-click item's path) shows the notice and leaves the draft", () => {
      const sels = Array.from({ length: MAX_SELECTION_RANGES + 1 }, (_, i) => ref(`w${i}`));
      act(() => attachSelectionsToDraft(sels));
      expect(typed()).toBe("");
      expect(notice()).toBe(limit);
      act(() => attachSelectionsToDraft([ref("one")]));
      expect(typed()).toBe(`${block(1, 1, "one")}\n`);
    });

    it("the cap counts the blocks already in the text and the pins, not only the new ones", () => {
      const full = Array.from({ length: MAX_SELECTION_RANGES - 1 }, (_, i) => ref(`w${i}`));
      act(() => attachSelectionsToDraft(full));
      expect(parseQuotes(typed())).toHaveLength(MAX_SELECTION_RANGES - 1);
      act(() => attachSelectionsToDraft([ref("x"), ref("y")])); // one too many
      expect(parseQuotes(typed())).toHaveLength(MAX_SELECTION_RANGES - 1);
      expect(notice()).toBe(limit);
      // a pin (an older draft) takes the last place
      useAgentStore.getState().setDraft(id(), { mentions: [ref("pinned")] });
      act(() => attachSelectionsToDraft([ref("x"), ref("y")]));
      expect(parseQuotes(typed())).toHaveLength(MAX_SELECTION_RANGES - 1);
      act(() => attachSelectionsToDraft([ref("pinned")])); // the same snapshot as the pin: nothing
      expect(parseQuotes(typed())).toHaveLength(MAX_SELECTION_RANGES - 1);
    });

    it("the same snapshot twice in one call is one quote", () => {
      act(() => attachSelectionsToDraft([ref("a"), ref("a")]));
      expect(typed()).toBe(`${block(1, 1, "a")}\n`);
    });
  });
});
