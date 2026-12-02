import { useLayoutEffect, useState, type CSSProperties, type RefObject } from "react";

const MARGIN = 8;

interface PlacementOptions {
  /** Preferred width (px); shrinks to fit the container. */
  width: number;
  /** Upper bound for the height (px); shrinks to the room available on the open side. */
  maxHeight?: number;
  /** Which side of the anchor the popover opens on (`top` = above it). `auto` picks `top` when
   *  the room above holds `maxHeight`, else the side with more room, and never lets the height
   *  exceed that room. An explicit side keeps at least a readable height (120px). */
  side?: "top" | "bottom" | "auto";
  /** The element whose bounds the popover must stay inside; default: the nearest agent pane,
   *  else the window. */
  boundary?: string;
  /** Preferred left edge in viewport coordinates (a caret), instead of the anchor's left. */
  x?: number | null;
}

export interface Placement {
  /** Left offset relative to the anchor's left. */
  left: number;
  width: number;
  maxHeight: number;
  /** The side it opened on (`auto` resolved). */
  side: "top" | "bottom";
}

/** Pure placement maths, so it is testable without a DOM: given the anchor and boundary rects and
 *  the window height, the left offset (relative to the anchor), the width, the side and the max
 *  height that keep the popover inside the boundary and the window. */
export function computePlacement(
  anchor: { left: number; top: number; bottom: number },
  boundary: { left: number; right: number },
  viewportHeight: number,
  { width, maxHeight = 320, side = "top", x }: PlacementOptions,
): Placement {
  const room = Math.max(0, boundary.right - boundary.left - 2 * MARGIN);
  const w = Math.min(width, room);
  const rightEdge = boundary.right - MARGIN;
  const leftEdge = boundary.left + MARGIN;
  // Start aligned with the anchor, then slide left to stay inside, then right to not cross the edge.
  let left = x ?? anchor.left;
  if (left + w > rightEdge) left = rightEdge - w;
  if (left < leftEdge) left = leftEdge;
  const above = anchor.top - 2 * MARGIN;
  const below = viewportHeight - anchor.bottom - 2 * MARGIN;
  const resolved =
    side === "auto" ? (above >= maxHeight || above >= below ? "top" : "bottom") : side;
  const available = resolved === "top" ? above : below;
  return {
    left: left - anchor.left,
    width: w,
    side: resolved,
    maxHeight:
      side === "auto"
        ? Math.max(0, Math.min(maxHeight, available))
        : Math.max(120, Math.min(maxHeight, available)),
  };
}

export interface PlacementResult {
  /** `left` (relative to the anchor), `width` and `maxHeight`, for an absolutely positioned popover. */
  style: CSSProperties;
  side: "top" | "bottom";
  /** Viewport coordinates for a `position: fixed` popover: the left edge and the offset from the
   *  window's top (side bottom) or bottom (side top), 4px off the anchor. */
  fixed: { left: number; top: number; bottom: number };
}

const GAP = 4;

/** Where a popover goes: measured when it opens, when the window resizes, when the anchor changes
 *  size and when anything scrolls (a scroller moves the anchor), from one read of the anchor. */
export function usePopoverPlacement(
  anchorRef: RefObject<HTMLElement | null>,
  open: boolean,
  options: PlacementOptions & {
    /** Read when measuring: the caret's left edge, null to align with the anchor. */
    anchorX?: () => number | null;
    /** Re-measure when this changes (the token a caret-anchored popover belongs to). */
    watch?: unknown;
  },
): PlacementResult {
  const { width, maxHeight, side, boundary = "[data-agent-pane]", watch } = options;
  const getX = options.anchorX;
  const [result, setResult] = useState<PlacementResult>({
    style: { width },
    side: side === "top" ? "top" : "bottom",
    fixed: { left: 0, top: 0, bottom: 0 },
  });

  useLayoutEffect(() => {
    if (!open) return;
    const measure = () => {
      const anchor = anchorRef.current;
      if (!anchor) return;
      const a = anchor.getBoundingClientRect();
      const b = (anchor.closest(boundary) ?? document.documentElement).getBoundingClientRect();
      const bounds =
        b.width > 0 ? { left: b.left, right: b.right } : { left: 0, right: window.innerWidth };
      const p = computePlacement(a, bounds, window.innerHeight, {
        width,
        maxHeight,
        side,
        x: getX?.(),
      });
      const next: PlacementResult = {
        style: { left: p.left, width: p.width, maxHeight: p.maxHeight },
        side: p.side,
        fixed: {
          left: a.left + p.left,
          top: a.bottom + GAP,
          bottom: window.innerHeight - a.top + GAP,
        },
      };
      // the same numbers again (a scroll inside the popover) render nothing
      setResult((prev) => (JSON.stringify(prev) === JSON.stringify(next) ? prev : next));
    };
    measure();
    window.addEventListener("resize", measure);
    document.addEventListener("scroll", measure, true);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    if (anchorRef.current) observer?.observe(anchorRef.current);
    return () => {
      window.removeEventListener("resize", measure);
      document.removeEventListener("scroll", measure, true);
      observer?.disconnect();
    };
  }, [anchorRef, open, width, maxHeight, side, boundary, watch]);

  return result;
}
