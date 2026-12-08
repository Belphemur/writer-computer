// Footnotes in the live editor (ADR 2026-12-07, SPECs/footnotes-spec.md). One StateField owns it
// all, since block-spanning replacements cannot come from a view plugin: it derives the footnote
// model from the Lezer tree and emits
//   - a superscript number over every `[^label]` and `^[text]` (the raw text while the selection
//     touches it; a reference with no definition stays as written, styled as broken),
//   - a collapsed block over every definition (atomic, so the caret skips it; its raw lines show,
//     styled, while the selection is in them),
//   - the Footnotes section as one block widget after the last line.
// The note stays the only source of truth: nothing here writes to it. Clicks, jumps and the hover
// card are `footnote-navigation.ts`; the text of an entry is `lib/footnotes/render-inline.ts`.
import {
  type EditorState,
  type Extension,
  type Range,
  type SelectionRange,
  StateField,
} from "@codemirror/state";
import { syntaxTree } from "@codemirror/language";
import type { SyntaxNode } from "@lezer/common";
import { Decoration, type DecorationSet, EditorView, WidgetType } from "@codemirror/view";
import {
  FOOTNOTE_BACKREF_CLASS,
  FOOTNOTE_BROKEN_CLASS,
  FOOTNOTE_DEF_FIRST_CLASS,
  FOOTNOTE_DEF_LAST_CLASS,
  FOOTNOTE_DEF_LINE_CLASS,
  FOOTNOTE_DUPLICATE_ATTR,
  FOOTNOTE_DUPLICATE_CLASS,
  FOOTNOTE_ENTRY_ATTR,
  FOOTNOTE_ENTRY_CLASS,
  FOOTNOTE_LABEL_CLASS,
  FOOTNOTE_MARK_CLASS,
  FOOTNOTE_PENDING_CLASS,
  FOOTNOTE_REF_ATTR,
  FOOTNOTE_REF_CLASS,
  FOOTNOTE_REF_SOURCE_CLASS,
  FOOTNOTE_UNUSED_ATTR,
  FOOTNOTE_UNUSED_CLASS,
  FOOTNOTES_EXTRA_CLASS,
  FOOTNOTES_LIST_CLASS,
  FOOTNOTES_SECTION_CLASS,
  FOOTNOTES_TITLE_CLASS,
} from "@/lib/footnotes/dom";
import "@/lib/footnotes/footnotes.css";
import {
  backrefLetter,
  type DefinitionItem,
  definitionsOf,
  type FootnoteModel,
} from "@/lib/footnotes/model";
import { renderFootnoteText } from "@/lib/footnotes/render-inline";
import { footnoteModelOf } from "@/lib/footnotes/scan";
import { unfurlFreezeFacet } from "@/lib/prosemark-core/main";
import { selectionTouchesRange, treeChanged } from "@/lib/prosemark-core/utils";
import { getEffectiveSelectionRanges } from "./drag-selection-gate";

interface FootnoteFieldValue {
  model: FootnoteModel;
  /** What the Footnotes section shows, as one string: its widget is kept while this is equal. */
  signature: string;
  decorations: DecorationSet;
  /** The collapsed definitions, for `atomicRanges`. */
  atomic: DecorationSet;
}

// ------------------------------------------------------------------ widgets

/** The superscript number. Its identity is what it shows and where it points (indexes, never
 *  document positions: `docs/editor.md`, "Don't store document positions on widget instances"). */
class RefWidget extends WidgetType {
  constructor(
    readonly number: number,
    readonly refIndex: number,
  ) {
    super();
  }

  eq(other: RefWidget): boolean {
    return other.number === this.number && other.refIndex === this.refIndex;
  }

  toDOM(): HTMLElement {
    const sup = document.createElement("sup");
    sup.className = FOOTNOTE_REF_CLASS;
    sup.setAttribute(FOOTNOTE_REF_ATTR, String(this.refIndex));
    sup.textContent = String(this.number);
    return sup;
  }

  // The click is the navigation extension's (a link press, claimed on mousedown).
  ignoreEvent(): boolean {
    return false;
  }
}

/** Stops the note-icon watches of a section's links once CodeMirror drops it. */
const stops = new WeakMap<HTMLElement, (() => void)[]>();

function text(tag: string, className: string, content?: string): HTMLElement {
  const el = document.createElement(tag);
  el.className = className;
  if (content !== undefined) el.textContent = content;
  return el;
}

/** The Footnotes section. `state` is the snapshot its texts are rendered from (an immutable state,
 *  used only in `toDOM`); a click looks its target up live in the field. */
class FootnotesWidget extends WidgetType {
  constructor(
    readonly signature: string,
    readonly model: FootnoteModel,
    readonly state: EditorState,
  ) {
    super();
  }

  eq(other: FootnotesWidget): boolean {
    return other.signature === this.signature;
  }

