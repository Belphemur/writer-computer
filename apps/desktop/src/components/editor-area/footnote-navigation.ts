// Moving around footnotes (ADR 2026-12-07): a reference goes to its entry in the Footnotes section,
// an entry's ↩ goes back to that reference, an entry's text puts the caret in its definition
// (which reveals it for editing), and hovering a reference shows the rendered text. Every click is
// a link press through `lib/link-activation.ts`; the targets are in this note, so a middle click or
// Cmd/Ctrl+click does what a plain click does. Links inside the text keep the browser-link
// behaviour through the editor's own handlers (`wiki-link-extension.ts`, `link-navigation.ts`).
// Every scroll is `scrollIntoScroller` or `scrollPosToSafeTop`, never DOM `scrollIntoView`.
import { type Extension, Prec } from "@codemirror/state";
import { EditorView, hoverTooltip, type Tooltip } from "@codemirror/view";
import {
  FOOTNOTE_BACKREF_CLASS,
  FOOTNOTE_DUPLICATE_ATTR,
  FOOTNOTE_ENTRY_ATTR,
  FOOTNOTE_ENTRY_CLASS,
  FOOTNOTE_REF_ATTR,
  FOOTNOTE_REF_CLASS,
  FOOTNOTE_TOOLTIP_CLASS,
  FOOTNOTE_UNUSED_ATTR,
} from "@/lib/footnotes/dom";
import type { DefinitionItem, InlineItem } from "@/lib/footnotes/model";
import { renderFootnoteText } from "@/lib/footnotes/render-inline";
import {
  bindLinkActivation,
  linkActivationExtension,
  type LinkTarget,
} from "@/lib/link-activation";
import { RENDERED_LINK_CLASS, TAG_PILL_CLASS, WIKI_LINK_CLASS } from "@/lib/link-dom";
import { logger } from "@/lib/logger";
import { scrollIntoScroller } from "@/lib/scroll-into";
import { footnoteField } from "./footnote-decorations";
import { findOuterScroller, scrollPosToSafeTop } from "./editor-scroll";
import { renderedLinkTargetAt } from "./link-navigation";

const model = (view: EditorView) => view.state.field(footnoteField).model;

/** Markup of a link, tag or wiki link inside rendered footnote text. */
const LINK_IN_TEXT = `.${WIKI_LINK_CLASS}, .${RENDERED_LINK_CLASS}, .${TAG_PILL_CLASS}`;

// ------------------------------------------------------------------ actions

/** How many frames a jump waits for the section to be drawn before it gives up. */
const REVEAL_FRAMES = 8;

/** Scrolls the Footnotes entry matching `selector` into view. The section is a block widget at the
 *  end of the note and is not in the DOM while it is far off screen, so when it is missing the
 *  note's end is scrolled to first and the entry is looked for in the next measure cycles, a few
 *  frames at most. */
function revealEntry(view: EditorView, selector: string): void {
  const scroller = findOuterScroller(view.dom);
  if (!scroller) return;
  const show = (el: HTMLElement) => scrollIntoScroller(el, { scroller, block: "center" });
  const found = view.dom.querySelector<HTMLElement>(selector);
  if (found) return void show(found);
  scrollPosToSafeTop(view, scroller, view.state.doc.length, "auto");
  const attempt = (framesLeft: number) =>
    view.requestMeasure({
      read: () => view.dom.querySelector<HTMLElement>(selector),
      write: (el) => {
        if (el) show(el);
        else if (framesLeft > 0) requestAnimationFrame(() => attempt(framesLeft - 1));
        else logger.warn("app", "footnote entry was not rendered after scrolling to the note end");
      },
    });
  attempt(REVEAL_FRAMES);
}

function jumpToEntry(view: EditorView, refIndex: number): void {
  const entry = model(view).refs[refIndex]?.entry;
  if (entry === null || entry === undefined) return;
  revealEntry(view, `[${FOOTNOTE_ENTRY_ATTR}="${entry}"]`);
}

