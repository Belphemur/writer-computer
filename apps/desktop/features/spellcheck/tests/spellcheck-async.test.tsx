// The spellchecker never works on the update path: scrolling asks for nothing, an edit is
// answered after a pause (many edits, one check) and the answer is drawn later, so typing and
// scrolling are never held up by the checker.
// @vitest-environment jsdom
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { forEachDiagnostic } from "@codemirror/lint";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

let release: (() => void) | null = null;
vi.mock("../web/ipc", async (original) => ({
  ...(await original<typeof import("../web/ipc")>()),
  check: vi.fn(
    () =>
      new Promise((resolve) => {
        release = () =>
          resolve({
            stale: false,
            blocks: [],
            missing: [],
            findings: [
              {
                start: 0,
                end: 3,
                kind: "spelling",
                message: "m",
                replacements: [],
                ruleId: "SpellCheck",
                provider: "harper",
              },
            ],
          });
      }),
  ),
}));

import { editorNotePath } from "@/lib/editor-views";
import { check } from "../web/ipc";
import { CHECK_DELAY_MS, spellcheckExtension } from "../web/editor/linter";
import { useSpellStore } from "../web/lib/spell-store";

let view: EditorView | undefined;
afterEach(() => {
  view?.destroy();
  vi.useRealTimers();
  vi.mocked(check).mockClear();
  release = null;
  useSpellStore.getState().reset();
});

const mount = () => {
  view = new EditorView({
    state: EditorState.create({
      doc: "teh cat\n".repeat(200),
      extensions: [spellcheckExtension(), editorNotePath.of(() => "/v/a.md")],
    }),
  });
  return view;
};
const count = (v: EditorView) => {
  let n = 0;
  forEachDiagnostic(v.state, () => n++);
  return n;
};

describe("the spellchecker stays off the update path", () => {
  it("asks for nothing when the editor scrolls, moves the caret or re-measures", async () => {
    vi.useFakeTimers();
    const v = mount();
    await vi.advanceTimersByTimeAsync(CHECK_DELAY_MS + 50);
    expect(check).toHaveBeenCalledTimes(1);
    release?.();
    await vi.advanceTimersByTimeAsync(0);

    for (let line = 1; line < 150; line += 10) {
      v.dispatch({ effects: EditorView.scrollIntoView(v.state.doc.line(line).from) });
      v.requestMeasure();
    }
    v.dispatch({ selection: { anchor: 40 } });
    await vi.advanceTimersByTimeAsync(CHECK_DELAY_MS * 4);
    expect(check).toHaveBeenCalledTimes(1);
  });

  it("answers a burst of edits with one check after the pause, never inside the dispatch", async () => {
    vi.useFakeTimers();
    const v = mount();
    await vi.advanceTimersByTimeAsync(CHECK_DELAY_MS + 50);
    release?.();
    await vi.advanceTimersByTimeAsync(0);
    vi.mocked(check).mockClear();

    for (let i = 0; i < 20; i++) v.dispatch({ changes: { from: 0, insert: "x" } });
    expect(check).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(CHECK_DELAY_MS - 10);
    expect(check).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(20);
    expect(check).toHaveBeenCalledTimes(1);
  });

  it("keeps the editor usable while a check is away and draws the answer when it lands", async () => {
    vi.useFakeTimers();
    const v = mount();
    await vi.advanceTimersByTimeAsync(CHECK_DELAY_MS + 50);
    expect(check).toHaveBeenCalledTimes(1);
    // the check is in flight: scrolling and the answer's arrival are decoupled
    v.dispatch({ effects: EditorView.scrollIntoView(100) });
    expect(count(v)).toBe(0);
    release?.();
    await vi.advanceTimersByTimeAsync(0);
    expect(count(v)).toBe(1);
  });
});
