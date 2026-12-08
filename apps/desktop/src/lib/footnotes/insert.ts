// Insert footnote (ADR 2026-12-07): the one edit Writer makes to footnotes. It writes `[^n]` at the
// caret, with `n` the lowest number no label uses, and starts `[^n]: ` at the end of the note, below
// any definitions already there, after a blank line otherwise. Nothing else is ever renumbered,
// moved or rewritten. The caller dispatches the result as one transaction (one undo step).
import { ensureSyntaxTree } from "@codemirror/language";
import type { EditorState, TransactionSpec } from "@codemirror/state";
import { definitionsOf, nextFreeNumber } from "./model";
import { footnoteModelOf } from "./scan";
import { endsWithDefinition, writtenLabels } from "./syntax";

/** How long Insert footnote may wait for the syntax tree to cover a long note before it reads the
 *  text instead. */
const PARSE_BUDGET_MS = 50;

/** The labels in use and whether the note ends with a definition. From the tree when it covers the
 *  whole note (or can in time); otherwise from a scan of the text, which never misses a label: a
 *  partial tree must not let a label be used twice. */
function readNote(state: EditorState, lastContentEnd: number) {
  const { doc } = state;
  // The tree it returns, not the state's: that one can still stop short of the end.
  const tree = ensureSyntaxTree(state, doc.length, PARSE_BUDGET_MS);
  if (tree) {
    const model = footnoteModelOf(state, tree);
    return {
      labels: model.labels,
      endsWithDefinition: definitionsOf(model).some((d) => d.to === lastContentEnd),
    };
  }
  const text = doc.toString();
  return { labels: writtenLabels(text), endsWithDefinition: endsWithDefinition(text) };
}

function trailingNewlines(state: EditorState): number {
  const { doc } = state;
  let count = 0;
  for (let pos = doc.length; pos > 0 && doc.sliceString(pos - 1, pos) === "\n"; pos--) count++;
  return count;
}

/** The transaction that inserts a new footnote at the main caret: after the selection when there is
 *  one (main range only), caret left in the new definition. */
export function insertFootnoteSpec(state: EditorState): TransactionSpec {
  const end = state.doc.length;
  const newlines = trailingNewlines(state);
  const lastContentEnd = end - newlines;
  const note = readNote(state, lastContentEnd);
  const label = String(nextFreeNumber(note.labels));
  const reference = `[^${label}]`;
  const definition = `[^${label}]: `;

  // Below the definitions that end the note, one line down; otherwise after a blank line.
  const wanted = note.endsWithDefinition ? 1 : 2;
  const separator = "\n".repeat(Math.max(0, wanted - newlines));

  return {
    changes: [
      { from: state.selection.main.to, insert: reference },
      { from: end, insert: separator + definition },
    ],
    selection: { anchor: end + reference.length + separator.length + definition.length },
    scrollIntoView: true,
    userEvent: "input.footnote",
  };
}
