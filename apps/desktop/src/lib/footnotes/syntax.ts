// Obsidian footnote syntax (ADR 2026-12-07, SPECs/footnotes-spec.md): the one place that knows
// what a label is, where a definition starts, how long an inline footnote runs and how labels are
// matched. The editor's Lezer extension, the footnote model and (later) the `marked` extension
// and the Obsidian shim all read it, so a rule changes here once. Pure text: no CodeMirror, no DOM.

/** Columns of indentation that continue a definition (and that a definition's own first line must
 *  stay under: four columns would be an indented code block). */
export const DEFINITION_INDENT = 4;

// A label is one or more characters, none of them whitespace or `]` (Obsidian's rule): `1`,
// `smith-2020` and `note` all work, `two words` does not.
const REFERENCE = /^\[\^([^\s\]]+)\]/;
const DEFINITION = /^\[\^([^\s\]]+)\]:[ \t]?/;

/** The match of a footnote reference at the start of `src`: `[^label]`. */
export interface ReferenceMatch {
  label: string;
  /** Characters the whole `[^label]` takes. */
  length: number;
}

/** A reference `[^label]` starting `src` (a tokenizer's position), or null. The caller rules out a
 *  `[` right before it (`[[^x]]` is not a footnote) and anything inside code or math. */
export function matchReferenceAtStart(src: string): ReferenceMatch | null {
  const m = REFERENCE.exec(src);
  return m ? { label: m[1]!, length: m[0].length } : null;
}

/** The match of a definition's first line. */
export interface DefinitionStart {
  label: string;
  /** Characters of `[^label]:` and the one space or tab after it. */
  markLength: number;
}

/** A definition `[^label]: ` at the start of `text` (a line, past its indent and any `>` quote
 *  marks), or null. The caller checks the indent against `DEFINITION_INDENT`. */
export function matchDefinitionStart(text: string): DefinitionStart | null {
  const m = DEFINITION.exec(text);
  return m ? { label: m[1]!, markLength: m[0].length } : null;
}

/** For every `[` in `src` the index of the `]` that closes it, in one pass (`\\x` is skipped, an
 *  unmatched bracket has no entry). A tokenizer asks it once per paragraph and then looks each
 *  candidate up, so a paragraph of unfinished `^[` does not rescan its rest for every one. */
export function bracketPairs(src: string): Map<number, number> {
  const pairs = new Map<number, number>();
  const open: number[] = [];
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (c === "\\") i++;
    else if (c === "[") open.push(i);
    else if (c === "]") {
      const from = open.pop();
      if (from !== undefined) pairs.set(from, i);
    }
  }
  return pairs;
}

/** The inline footnote `^[text]` at `at` in `src`: the characters it takes, or null. Brackets
 *  inside must balance (`^[see [[Note]]]` is one footnote) and `\]` does not close it; empty text
 *  is not a footnote. `pairs` is `bracketPairs(src)`, passed when the caller has it already. */
export function matchInlineFootnoteAt(
  src: string,
  at: number,
  pairs: Map<number, number> = bracketPairs(src),
): { length: number } | null {
  if (!src.startsWith("^[", at)) return null;
  const close = pairs.get(at + 1);
  return close !== undefined && close > at + 2 ? { length: close + 1 - at } : null;
}

/** The inline footnote `^[text]` starting `src`. */
export function matchInlineFootnoteAtStart(src: string): { length: number } | null {
  return matchInlineFootnoteAt(src, 0);
}

/** The key two labels are compared by: labels match case-insensitively after trimming, like link
 *  labels. */
export function labelKey(label: string): string {
  return label.trim().toLowerCase();
}

/** Does a line continue a definition that is open? `indent` is its indentation in columns relative
 *  to the definition's block (a note's left edge, or past a quote's `>`), `blank` is whether it has
 *  no text. A blank line stays inside (the line after it decides); text must be indented by
 *  `DEFINITION_INDENT`. The Lezer composite and any text scanner both ask this. */
export function continuesDefinition(indent: number, blank: boolean): boolean {
  return blank || indent >= DEFINITION_INDENT;
}

/** `text` without its footnote references: for a heading's title in the outline and anchors. Code
 *  spans and escaped brackets are kept: they are not references. */
export function stripReferences(text: string): string {
  return text
    .replace(/(`+)[^`]*?\1|(?<![[\\])\[\^[^\s\]]+\]/g, (m) => (m.startsWith("`") ? m : ""))
    .replace(/[ \t]{2,}/g, " ");
}

/** Every label written in `text`, as keys, by a plain scan (no parse): what Insert footnote falls
 *  back to when the syntax tree does not cover the note yet. It over-counts (code, math), which only
 *  makes it skip a number it did not need to. */
export function writtenLabels(text: string): Set<string> {
  const keys = new Set<string>();
  for (const m of text.matchAll(/\[\^([^\s\]]+)\]/g)) keys.add(labelKey(m[1]!));
  return keys;
}

/** Does the note end with a definition: its last line with text, walking back over blank and
 *  indented lines, starts one (`>` quote marks skipped). The plain-text twin of the tree check. */
export function endsWithDefinition(text: string): boolean {
  const lines = text.split("\n");
  for (let i = lines.length - 1; i >= 0; i--) {
    // The quote's own marks (`>` and the one space after each) go; what is left is the line in the
    // quote's block, whose indent is what continues a definition.
    const body = lines[i]!.slice(/^(?: {0,3}>[ ]?)*/.exec(lines[i]!)![0].length);
    if (body.trim() === "") continue;
    const indent = body.length - body.trimStart().length;
    if (continuesDefinition(indent, false)) continue;
    return matchDefinitionStart(body.trimStart()) !== null;
  }
  return false;
}