function jumpToReference(view: EditorView, refIndex: number): void {
  const ref = model(view).refs[refIndex];
  const scroller = findOuterScroller(view.dom);
  if (ref && scroller) scrollPosToSafeTop(view, scroller, ref.item.from, "smooth");
}

/** The caret to the start of a footnote's text: the definition (or inline footnote) shows its
 *  source, so it can be edited where it is written. */
function editSource(view: EditorView, source: DefinitionItem | InlineItem): void {
  view.dispatch({
    selection: { anchor: source.contentFrom },
    scrollIntoView: true,
    userEvent: "select.footnote",
  });
  view.focus();
}

const custom = (open: () => void): LinkTarget => ({ kind: "custom", open });

// ------------------------------------------------------------------ clicks

const indexOf = (el: Element, attr: string): number | null => {
  const raw = el.closest(`[${attr}]`)?.getAttribute(attr);
  return raw === null || raw === undefined ? null : Number(raw);
};

function footnoteTargetAt(event: MouseEvent, view: EditorView): LinkTarget | null {
  const el = event.target instanceof Element ? event.target : null;
  if (!el || !view.contentDOM.contains(el)) return null;
  if (el.closest(LINK_IN_TEXT)) return null; // the editor's link handlers own these

  if (el.closest(`.${FOOTNOTE_REF_CLASS}`)) {
    const ref = indexOf(el, FOOTNOTE_REF_ATTR);
    return ref === null ? null : custom(() => jumpToEntry(view, ref));
  }
  if (el.closest(`.${FOOTNOTE_BACKREF_CLASS}`)) {
    const ref = indexOf(el, FOOTNOTE_REF_ATTR);
    return ref === null ? null : custom(() => jumpToReference(view, ref));
  }
  if (!el.closest(`.${FOOTNOTE_ENTRY_CLASS}`)) return null;
  const entry = indexOf(el, FOOTNOTE_ENTRY_ATTR);
  const unused = indexOf(el, FOOTNOTE_UNUSED_ATTR);
  const duplicate = indexOf(el, FOOTNOTE_DUPLICATE_ATTR);
  const { entries, unused: unusedDefinitions, shadowed } = model(view);
  const source =
    entry !== null
      ? entries[entry]?.source
      : duplicate !== null
        ? shadowed[duplicate]
        : unusedDefinitions[unused ?? -1];
  return source ? custom(() => editSource(view, source)) : null;
}

// ------------------------------------------------------------------ hover card

function footnoteTooltip(view: EditorView, pos: number, side: -1 | 1): Tooltip | null {
  const { refs, entries } = model(view);
  const hit = refs.filter((r) => r.entry !== null && r.item.from <= pos && pos <= r.item.to);
  const ref = side < 0 ? hit[0] : hit[hit.length - 1];
  if (!ref || ref.entry === null) return null;
  const source = entries[ref.entry]!.source;
  return {
    pos: ref.item.from,
    end: ref.item.to,
    above: true,
    create() {
      const dom = document.createElement("div");
      dom.className = FOOTNOTE_TOOLTIP_CLASS;
      const disposers: (() => void)[] = [];
      dom.append(
        renderFootnoteText(
          {
            state: view.state,
            disposers,
            isDisposed: () => !view.dom.isConnected,
            // Math lands after the first paint: the card is placed again.
            onLayout: () => view.requestMeasure(),
          },
          source,
        ),
      );
      const unbind = bindLinkActivation(
        dom,
        (el) => renderedLinkTargetAt(el, view)?.target ?? null,
      );
      return {
        dom,
        destroy: () => {
          unbind();
          for (const stop of disposers) stop();
        },
      };
    },
  };
}

export function footnoteNavigation(): Extension {
  return [
    // Before the wiki and tag handlers (same precedence, earlier wins): this one answers only the
    // footnote markup and leaves links inside the text to them.
    Prec.highest(linkActivationExtension(footnoteTargetAt)),
    hoverTooltip(footnoteTooltip, { hoverTime: 250 }),
  ];
}

export const __testFootnoteNavigation = { footnoteTooltip };