  get estimatedHeight(): number {
    const { entries, unused, shadowed } = this.model;
    return 64 + 26 * (entries.length + unused.length + shadowed.length);
  }

  toDOM(view: EditorView): HTMLElement {
    const disposers: (() => void)[] = [];
    const ctx = {
      state: this.state,
      disposers,
      isDisposed: () => !view.dom.isConnected,
      // Math lands after the first paint and changes the height: measured, never guessed.
      onLayout: () => view.requestMeasure(),
    };
    const section = text("section", FOOTNOTES_SECTION_CLASS);
    section.append(text("div", FOOTNOTES_TITLE_CLASS, "Footnotes"));
    stops.set(section, disposers);

    const { entries, unused, shadowed } = this.model;
    if (entries.length > 0) {
      const list = text("ol", FOOTNOTES_LIST_CLASS);
      entries.forEach((entry, i) => {
        const li = text("li", FOOTNOTE_ENTRY_CLASS);
        li.setAttribute(FOOTNOTE_ENTRY_ATTR, String(i));
        const body = renderFootnoteText(ctx, entry.source);
        li.append(body);
        // One ↩ per use, after the text's last paragraph so it reads inline.
        const tail = body.lastElementChild ?? body;
        entry.refs.forEach((refIndex, use) => {
          const back = text(
            "span",
            FOOTNOTE_BACKREF_CLASS,
            entry.refs.length > 1 ? `↩ ${backrefLetter(use)}` : "↩",
          );
          back.setAttribute(FOOTNOTE_REF_ATTR, String(refIndex));
          tail.append(back);
        });
        list.append(li);
      });
      section.append(list);
    }
    const extra = [
      ...unused.map((definition, i) => ({ definition, i, duplicate: false })),
      ...shadowed.map((definition, i) => ({ definition, i, duplicate: true })),
    ];
    if (extra.length > 0) {
      const list = text("ul", FOOTNOTES_EXTRA_CLASS);
      for (const { definition, i, duplicate } of extra) {
        const li = text(
          "li",
          `${FOOTNOTE_ENTRY_CLASS} ${duplicate ? FOOTNOTE_DUPLICATE_CLASS : FOOTNOTE_UNUSED_CLASS}`,
        );
        li.setAttribute(duplicate ? FOOTNOTE_DUPLICATE_ATTR : FOOTNOTE_UNUSED_ATTR, String(i));
        li.append(text("span", FOOTNOTE_LABEL_CLASS, `[^${definition.label}]`));
        if (duplicate) li.append(text("span", FOOTNOTE_MARK_CLASS, "duplicate"));
        li.append(renderFootnoteText(ctx, definition));
        list.append(li);
      }
      section.append(list);
    }
    return section;
  }

  destroy(dom: HTMLElement): void {
    for (const stop of stops.get(dom) ?? []) stop();
    stops.delete(dom);
  }

  // Backrefs and entries are the navigation extension's; links inside are the editor's link handlers.
  ignoreEvent(): boolean {
    return false;
  }
}

// ------------------------------------------------------------------ decorations

const refSource = Decoration.mark({ class: FOOTNOTE_REF_SOURCE_CLASS });
const brokenRef = Decoration.mark({ class: `${FOOTNOTE_REF_CLASS} ${FOOTNOTE_BROKEN_CLASS}` });
const collapsed = Decoration.replace({ block: true });
const pendingRef = Decoration.mark({ class: `${FOOTNOTE_REF_CLASS} ${FOOTNOTE_PENDING_CLASS}` });
const defLine = (...more: string[]) =>
  Decoration.line({ class: [FOOTNOTE_DEF_LINE_CLASS, ...more].join(" ") });
const defLines = {
  first: defLine(FOOTNOTE_DEF_FIRST_CLASS),
  middle: defLine(),
  last: defLine(FOOTNOTE_DEF_LAST_CLASS),
  only: defLine(FOOTNOTE_DEF_FIRST_CLASS, FOOTNOTE_DEF_LAST_CLASS),
};

/** Where the section's entries are shown, as text, so the widget is rebuilt only when it changes. */
function signatureOf(state: EditorState, model: FootnoteModel): string {
  const parts: string[] = [];
  for (const e of model.entries) {
    parts.push(
      `${e.number}|${e.source.kind}|${e.refs.join(",")}|${state.sliceDoc(e.source.contentFrom, e.source.contentTo)}`,
    );
  }
  for (const d of model.unused) {
    parts.push(`u|${d.label}|${state.sliceDoc(d.contentFrom, d.contentTo)}`);
  }
  for (const d of model.shadowed) {
    parts.push(`d|${d.label}|${state.sliceDoc(d.contentFrom, d.contentTo)}`);
  }
  return parts.join("\u0001");
}

