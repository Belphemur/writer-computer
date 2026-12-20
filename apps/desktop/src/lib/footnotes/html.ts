// The rendered-HTML contract for footnotes (ADR 2026-12-07, SPECs/footnotes-spec.md): the
// Obsidian class names of the reference, the end section and its back arrows, and the ids the
// anchors point at. One place spells them: the `marked` extension writes them, the shared
// sanitiser allowlist admits only these, and the rendered-markdown click handling scrolls to them.

/** The superscript number at a reference: `<sup class="footnote-ref">`. */
export const FOOTNOTE_REF_CLASS = "footnote-ref";
/** The Footnotes section at the end of a rendered message. */
export const FOOTNOTES_SECTION_CLASS = "footnotes";
/** The ↩ back arrow in an entry, pointing back at its reference. */
export const FOOTNOTE_BACKREF_CLASS = "footnote-backref";

/** The only classes a rendered footnote may carry. */
export const FOOTNOTE_CLASSES = [
  FOOTNOTE_REF_CLASS,
  FOOTNOTES_SECTION_CLASS,
  FOOTNOTE_BACKREF_CLASS,
] as const;

/** The only ids a rendered footnote may carry: `fn-N` for an entry, `fnref-N-k` for a reference. */
export const FOOTNOTE_ID = /^(?:fn|fnref)-[A-Za-z0-9_-]+$/;

/** The id of an entry in the Footnotes section. */
export const footnoteEntryId = (number: number): string => `fn-${number}`;

/** The id of the `use`th (1-based) reference to footnote `number`. */
export const footnoteRefId = (number: number, use: number): string => `fnref-${number}-${use}`;

/** The target id of an in-page footnote anchor (`#fn-N` or `#fnref-N-k`), or null for any other
 *  link. Validated against the same id allowlist the sanitiser enforces. */
export function footnoteFragment(href: string | null): string | null {
  if (!href?.startsWith("#")) return null;
  const id = href.slice(1);
  return FOOTNOTE_ID.test(id) ? id : null;
}
