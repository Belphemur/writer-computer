// Page visibility, one definition. `PageSlot` (`components/editor-area`) wraps every mounted tab
// and marks it with `pageSlotProps`; everything that asks "is this pane drawn?" (the editor
// registry, focus on reveal) reads that same marker through `isPaneShown`, never a CSS class, so
// the markup and its readers cannot drift apart. A node outside any slot (a standalone view in a
// test, the playground) counts as shown.
import { ViewPlugin } from "@codemirror/view";
import type { Extension } from "@codemirror/state";

/** The slot's attributes: its page kind and whether its tab is the active one. */
export const PAGE_KIND_ATTR = "data-page-kind";
export const PAGE_ACTIVE_ATTR = "data-active";

/**
 * The classes of a page slot (`PageSlot`, the one owner of page visibility). An inactive page is
 * out of the flow and hidden, and so is every descendant, with `!important` (`**:invisible!`):
 * `visibility: hidden` is inherited, but a child may set `visible` again, as Excalidraw's footer
 * (`.zen-mode-visibility`) does. `tests/page-slot-css.test.ts` compiles these through Tailwind.
 */
export const PAGE_SLOT_CLASS = {
  active: "relative z-10 h-full",
  inactive: "absolute inset-0 invisible pointer-events-none **:invisible!",
} as const;
const SLOT = `[${PAGE_KIND_ATTR}]`;

/** What `PageSlot` spreads onto its element. */
export function pageSlotProps(kind: string, isActive: boolean) {
  return { [PAGE_KIND_ATTR]: kind, [PAGE_ACTIVE_ATTR]: isActive, inert: !isActive };
}

/** The slot around `el`, or null outside one. */
export function pageSlotOf(el: Element): HTMLElement | null {
  return el.closest<HTMLElement>(SLOT);
}

/** Is the page that holds `el` the active one? True outside any slot. */
export function isPaneShown(el: Element): boolean {
  const slot = pageSlotOf(el);
  return !slot || slot.getAttribute(PAGE_ACTIVE_ATTR) !== "false";
}

/** Focus the editor when its page is revealed (tab switch): watches its slot's marker. The one
 *  extension for the note editor and the code editor. */
export function focusOnReveal(isDisposed: () => boolean): Extension {
  return ViewPlugin.define((view) => {
    const slot = pageSlotOf(view.dom);
    if (!slot) return { destroy() {} };
    let wasShown = isPaneShown(view.dom);
    const mo = new MutationObserver(() => {
      if (isDisposed()) return;
      const shown = isPaneShown(view.dom);
      if (!wasShown && shown) view.focus();
      wasShown = shown;
    });
    mo.observe(slot, { attributes: true, attributeFilter: [PAGE_ACTIVE_ATTR] });
    return { destroy: () => mo.disconnect() };
  });
}
