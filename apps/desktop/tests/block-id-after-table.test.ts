// The grammar rule that ends a table at a `^id` line directly under its last row
// (`blockIdAfterTable.ts`) runs on every line of every leaf block: a line that is not an id never
// looks at the leaf (a long table stays linear), and only a real table that the id stands alone
// after is cut.
import type { BlockContext, LeafBlock, Line } from "@lezer/markdown";
import { describe, expect, test } from "vite-plus/test";
import { endsTableAtBlockId } from "../src/lib/prosemark-core/markdown/blockIdAfterTable";

function leafSpy(table: boolean) {
  let reads = 0;
  const leaf = {
    get content() {
      reads++;
      return "| a |\n| - |";
    },
    get parsers() {
      reads++;
      return table ? [{ rows: [] }] : [{ rows: false }];
    },
  } as unknown as LeafBlock;
  return { leaf, reads: () => reads };
}
const line = (text: string) => ({ text, pos: 0 }) as unknown as Line;
const cx = (next: string) => ({ peekLine: () => next }) as unknown as BlockContext;

describe("endsTableAtBlockId", () => {
  test("a line that is not an id never reads the leaf", () => {
    const spy = leafSpy(true);
    for (let i = 0; i < 1000; i++)
      expect(endsTableAtBlockId(cx(""), line("| 1 |"), spy.leaf)).toBe(false);
    expect(spy.reads()).toBe(0);
  });
  test("an id that stands alone ends a real table, and only a table", () => {
    expect(endsTableAtBlockId(cx(""), line("^t"), leafSpy(true).leaf)).toBe(true);
    expect(endsTableAtBlockId(cx("```"), line("^t"), leafSpy(true).leaf)).toBe(true);
    expect(endsTableAtBlockId(cx("| 2 |"), line("^t"), leafSpy(true).leaf)).toBe(false);
    expect(endsTableAtBlockId(cx(""), line("^t"), leafSpy(false).leaf)).toBe(false);
  });
});
