// Block ids that name a table: the same vectors the Rust side passes (`md_table::named_tables`,
// `markdown_mask::standalone_block_id`), so the link the editor reveals is the table the index and
// a chart read.
import { describe, expect, test } from "vite-plus/test";
import vectors from "@shared/block-id-vectors.json";
import { blockIdLineAfter, findBlockLine, standaloneBlockId } from "../src/lib/block-ids";

describe("shared block id vectors (block-id-vectors.json)", () => {
  test.each(vectors.lines.map((c) => [c.line, c] as const))("line %j", (_line, c) => {
    expect(standaloneBlockId(c.line)).toBe(c.id);
  });
  test.each(vectors.documents.map((c) => [c.name, c] as const))("%s", (_name, c) => {
    expect(findBlockLine(c.text, c.id)).toBe(c.table === null ? null : c.table[0]);
  });
});

describe("findBlockLine", () => {
  test("the caret is optional", () => {
    expect(findBlockLine("| a |\n| - |\n\n^t\n", "^t")).toBe(1);
  });
  test("the block above any standalone id is found, not only a table", () => {
    expect(findBlockLine("# H\n\n- one\n- two\n\n^list\n", "list")).toBe(3);
  });
});

describe("blockIdLineAfter", () => {
  const at = (text: string) => {
    const lines = text.split("\n");
    return (end: number) => blockIdLineAfter((n) => lines[n - 1], lines.length, end);
  };
  test("after a blank line, directly under, or none", () => {
    expect(at("| a |\n| - |\n\n^t\n")(2)).toBe(4);
    expect(at("| a |\n| - |\n^t")(2)).toBe(3);
    expect(at("| a |\n| - |\n\ntext\n")(2)).toBeNull();
    expect(at("| a |\n| - |\n\n^t\nglued")(2)).toBeNull();
    expect(at("| a |\n| - |")(2)).toBeNull();
  });
});
