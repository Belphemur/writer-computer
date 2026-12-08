import type { EditorView } from "@codemirror/view";
import type { Point } from "@/lib/viewer-zoom";
import { liveEditorViews } from "@/lib/editor-views";
import { isPaneShown } from "@/lib/page-visibility";
import { EDITOR_SAFE_SCROLL_MARGIN } from "./editor-scroll-container";
import { findOuterScroller, scrollDocYToOffset } from "./editor-scroll";

// The newest hold wins: an older one's settle is dropped when a newer zoom (or a pane change that
// took its editor away) came first.
let latestHold = 0;

// What was seen before the first zoom of a run whose settle has not run yet. A second zoom in the
// same frame reflows a layout nobody corrected, so it only re-applies and the one settle uses this.
interface Capture {
  view: EditorView;
  point: Point;
  pos: number | null;
  before: { top: number } | null;
  block: { from: number };
  fraction: number;
}
let pendingCapture: Capture | null = null;

/**
 * The reading position of a zoom, the one helper every zoom path goes through (gesture, key,
 * button). Zoom only changes a CSS variable, so the text reflows when CodeMirror re-measures.
 *
 * Before the change: the document position under the anchor (the pointer; for a key or a button,
 * the middle of the first visible line) and where its line sits on screen. After the change: put
 * that position's line at the same screen offset again, so the line under the pointer stays the
 * same even when a wrapped paragraph rewraps. When the position has no line box (a widget, off
 * the rendered viewport), fall back to the same fraction of the layout block under the anchor.
 *
 * The scroll runs in a microtask after CodeMirror's measure cycle, never inside it: CodeMirror's
 * own scroll-anchor correction runs at the end of the cycle (`measure`, `@codemirror/view`'s
 * `scrollAnchorHeight` step, which also applies to a focused editor or after a wheel) and would
 * add a second delta to ours. Ours runs last and decides the final position, from the layout at
 * that time (`docs/editor.md`: the outer scroller, never the DOM `scrollIntoView`). The editor is
 * the shown one in `liveEditorViews`; with none shown (an image tab) the change is applied as is.
 */
export function holdReadingPosition(apply: () => void, anchor?: Point): void {
  const view = [...liveEditorViews.keys()].find((v) => isPaneShown(v.dom));
  const scroller = view ? findOuterScroller(view.dom) : null;
  if (!view || !scroller) return apply();
  if (pendingCapture?.view !== view) pendingCapture = capture(view, scroller, anchor);
  const seen = pendingCapture;
  apply();

  const hold = ++latestHold;
  const settle = () => {
    if (hold !== latestHold) return;
    pendingCapture = null;
    if (!view.dom.isConnected) return;
    // The document may have shrunk since the capture.
    const end = view.state.doc.length;
    const pos = seen.pos === null ? null : Math.min(seen.pos, end);
    const moved = pos === null || !seen.before ? null : view.coordsAtPos(pos);
    if (moved && seen.before) {
      scrollDocYToOffset(
        view,
        scroller,
        moved.top - view.documentTop,
        seen.before.top - scroller.getBoundingClientRect().top,
        "auto",
      );
    } else {
      const grown = view.lineBlockAt(Math.min(seen.block.from, end));
      scrollDocYToOffset(
        view,
        scroller,
        grown.top + seen.fraction * grown.height,
        seen.point.y,
        "auto",
      );
    }
  };
  view.requestMeasure({ read: () => null, write: () => queueMicrotask(settle) });
}

function capture(view: EditorView, scroller: HTMLElement, anchor?: Point): Capture {
  const rect = scroller.getBoundingClientRect();
  const point = anchor ?? { x: rect.width / 2, y: EDITOR_SAFE_SCROLL_MARGIN };
  const clientY = rect.top + point.y;
  const pos = view.posAtCoords({ x: rect.left + point.x, y: clientY }, false);
  const docY = clientY - view.documentTop;
  const block = view.lineBlockAtHeight(docY);
  return {
    view,
    point,
    pos,
    before: pos === null ? null : view.coordsAtPos(pos),
    block,
    fraction: block.height > 0 ? (docY - block.top) / block.height : 0,
  };
}
