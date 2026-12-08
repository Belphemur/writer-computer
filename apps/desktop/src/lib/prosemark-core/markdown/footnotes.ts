import type { BlockContext, InlineContext, Line, MarkdownConfig } from "@lezer/markdown";
import {
  continuesDefinition,
  DEFINITION_INDENT,
  matchDefinitionStart,
  bracketPairs,
  matchInlineFootnoteAt,
  matchReferenceAtStart,
} from "@/lib/footnotes/syntax";

// Footnotes (ADR 2026-12-07). The grammar is `lib/footnotes/syntax.ts`; this file only turns it
// into nodes:
//   FootnoteReference  `[^label]`     FootnoteMark FootnoteLabel FootnoteMark
//   InlineFootnote     `^[text]`      FootnoteMark <inline nodes of text> FootnoteMark
//   FootnoteDefinition `[^label]: …`  a block that holds FootnoteMark FootnoteLabel FootnoteMark
//                                     and then ordinary blocks (paragraphs, lists, code)
// The definition is a composite block like a list item: lines indented by four columns, and the
// blank lines between them, belong to it; a following line that is not indented ends it.

const OPEN_BRACKET = 91; // [
const CARET = 94; // ^

const DEFINITION_PARENTS = new Set(["Document", "Blockquote"]);
// Where a definition may interrupt a paragraph: also from inside a definition's own last paragraph
// (the next definition's line ends it). Not from a list item: there it stays a lazy continuation.
const INTERRUPTING_PARENTS = new Set([...DEFINITION_PARENTS, "FootnoteDefinition"]);

/** The definition `line` starts, if any: `[^label]:` under four columns of indent. */
function definitionAt(line: Line) {
  if (line.next !== OPEN_BRACKET) return null;
  if (line.indent - line.baseIndent >= DEFINITION_INDENT) return null;
  return matchDefinitionStart(line.text.slice(line.pos));
}

function parseDefinition(cx: BlockContext, line: Line): boolean | null {
  // At a block's left edge (a note or a quote), not inside a list item.
  if (!DEFINITION_PARENTS.has(cx.parentType().name)) return false;
  const start = definitionAt(line);
  if (!start) return false;
  const markFrom = cx.lineStart + line.pos;
  const labelFrom = markFrom + 2;
  const labelTo = labelFrom + start.label.length;
  cx.startComposite("FootnoteDefinition", line.pos, DEFINITION_INDENT);
  cx.addElement(cx.elt("FootnoteMark", markFrom, labelFrom));
  cx.addElement(cx.elt("FootnoteLabel", labelFrom, labelTo));
  cx.addElement(cx.elt("FootnoteMark", labelTo, markFrom + start.markLength));
  line.moveBase(line.pos + start.markLength);
  return null;
}

function parseReference(cx: InlineContext, next: number, pos: number): number {
  if (next !== OPEN_BRACKET || cx.char(pos + 1) !== CARET) return -1;
  // `[[^x]]` is a wiki link to something starting with a caret, not a footnote.
  if (cx.char(pos - 1) === OPEN_BRACKET) return -1;
  const match = matchReferenceAtStart(cx.slice(pos, cx.end));
  if (!match) return -1;
  const end = pos + match.length;
  return cx.addElement(
    cx.elt("FootnoteReference", pos, end, [
      cx.elt("FootnoteMark", pos, pos + 2),
      cx.elt("FootnoteLabel", pos + 2, end - 1),
      cx.elt("FootnoteMark", end - 1, end),
    ]),
  );
}

// The text and bracket pairs of each inline context, computed on first use (once per paragraph).
const bracketsOf = new WeakMap<InlineContext, { src: string; pairs: Map<number, number> }>();
// Set while an inline footnote's own text is parsed: a footnote does not nest, so `^[` inside one
// is text (and a deeply nested note cannot recurse the parser out of stack).
let inInlineFootnote = false;

function parseInlineFootnote(cx: InlineContext, next: number, pos: number): number {
  if (inInlineFootnote) return -1;
  if (next !== CARET || cx.char(pos + 1) !== OPEN_BRACKET) return -1;
  let brackets = bracketsOf.get(cx);
  if (!brackets) {
    const src = cx.slice(cx.offset, cx.end);
    bracketsOf.set(cx, (brackets = { src, pairs: bracketPairs(src) }));
  }
  const match = matchInlineFootnoteAt(brackets.src, pos - cx.offset, brackets.pairs);
  if (!match) return -1;
  const end = pos + match.length;
  inInlineFootnote = true;
  try {
    return cx.addElement(
      cx.elt("InlineFootnote", pos, end, [
        cx.elt("FootnoteMark", pos, pos + 2),
        // The text is inline Markdown of its own: parsed here so its marks, links and code are
        // nodes like anywhere else.
        ...cx.parser.parseInline(cx.slice(pos + 2, end - 1), pos + 2),
        cx.elt("FootnoteMark", end - 1, end),
      ]),
    );
  } finally {
    inInlineFootnote = false;
  }
}

/** Footnote references, inline footnotes and definitions. */
export const footnoteMarkdownSyntaxExtension: MarkdownConfig = {
  defineNodes: [
    { name: "FootnoteReference" },
    { name: "InlineFootnote" },
    { name: "FootnoteMark" },
    { name: "FootnoteLabel" },
    {
      name: "FootnoteDefinition",
      composite: (_cx, line, value) => {
        // The rule is `continuesDefinition` (`lib/footnotes/syntax.ts`).
        if (!continuesDefinition(line.indent - line.baseIndent, line.next < 0)) return false;
        line.moveBaseColumn(line.baseIndent + value);
        return true;
      },
    },
  ],
  parseBlock: [
    {
      name: "FootnoteDefinition",
      parse: parseDefinition,
      // A definition starts without a blank line before it, like a list or a quote does.
      endLeaf: (cx, line) =>
        INTERRUPTING_PARENTS.has(cx.parentType().name) && definitionAt(line) !== null,
      before: "LinkReference",
    },
  ],
  parseInline: [
    { name: "FootnoteReference", parse: parseReference, before: "Link" },
    { name: "InlineFootnote", parse: parseInlineFootnote, before: "Link" },
  ],
};
