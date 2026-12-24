// Block ids (`^sales-q3`): Obsidian's name for a block of a note, the target of `[[Note#^id]]`.
// A structured block (a table, a list, a quote) is named by a line that holds only `^id` after
// it: the block, a blank line, the id, then a blank line, a code fence or the end of the note
// (the id "stands alone"). A paragraph, a list item or a task is named by ` ^id` at the end of its
// line. Writer also reads the id line directly under a table's last row (no blank line) as the
// table's name, and the editor's grammar ends the table there (`blockIdAfterTable.ts`), but Writer
// itself only ever writes Obsidian's spaced form. SPECs/charts-spec.md, "Block ids on tables".
//
// Which block an id names is read from the editor's own syntax tree, never from a second scanner
// of the text. The index reads the same thing in Rust (`markdown_mask::standalone_block_id`,
// `md_table::named_tables`); `shared/block-id-vectors.json` pins the two to agree on tables.
import { ensureSyntaxTree, syntaxTree } from "@codemirror/language";
import type { EditorState, Line } from "@codemirror/state";
import type { SyntaxNode } from "@lezer/common";

/** Letters A-Z and a-z, digits and dashes (Obsidian's rule). */
const ID = "[A-Za-z0-9-]+";
const STANDALONE = new RegExp(`^\\s*\\^(${ID})\\s*$`);
/** ` ^id` closing a line (or the whole line): the form of a paragraph, list item or task id. */
const TRAILING = new RegExp(`(?:^|\\s)\\^(${ID})\\s*$`);
const FENCE_OPEN = /^ {0,3}(?:`{3,}|~{3,})/;

/** The id of a line that holds only a block id (`^abc`, blanks around it allowed), else null. */
export function standaloneBlockId(line: string): string | null {
  return STANDALONE.exec(line)?.[1] ?? null;
}

/** The id that ends a line (` ^abc`, or a line that is only `^abc`), else null. */
export function trailingBlockId(line: string): string | null {
  return TRAILING.exec(line)?.[1] ?? null;
}

/**
 * Whether an id line followed by `next` (null at the end of the note) stands alone: `next` is
 * blank, opens a code fence, or there is none. Otherwise the id is part of a paragraph.
 */
export function standsAlone(next: string | null): boolean {
  return next === null || next.trim() === "" || FENCE_OPEN.test(next);
}

function nextLineText(state: EditorState, line: Line): string | null {
  return line.number < state.doc.lines ? state.doc.line(line.number + 1).text : null;
}

/**
 * The `^id` line that names `block`, a block of the note itself (a child of the document, not of a
 * quote, a callout or a list): the next block is a one-line paragraph holding only `^id`, which
 * stands alone. Null otherwise.
 */
export function blockIdLineOf(state: EditorState, block: SyntaxNode): Line | null {
  if (block.parent?.type.isTop !== true) return null;
  const next = block.nextSibling;
  if (next?.name !== "Paragraph") return null;
  const line = state.doc.lineAt(next.from);
  if (next.to > line.to || standaloneBlockId(line.text) === null) return null;
  return standsAlone(nextLineText(state, line)) ? line : null;
}

/** What a block id names: where it starts and the syntax node's name (`Table`, `Paragraph`...). */
export interface BlockTarget {
  from: number;
  node: string;
}

/** How long a reveal may parse a note that is not parsed yet (ms). */
const PARSE_BUDGET_MS = 200;

const PROSE = new Set(["Paragraph", "Task"]);

/**
 * The block `^id` names in the note `state` holds, or null: a block followed by its standalone id
 * line, else a paragraph, list item or task line that ends with ` ^id`. Ids match without regard
 * to case; the first block named wins. Code, comments and front matter hold no ids (they are not
 * paragraphs in the tree).
 */
export function findBlockTarget(state: EditorState, id: string): BlockTarget | null {
  const want = id.replace(/^\^/, "").toLowerCase();
  const tree = ensureSyntaxTree(state, state.doc.length, PARSE_BUDGET_MS) ?? syntaxTree(state);
  for (let n = tree.topNode.firstChild; n; n = n.nextSibling) {
    const line = blockIdLineOf(state, n);
    if (line && standaloneBlockId(line.text)?.toLowerCase() === want) {
      return { from: n.from, node: n.name };
    }
  }
  let found: BlockTarget | null = null;
  tree.iterate({
    enter: (n) => {
      if (found) return false;
      if (!PROSE.has(n.name)) return;
      const line = state.doc.lineAt(n.to);
      // a one-line paragraph that is only `^id` names the block above it, not itself
      if (n.from >= line.from && standaloneBlockId(line.text) !== null) return false;
      if (trailingBlockId(line.text)?.toLowerCase() === want) {
        found = { from: line.from, node: n.name };
      }
      return false;
    },
  });
  return found;
}
