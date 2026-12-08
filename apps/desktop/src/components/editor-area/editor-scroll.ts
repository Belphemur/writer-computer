import type { EditorView } from "@codemirror/view";
import { EDITOR_SAFE_SCROLL_MARGIN } from "./editor-scroll-container";

/** The nearest ancestor of `root` that actually scrolls. Writer's `.cm-scroller`
 *  is `overflow: visible`; the real scroller is `EditorScrollContainer`. */
export function findOuterScroller(root: HTMLElement): HTMLElement | null {
  let node: HTMLElement | null = root.parentElement;
  while (node) {
    const { overflowY } = getComputedStyle(node);
    if (overflowY === "auto" || overflowY === "scroll") return node;
    node = node.parentElement;
  }
  return null;
}

/** Scroll `scroller` so the document height `docY` (a layout-model y, from the document's top)
 *  lands `offset` px below the scroller's top. Uses the layout model, not `coordsAtPos`, so it
 *  works outside the rendered viewport (see docs/editor.md). */
export function scrollDocYToOffset(
  view: EditorView,
  scroller: HTMLElement,
  docY: number,
  offset: number,
  behavior: ScrollBehavior,
) {
  const screenY = view.documentTop + docY;
  const scrollerRect = scroller.getBoundingClientRect();
  const delta = screenY - scrollerRect.top - offset;
  const max = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  const next = Math.max(0, Math.min(scroller.scrollTop + delta, max));
  scroller.scrollTo({ top: next, behavior });
}

/** Scroll `scroller` so the line block at `pos` lands at the top of the safe zone (below the
 *  fade mask). */
export function scrollPosToSafeTop(
  view: EditorView,
  scroller: HTMLElement,
  pos: number,
  behavior: ScrollBehavior,
) {
  const block = view.lineBlockAt(Math.min(pos, view.state.doc.length));
  scrollDocYToOffset(view, scroller, block.top, EDITOR_SAFE_SCROLL_MARGIN, behavior);
}
