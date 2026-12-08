// The class names and markers of the footnote DOM in the editor: the contract between the code that
// writes it (`footnote-decorations.ts`, `render-inline.ts`) and the code that reads it
// (`footnote-navigation.ts`, the theme). One definition; no TypeScript file spells these strings
// (the stylesheet `footnotes.css` cannot import them and repeats the names, as `link-dom.ts`'s do).

/** The superscript number at a reference; `data-footnote-ref` is its index in the model. */
export const FOOTNOTE_REF_CLASS = "cm-footnote-ref";
/** A reference with no definition, shown as written. */
export const FOOTNOTE_BROKEN_CLASS = "cm-footnote-broken";
/** The Footnotes section at the end of the note. */
export const FOOTNOTES_SECTION_CLASS = "cm-footnotes";
/** One entry of the section; `data-footnote-entry` is its index (numbered), `data-footnote-unused`
 *  the index of an unused definition. */
export const FOOTNOTE_ENTRY_CLASS = "cm-footnote-entry";
/** An entry's ↩; `data-footnote-ref` is the model index of the reference it goes back to. */
export const FOOTNOTE_BACKREF_CLASS = "cm-footnote-backref";
/** The rendered text of one footnote (an entry, the hover card). */
export const FOOTNOTE_TEXT_CLASS = "cm-footnote-text";
/** The hover card (`hoverTooltip`'s element). */
export const FOOTNOTE_TOOLTIP_CLASS = "cm-tooltip-footnote";

export const FOOTNOTE_REF_ATTR = "data-footnote-ref";
export const FOOTNOTE_ENTRY_ATTR = "data-footnote-entry";
export const FOOTNOTE_UNUSED_ATTR = "data-footnote-unused";

/** A reference whose caret is on it: its source, kept quiet. */
export const FOOTNOTE_REF_SOURCE_CLASS = "cm-footnote-ref-source";
/** A reference to a definition that may sit in a part of the note not parsed yet. */
export const FOOTNOTE_PENDING_CLASS = "cm-footnote-pending";
/** Lines of a definition shown as written, and which line of the block they are. */
export const FOOTNOTE_DEF_LINE_CLASS = "cm-footnote-def-line";
export const FOOTNOTE_DEF_FIRST_CLASS = "cm-footnote-def-first";
export const FOOTNOTE_DEF_LAST_CLASS = "cm-footnote-def-last";
/** The Footnotes section's parts. */
export const FOOTNOTES_TITLE_CLASS = "cm-footnotes-title";
export const FOOTNOTES_LIST_CLASS = "cm-footnotes-list";
export const FOOTNOTES_EXTRA_CLASS = "cm-footnotes-unused";
/** An entry no one uses, or a definition that lost to an earlier one with the same label. */
export const FOOTNOTE_UNUSED_CLASS = "cm-footnote-unused";
export const FOOTNOTE_DUPLICATE_CLASS = "cm-footnote-duplicate";
export const FOOTNOTE_LABEL_CLASS = "cm-footnote-label";
export const FOOTNOTE_MARK_CLASS = "cm-footnote-mark";
/** Inline math in footnote text, and a block (list, code) shown as its text. */
export const FOOTNOTE_MATH_CLASS = "cm-footnote-math";
export const FOOTNOTE_RAW_CLASS = "cm-footnote-raw";

export const FOOTNOTE_DUPLICATE_ATTR = "data-footnote-duplicate";