/** The whole lines a definition occupies, or null when something else shares its first line (a
 *  list bullet): that one is never collapsed, so nothing the writer typed is hidden with it. Blank
 *  lines up to the next definition go with it, so a run of definitions leaves no gaps. */
function collapsibleRange(
  state: EditorState,
  definition: DefinitionItem,
  next: DefinitionItem | undefined,
): { from: number; to: number } | null {
  const { doc } = state;
  const first = doc.lineAt(definition.from);
  if (!/^[\s>]*$/.test(doc.sliceString(first.from, definition.from))) return null;
  const last = doc.lineAt(definition.to);
  let to = last.to;
  if (next) {
    const nextLine = doc.lineAt(next.from).number;
    let blank = nextLine - 1 > last.number;
    for (let n = last.number + 1; blank && n < nextLine; n++)
      blank = /^[\s>]*$/.test(doc.line(n).text);
    if (blank) to = doc.line(nextLine - 1).to;
  }
  return { from: first.from, to };
}

/** Is `pos` inside a Markdown table? The tables feature draws a table's cells itself, over that
 *  range, so the reference there is counted (it numbers its footnote) but gets no widget of its own. */
function insideTable(state: EditorState, pos: number): boolean {
  for (let n: SyntaxNode | null = syntaxTree(state).resolveInner(pos, 1); n; n = n.parent) {
    if (n.name === "Table") return true;
  }
  return false;
}

function derive(
  state: EditorState,
  fullModel: FootnoteModel,
  signature: string,
  selection: readonly SelectionRange[],
): FootnoteFieldValue {
  const { doc } = state;
  // A long note is parsed in the background: past the parsed part nothing is known yet, so a
  // definition that is not found may only not be parsed, and an "unused" one may be used there.
  const partial = syntaxTree(state).length < doc.length;
  const model = partial ? { ...fullModel, unused: [], shadowed: [] } : fullModel;
  const decos: Range<Decoration>[] = [];
  const atomic: Range<Decoration>[] = [];

  for (const ref of model.refs) {
    const { from, to } = ref.item;
    if (insideTable(state, from)) continue;
    if (ref.entry === null) {
      decos.push((partial ? pendingRef : brokenRef).range(from, to));
    } else if (selectionTouchesRange(selection, { from, to })) {
      decos.push(refSource.range(from, to));
    } else {
      const { number } = model.entries[ref.entry]!;
      decos.push(Decoration.replace({ widget: new RefWidget(number, ref.index) }).range(from, to));
    }
  }

  const definitions = definitionsOf(fullModel);
  definitions.forEach((definition, i) => {
    const range = collapsibleRange(state, definition, definitions[i + 1]);
    if (range && !selectionTouchesRange(selection, range)) {
      decos.push(collapsed.range(range.from, range.to));
      atomic.push(collapsed.range(range.from, range.to));
      return;
    }
    // Shown as written: the lines of the definition, styled as one block.
    const firstLine = doc.lineAt(definition.from).number;
    const lastLine = doc.lineAt(definition.to).number;
    for (let n = firstLine; n <= lastLine; n++) {
      const deco =
        firstLine === lastLine
          ? defLines.only
          : n === firstLine
            ? defLines.first
            : n === lastLine
              ? defLines.last
              : defLines.middle;
      decos.push(deco.range(doc.line(n).from));
    }
  });

  if (model.entries.length > 0 || model.unused.length > 0 || model.shadowed.length > 0) {
    decos.push(
      Decoration.widget({
        widget: new FootnotesWidget(
          partial ? `${signature}\u0002partial` : signature,
          model,
          state,
        ),
        block: true,
        side: 1,
      }).range(doc.length),
    );
  }
  return {
    model: fullModel,
    signature,
    decorations: Decoration.set(decos, true),
    atomic: Decoration.set(atomic, true),
  };
}

/** The footnote state of an editor: its model and decorations. Navigation reads the model here. */
export const footnoteField: StateField<FootnoteFieldValue> = StateField.define<FootnoteFieldValue>({
  create(state) {
    const model = footnoteModelOf(state);
    return derive(state, model, signatureOf(state, model), getEffectiveSelectionRanges(state));
  },
  update(value, tr) {
    const structural = tr.docChanged || treeChanged(tr);
    // While a drag is in flight the selection (and so the reveal) is frozen.
    const selected = tr.selection !== undefined && !tr.state.facet(unfurlFreezeFacet);
    if (!structural && !selected) return value;
    const model = structural ? footnoteModelOf(tr.state) : value.model;
    const signature = structural ? signatureOf(tr.state, model) : value.signature;
    return derive(tr.state, model, signature, getEffectiveSelectionRanges(tr.state));
  },
  provide: (f) => [
    EditorView.decorations.from(f, (v) => v.decorations),
    EditorView.atomicRanges.of((view) => view.state.field(f).atomic),
  ],
});

export function footnoteDecorations(): Extension {
  return footnoteField;
}
