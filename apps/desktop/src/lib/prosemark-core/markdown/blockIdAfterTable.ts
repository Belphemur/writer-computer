import type { BlockContext, LeafBlock, Line, MarkdownConfig } from "@lezer/markdown";
import { standaloneBlockId, standsAlone } from "@/lib/block-ids";

// A line that holds only a block id (`^sales-q3`) directly under a table's last row, and stands
// alone (a blank line, a code fence or the end after it), ends the table instead of becoming one
// more row.
//
// GFM keeps any non-blank line under a table as a row, so `^id` written without the blank line
// Obsidian asks for was drawn as a cell, and the table editor's next rewrite turned it into
// `| ^id |   |`. Writer reads that line as the table's name (SPECs/charts-spec.md, "Block ids on
// tables"; the index reads it the same way, `md_table::named_tables`): the table ends before it
// and the line is a paragraph of its own, kept exactly as written. Writer never writes this form.
//
// Cheap on every line: the line's own text is tested first, and the leaf is only looked at for a
// line that is an id. Only a leaf lezer's table parser has taken as a table is cut (its parser
// holds the rows it parsed); a paragraph is never cut.

/** Whether lezer's `TableParser` on this leaf has read a header and a delimiter row. */
function isTableLeaf(leaf: LeafBlock): boolean {
  return leaf.parsers.some((p) => Array.isArray((p as { rows?: unknown }).rows));
}

export function endsTableAtBlockId(cx: BlockContext, line: Line, leaf: LeafBlock): boolean {
  if (standaloneBlockId(line.text.slice(line.pos)) === null) return false;
  return standsAlone(cx.peekLine()) && isTableLeaf(leaf);
}

export const blockIdAfterTableExtension: MarkdownConfig = {
  parseBlock: [{ name: "BlockIdAfterTable", endLeaf: endsTableAtBlockId }],
};
