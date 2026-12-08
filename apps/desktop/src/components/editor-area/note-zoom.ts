import type { Point } from "@/lib/viewer-zoom";
import { liveEditorViews } from "@/lib/editor-views";
import { isPaneShown } from "@/lib/page-visibility";
import { EDITOR_SAFE_SCROLL_MARGIN } from "./editor-scroll-container";
import { findOuterScroller, scrollDocYToOffset } from "./editor-scroll";

/**
 * The reading position of a zoom, the one helper every zoom path goes through (gesture, key,
 * button). Zoom only changes a CSS variable, so the text reflows when CodeMirror re-measures.
 * Before the change: take the line block under the anchor (the first visible line for a key or a
 * button), where inside it the anchor falls (a wrapped paragraph is one block, and it grows with
 * the zoom) and the anchor's offset from the scroller's top, all from the layout model so it
 * holds off screen too. After the change, in the measure that sees the new size: scroll so the
 * same fraction of that block is at the same offset again (`docs/editor.md`: the outer scroller,
 * never the DOM `scrollIntoView`). The editor is the shown one in `liveEditorViews`; with none
 * shown (an image tab) the change is applied as is.
 */
export function holdReadingPosition(apply: () => void, anchor?: Point): void {
  const view = [...liveEditorViews.keys()].find((v) => isPaneShown(v.dom));
  const scroller = view ? findOuterScroller(view.dom) : null;
  if (!view || !scroller) return apply();
  const top = scroller.getBoundingClientRect().top;
  const offset = anchor ? anchor.y : EDITOR_SAFE_SCROLL_MARGIN;
  const docY = top + offset - view.documentTop;
  const block = view.lineBlockAtHeight(docY);
  const fraction = block.height > 0 ? (docY - block.top) / block.height : 0;
  apply();
  view.requestMeasure({
    read: () => null,
    write: () => {
      const moved = view.lineBlockAt(block.from);
      scrollDocYToOffset(view, scroller, moved.top + fraction * moved.height, offset, "auto");
    },
  });
}
