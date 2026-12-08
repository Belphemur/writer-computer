// The footnote model: what a note's references, definitions and inline footnotes add up to
// (ADR 2026-12-07). It takes the items a scanner found (the editor reads them from the Lezer tree,
// `scan.ts`; the HTML renderers and the Obsidian shim scan text with `syntax.ts`) and derives the
// numbers, the entries and the broken or unused ones, once, for every reader. Pure data.
//
// Numbering is by first use in document order, inline footnotes included; a label used again keeps
// its number. When a label is defined twice the first definition wins. A reference or inline
// footnote inside a footnote's own text is not followed: it takes no number and is no use of
// anything (a footnote cannot be nested).
import { labelKey } from "./syntax";

export interface ReferenceItem {
  kind: "reference";
  label: string;
  from: number;
  to: number;
}

export interface InlineItem {
  kind: "inline";
  from: number;
  to: number;
  /** The text between `^[` and `]`. */
  contentFrom: number;
  contentTo: number;
}

export interface DefinitionItem {
  kind: "definition";
  label: string;
  from: number;
  to: number;
  /** The text after `[^label]:`, through the last continuation line. */
  contentFrom: number;
  contentTo: number;
}

export type FootnoteItem = ReferenceItem | InlineItem | DefinitionItem;

/** One place a footnote is used: a `[^label]` or a `^[text]`. */
export interface FootnoteRef {
  /** Position among the note's references, in document order. */
  index: number;
  item: ReferenceItem | InlineItem;
  /** Its footnote's entry (`FootnoteModel.entries`), null when a label has no definition. */
  entry: number | null;
  /** Which use of its entry this is (0 for the first): the `a`, `b` of the back links. */
  use: number;
}

/** A numbered footnote: a label with a definition that is used, or an inline footnote. */
export interface FootnoteEntry {
  /** 1-based, by first use. */
  number: number;
  /** The definition, or the inline footnote itself. */
  source: DefinitionItem | InlineItem;
  /** Every use, as indexes into `FootnoteModel.refs`. */
  refs: readonly number[];
}

export interface FootnoteModel {
  refs: readonly FootnoteRef[];
  entries: readonly FootnoteEntry[];
  /** Definitions no one uses, in document order. */
  unused: readonly DefinitionItem[];
  /** Definitions that lost to an earlier one with the same label. */
  shadowed: readonly DefinitionItem[];
  /** Every label written, as a key (`labelKey`): what Insert footnote must not reuse. */
  labels: ReadonlySet<string>;
}

/** The model of `items` (any order). */
export function buildFootnoteModel(items: readonly FootnoteItem[]): FootnoteModel {
  const sorted = [...items].sort((a, b) => a.from - b.from || b.to - a.to);

  // Pass 1: drop what sits inside a footnote's own text, collect the winning definitions.
  const top: FootnoteItem[] = [];
  const definitions = new Map<string, DefinitionItem>();
  const shadowed: DefinitionItem[] = [];
  const labels = new Set<string>();
  let insideUntil = -1;
  for (const item of sorted) {
    if (item.kind !== "inline") labels.add(labelKey(item.label));
    if (item.from < insideUntil) continue;
    if (item.kind !== "reference") insideUntil = item.to;
    top.push(item);
    if (item.kind !== "definition") continue;
    const key = labelKey(item.label);
    if (definitions.has(key)) shadowed.push(item);
    else definitions.set(key, item);
  }

  // Pass 2: number by first use.
  const refs: FootnoteRef[] = [];
  const entries: { number: number; source: DefinitionItem | InlineItem; refs: number[] }[] = [];
  const entryOfKey = new Map<string, number>();
  for (const item of top) {
    if (item.kind === "definition") continue;
    const index = refs.length;
    if (item.kind === "inline") {
      refs.push({ index, item, entry: entries.length, use: 0 });
      entries.push({ number: entries.length + 1, source: item, refs: [index] });
      continue;
    }
    const key = labelKey(item.label);
    const definition = definitions.get(key);
    if (!definition) {
      refs.push({ index, item, entry: null, use: 0 });
      continue;
    }
    let entry = entryOfKey.get(key);
    if (entry === undefined) {
      entry = entries.length;
      entryOfKey.set(key, entry);
      entries.push({ number: entry + 1, source: definition, refs: [] });
    }
    refs.push({ index, item, entry, use: entries[entry]!.refs.length });
    entries[entry]!.refs.push(index);
  }

  const unused = [...definitions].filter(([key]) => !entryOfKey.has(key)).map(([, d]) => d);
  return { refs, entries, unused, shadowed, labels };
}

/** Every definition of the note, used or not, in document order. */
export function definitionsOf(model: FootnoteModel): DefinitionItem[] {
  const all: DefinitionItem[] = [...model.unused, ...model.shadowed];
  for (const e of model.entries) if (e.source.kind === "definition") all.push(e.source);
  return all.sort((a, b) => a.from - b.from);
}

/** The lowest positive integer no footnote label uses: `1`, `2`, ... */
export function nextFreeNumber(labels: ReadonlySet<string>): number {
  let n = 1;
  while (labels.has(String(n))) n++;
  return n;
}

/** The letter after a back link's arrow: `a`, `b`, ... `z`, `aa`, `ab` ... for the `use`th use. */
export function backrefLetter(use: number): string {
  let n = use;
  let out = "";
  do {
    out = String.fromCharCode(97 + (n % 26)) + out;
    n = Math.floor(n / 26) - 1;
  } while (n >= 0);
  return out;
}
