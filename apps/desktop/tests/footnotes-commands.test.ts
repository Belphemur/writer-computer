// @vitest-environment jsdom
// Insert footnote as a command (ADR 2026-12-07): in the palette, so it has an entry in the hotkey
// registry (no default key, as in Obsidian), and in the editor's Insert menu.
import { afterEach, describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import { EditorState } from "@codemirror/state";
import { markdown } from "@codemirror/lang-markdown";
import { EditorView } from "@codemirror/view";
import { GFM } from "@lezer/markdown";
import {
  BUILTIN_COMMANDS,
  resolveCommands,
  type CommandContext,
} from "../src/components/command-palette/commands";
import { editorCommands } from "../src/components/editor-area/markdown-formatting";
import { registerEditorView } from "../src/lib/editor-views";
import { keybindings, resolveKeys } from "../src/lib/keybindings/registry";
import { prosemarkMarkdownSyntaxExtensions } from "../src/lib/prosemark-core/main";

const NOTE = "/v/note.md";
const ctx = (activeFilePath: string | null) =>
  new Proxy(
    {
      hasWorkspace: true,
      isCompactFileMode: false,
      activeFilePath,
      hasActiveTab: true,
      close: () => {},
    },
    { get: (t, k) => (k in t ? (t as never)[k] : () => {}) },
  ) as unknown as CommandContext;

const cleanup: (() => void)[] = [];
afterEach(() => cleanup.splice(0).forEach((f) => f()));

function openNote(doc: string, path = NOTE) {
  const view = new EditorView({
    state: EditorState.create({
      doc,
      selection: { anchor: doc.length },
      extensions: [markdown({ extensions: [GFM, prosemarkMarkdownSyntaxExtensions] })],
    }),
    parent: document.body,
  });
  cleanup.push(
    registerEditorView(view, () => path),
    () => view.destroy(),
  );
  return view;
}

describe("Insert footnote", () => {
  test("is a palette command with the label 'Insert footnote'", () => {
    const entry = BUILTIN_COMMANDS.find((c) => c.id === "insert-footnote");
    expect(entry?.label).toBe("Insert footnote");
    expect(editorCommands["insert.footnote"].label).toBe("Footnote");
  });

  test("has a hotkey entry and no default key", () => {
    const entry = keybindings.list().find((b) => b.id === "insert-footnote");
    expect(entry).toBeDefined();
    expect(resolveKeys(entry!.keys, "mac")).toEqual([]);
    expect("chord" in editorCommands["insert.footnote"]).toBe(false);
  });

  test("is listed only while a Markdown note is open in an editor", () => {
    const ids = (c: CommandContext) => resolveCommands(c).map((x) => x.id);
    expect(ids(ctx(NOTE))).not.toContain("insert-footnote"); // no editor yet
    openNote("Body");
    expect(ids(ctx(NOTE))).toContain("insert-footnote");
    expect(ids(ctx("/v/code.ts"))).not.toContain("insert-footnote");
    expect(ids(ctx(null))).not.toContain("insert-footnote");
  });

  test("running it inserts the footnote in that note's editor", () => {
    const view = openNote("Body");
    resolveCommands(ctx(NOTE))
      .find((c) => c.id === "insert-footnote")!
      .run();
    expect(view.state.doc.toString()).toBe("Body[^1]\n\n[^1]: ");
  });
});
