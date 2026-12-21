import type { BlockContext, LeafBlock, Line, MarkdownConfig } from "@lezer/markdown";
import { standaloneBlockId } from "@/lib/block-ids";

// A line that holds only a block id (`^sales-q3`) directly under a table's last row ends the
// table instead of becoming one more row.
//
// GFM keeps any non-blank line under a table as a row, so `^id` written without the blank line
// Obsidian asks for was drawn as a cell, and the table editor's next rewrite turned it into
// `| ^id |   |`. Writer takes that line as the table's name (SPECs/charts-spec.md, "Block ids on
// tables"; the index reads it the same way, `md_table::named_tables`): the table ends before it
// and the line is a paragraph of its own, kept exactly as written. Only a leaf whose second line
// is lezer's delimiter row is a table here; a paragraph is never cut.

/** lezer's own test for a table's delimiter row (`delimiterLine` in `@lezer/markdown`). */
const DELIMITER_LINE = /^(?:\s*>)*(?:\s*\|)?(\s*:?-+:?\s*\|)+(\s*:?-+:?\s*)?$/;

function isTableLeaf(leaf: LeafBlock): boolean {
  const second = leaf.content.split("\n", 2)[1];
  return second !== undefined && DELIMITER_LINE.test(second);
}

export const blockIdAfterTableExtension: MarkdownConfig = {
  parseBlock: [
    {
      name: "BlockIdAfterTable",
      endLeaf: (_cx: BlockContext, line: Line, leaf: LeafBlock) =>
        isTableLeaf(leaf) && standaloneBlockId(line.text.slice(line.pos)) !== null,
    },
  ],
};
