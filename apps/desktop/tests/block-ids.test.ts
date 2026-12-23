// @vitest-environment jsdom
// Block ids that name a table: the same vectors the Rust side passes (`md_table::named_tables`,
// `markdown_mask::standalone_block_id`), asked here of the editor's own syntax tree with the
// editor's real grammar, so the table a link reveals is the table the index and a chart read.
import { markdown } from "@codemirror/lang-markdown";
import { ensureSyntaxTree } from "@codemirror/language";
import { EditorState } from "@codemirror/state";
import { GFM } from "@lezer/markdown";
import { describe, expect, test } from "vite-plus/test";
import vectors from "@shared/block-id-vectors.json";
import { htmlBlockParserExtension } from "../src/components/editor-area/html-block-decorations";
import { prosemarkMarkdownSyntaxExtensions } from "../src/lib/prosemark-core/markdown";
import {
  findBlockTarget,
  standaloneBlockId,
  standsAlone,
  trailingBlockId,
} from "../src/lib/block-ids";

function note(doc: string): EditorState {
  const state = EditorState.create({
    doc,
    extensions: markdown({
      extensions: [GFM, prosemarkMarkdownSyntaxExtensions, htmlBlockParserExtension],
    }),
  });
  ensureSyntaxTree(state, state.doc.length, 5000);
  return state;
}

/** The header line of the table `id` names, else null (what the Rust side reports). */
function tableLine(doc: string, id: string): number | null {
  const state = note(doc);
  const target = findBlockTarget(state, id);
  return target?.node === "Table" ? state.doc.lineAt(target.from).number : null;
}

describe("shared block id vectors (block-id-vectors.json)", () => {
  test.each(vectors.lines.map((c) => [c.line, c] as const))("line %j", (_line, c) => {
    expect(standaloneBlockId(c.line)).toBe(c.id);
  });
  test.each(vectors.trailing.map((c) => [c.line, c] as const))("trailing %j", (_line, c) => {
    expect(trailingBlockId(c.line)).toBe(c.id);
  });
  test.each(vectors.documents.map((c) => [c.name, c] as const))("%s", (_name, c) => {
    expect(tableLine(c.text, c.id)).toBe(c.table === null ? null : c.table[0]);
  });
});

describe("findBlockTarget", () => {
  test("the caret is optional", () => {
    expect(tableLine("| a |\n| - |\n\n^t\n", "^t")).toBe(1);
  });
  test("a standalone id names the block above it, whatever it is", () => {
    const state = note("# H\n\n- one\n- two\n\n^list\n");
    expect(findBlockTarget(state, "list")).toEqual({ from: 5, node: "BulletList" });
  });
  test("an id at the end of a paragraph, list item or task line names that line", () => {
    const doc = "Intro.\n\nSome text ^para\n\n- item ^item\n- [ ] task ^task\n";
    const state = note(doc);
    const line = (id: string) => {
      const t = findBlockTarget(state, id);
      return t ? state.doc.lineAt(t.from).text : null;
    };
    expect(line("para")).toBe("Some text ^para");
    expect(line("item")).toBe("- item ^item");
    expect(line("task")).toBe("- [ ] task ^task");
    expect(line("none")).toBeNull();
  });
  test("an id in code is no id", () => {
    expect(findBlockTarget(note("```\nSome text ^abc\n```\n"), "abc")).toBeNull();
  });
});

describe("the id rule's pieces", () => {
  test("trailing ids and standing alone", () => {
    expect(trailingBlockId("text ^a-1")).toBe("a-1");
    expect(trailingBlockId("^a")).toBe("a");
    expect(trailingBlockId("text^a")).toBeNull();
    expect(standsAlone(null)).toBe(true);
    expect(standsAlone("  ")).toBe(true);
    expect(standsAlone("```js")).toBe(true);
    expect(standsAlone("~~~")).toBe(true);
    expect(standsAlone("more")).toBe(false);
  });
});
