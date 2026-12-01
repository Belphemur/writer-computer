/**
 * Inline quotes in the composer (`lib/inline-quote.ts`): each block of the text is drawn as one
 * block widget (a `Decoration.replace` from a state field, atomic like a pill) with the label of
 * the selection (a link to the note at its lines), the verbatim text, clamped and scrollable, and
 * a remove button. The document keeps the blockquote text; Backspace, the clipboard and the sent
 * prompt see that text. Pure CodeMirror, testable with an `EditorState`.
 */
import { isolateHistory } from "@codemirror/commands";
import {
  ChangeSet,
  Text,
  EditorSelection,
  EditorState,
  StateField,
  Transaction,
  type Range,
  type TransactionSpec,
} from "@codemirror/state";
import { Decoration, EditorView, WidgetType, type DecorationSet } from "@codemirror/view";
import { bindLinkActivation } from "@/lib/link-activation";
import type { SelectionRef } from "@features/agent/web/lib/events";
import { selectionLabel } from "@features/agent/web/lib/context-text";
import { parseQuotes, quoteInsertion, type Quote } from "@features/agent/web/lib/inline-quote";
import type { ScreenPoint } from "@features/agent/web/lib/composer-handle";
import { vaultLineTarget } from "./agent-links";

type QuoteData = Pick<Quote, "path" | "fromLine" | "toLine" | "text">;

class QuoteWidget extends WidgetType {
  constructor(readonly quote: QuoteData) {
    super();
  }
  eq(other: QuoteWidget) {
    const a = this.quote;
    const b = other.quote;
    return (
      a.path === b.path && a.fromLine === b.fromLine && a.toLine === b.toLine && a.text === b.text
    );
  }
  toDOM(view: EditorView) {
    const { path, fromLine, toLine, text } = this.quote;
    const root = document.createElement("div");
    root.className = "agent-quote-block";
    root.dataset.agentQuote = "";
    const head = root.appendChild(document.createElement("div"));
    head.className = "agent-quote-head";
    const label = head.appendChild(document.createElement("button"));
    label.type = "button";
    label.className = "agent-quote-label";
    label.title = `${path} · lines ${fromLine}-${toLine}`;
    label.textContent = selectionLabel(path, fromLine, toLine);
    // a link like any other: left, middle and Cmd/Ctrl+click (SPECs/link-activation-spec.md)
    bindLinkActivation(
      root,
      (el) => (el.closest(".agent-quote-label") ? target(this.quote) : null),
      {
        claimPress: true,
      },
    );
    const remove = head.appendChild(document.createElement("button"));
    remove.type = "button";
    remove.className = "agent-quote-remove";
    remove.setAttribute("aria-label", "Remove quote");
    remove.textContent = "×";
    remove.addEventListener("mousedown", (e) => e.preventDefault()); // keep the composer focus
    remove.addEventListener("click", () => removeQuoteAt(view, view.posAtDOM(root)));
    const body = root.appendChild(document.createElement("div"));
    body.className = "agent-quote-text";
    body.textContent = text;
    return root;
  }
  // buttons and the label handle their own clicks; the editor leaves the widget alone
  ignoreEvent() {
    return true;
  }
}

const target = (q: QuoteData) => vaultLineTarget(q.path, q.fromLine);

/** Deletes the block at `pos` with the newline after it (the comment line stays). */
function removeQuoteAt(view: EditorView, pos: number) {
  const q = parseQuotes(view.state.doc.toString()).find((x) => x.from <= pos && pos <= x.to);
  if (!q) return;
  view.dispatch({
    changes: { from: q.from, to: Math.min(q.to + 1, view.state.doc.length) },
    userEvent: "delete",
  });
  view.focus();
}

function buildQuotes(state: EditorState): DecorationSet {
  const ranges: Range<Decoration>[] = parseQuotes(state.doc.toString()).map((q) =>
    Decoration.replace({ widget: new QuoteWidget(q), block: true }).range(q.from, q.to),
  );
  return Decoration.set(ranges);
}

type Change = { from: number; to: number; insert: string };

const sameQuote = (a: Quote, b: Quote) =>
  a.from === b.from &&
  a.to === b.to &&
  a.path === b.path &&
  a.fromLine === b.fromLine &&
  a.toLine === b.toLine &&
  a.text === b.text;

/** Does every block of `doc` that `changes` does not wholly delete come out of it unchanged (same
 *  place, path, lines and text, neither grown nor broken)? */
function blocksSurvive(doc: Text, changes: ChangeSet): boolean {
  const ranges: [number, number][] = [];
  changes.iterChangedRanges((from, to) => void ranges.push([from, to]));
  const next = parseQuotes(changes.apply(doc).toString());
  return parseQuotes(doc.toString()).every((q) => {
    if (ranges.some(([from, to]) => from <= q.from && to >= q.to)) return true; // deleted whole
    const mapped = { ...q, from: changes.mapPos(q.from, 1), to: changes.mapPos(q.to, -1) };
    return next.some((n) => sameQuote(n, mapped));
  });
}

const survives = (doc: Text, c: Change) => blocksSurvive(doc, ChangeSet.of(c, doc.length));

/** The edits to try for a typed or deleted `change` that would break or grow a block, best first:
 *  an insert at a block's end goes to the comment line under it, one at its start goes on a line
 *  of its own above it, a `>` typed right under a block gets a newline so it does not join, and
 *  a deletion that joins the comment line onto a block takes the whole block with it. */
function repairs(doc: string, c: Change): Change[] {
  const out: Change[] = [];
  const typed = c.insert;
  for (const q of parseQuotes(doc)) {
    if (c.from === q.to && c.to > c.from) {
      // typed over a range that starts at the block's end: keep the newline, replace the rest
      if (typed !== "" && q.to < doc.length) out.push({ ...c, from: q.to + 1 });
      // a pure deletion that joins the comment line onto the block takes the whole block
      if (typed === "") out.push({ ...c, from: q.from });
    }
    if (c.from === q.to && c.to === q.to) {
      out.push(
        q.to === doc.length
          ? { from: q.to, to: q.to, insert: `\n${typed}` }
          : { from: q.to + 1, to: q.to + 1, insert: typed },
      );
      if (typed.startsWith(">") && q.to < doc.length)
        out.push({ from: q.to + 1, to: q.to + 1, insert: `\n${typed}` });
    }
    if (c.from === q.from && c.to === q.from)
      out.push({ ...c, insert: typed.endsWith("\n") ? typed : `${typed}\n` });
    if (typed.startsWith(">") && c.from === c.to && c.from === q.to + 1)
      out.push({ ...c, insert: `\n${typed}` });
  }
  return out;
}

/** A block is atomic for input: a user edit never changes an existing block's path, lines or text,
 *  never joins a line onto it and never grows it (a `>` line typed under it). The text stays the
 *  only model: the edit is checked against `parseQuotes` of the document, then kept, repaired
 *  (see `repairs`) or refused. Programmatic changes (the composer's own text push, undo) and
 *  whole-block deletes pass. */
export const quoteInputFilter = EditorState.transactionFilter.of((tr) => {
  if (!tr.docChanged) return tr.selection && tr.isUserEvent("select") ? offEdges(tr) : tr;
  if (!(tr.isUserEvent("input") || tr.isUserEvent("delete"))) return tr;
  const doc = tr.startState.doc;
  const text = doc.toString();
  if (parseQuotes(text).length === 0) return tr;
  if (blocksSurvive(doc, tr.changes)) return tr;
  const changes: Change[] = [];
  tr.changes.iterChanges((from, to, _a, _b, insert) =>
    changes.push({ from, to, insert: insert.toString() }),
  );
  if (changes.length !== 1) return []; // a multi-range edit that breaks a block is refused
  const fix = repairs(text, changes[0]!).find((c) => survives(doc, c));
  if (!fix) return [];
  const spec: TransactionSpec = {
    changes: fix,
    selection: EditorSelection.cursor(fix.from + (fix.insert.length || 0)),
    userEvent: tr.annotation(Transaction.userEvent),
    scrollIntoView: tr.scrollIntoView,
  };
  return [spec];
});

/** A caret the user moves never rests on a block's edge, so typing and an IME composition never
 *  start there: at a block's end it goes to the start of the comment line, at its start to the end
 *  of the line above; arriving from the other side it steps over the block (arrow keys stay able
 *  to pass it). The repairs above are the fallback for edits that still arrive at an edge. */
function offEdges(tr: Transaction): Transaction | TransactionSpec[] {
  const main = tr.newSelection.main;
  if (!main.empty) return tr;
  const doc = tr.startState.doc;
  const prev = tr.startState.selection.main.head;
  for (const q of parseQuotes(doc.toString())) {
    let to = -1;
    // by direction: moving forward onto the start (or backward onto the end) steps over the block
    // in one press; any other arrival (a click, the near side) goes to the near side
    if (main.head === q.from) to = prev < q.from ? q.to + 1 : q.from - 1;
    else if (main.head === q.to) to = prev > q.to ? q.from - 1 : q.to + 1;
    if (to >= 0 && to <= doc.length && to !== main.head)
      return [{ selection: EditorSelection.cursor(to), userEvent: "select", scrollIntoView: true }];
  }
  return tr;
}

export const quoteField = StateField.define<DecorationSet>({
  create: buildQuotes,
  update: (value, tr) => (tr.docChanged ? buildQuotes(tr.state) : value),
  provide: (f) => [
    EditorView.decorations.from(f),
    EditorView.atomicRanges.of((v) => v.state.field(f)),
  ],
});

/** Puts one quote block per selection into the composer: at the screen `point` (a drop), else at
 *  the caret when the view is focused, else at the end. Never inside a block. The caret lands on
 *  the empty comment line under the last block and the view takes focus. One history event. */
export function insertQuotesInView(
  view: EditorView,
  sels: readonly SelectionRef[],
  point?: ScreenPoint,
): void {
  const doc = view.state.doc.toString();
  let pos = point
    ? (view.posAtCoords(point, false) ?? doc.length)
    : view.hasFocus
      ? view.state.selection.main.head
      : doc.length;
  const inside = parseQuotes(doc).find((q) => pos > q.from && pos < q.to);
  if (inside) pos = inside.to;
  const { insert, caret } = quoteInsertion(doc, pos, sels);
  view.dispatch({
    changes: { from: pos, insert },
    selection: { anchor: caret },
    scrollIntoView: true,
    userEvent: "input.drop",
    annotations: isolateHistory.of("full"),
  });
  view.focus();
}
