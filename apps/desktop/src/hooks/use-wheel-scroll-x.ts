import { useEffect, type RefObject } from "react";

/** Pixels per line and per page for `deltaMode` 1 and 2 (the browsers' own rough values). */
const LINE_PX = 16;

/**
 * Turns a mostly vertical wheel over a horizontal strip into sideways scrolling. Returns true
 * when it scrolled (the caller then prevents the default). A mostly horizontal gesture
 * (a trackpad, Shift+wheel), zoom (Ctrl/Cmd), a strip that does not overflow and a strip already
 * at the end in that direction are left alone, so the page is never stuck behind it.
 */
export function wheelScrollX(el: HTMLElement, event: WheelEvent): boolean {
  if (event.ctrlKey || event.metaKey) return false;
  if (Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return false;
  const max = el.scrollWidth - el.clientWidth;
  if (max <= 0) return false;
  const unit = event.deltaMode === 1 ? LINE_PX : event.deltaMode === 2 ? el.clientWidth : 1;
  const delta = event.deltaY * unit;
  const next = Math.min(max, Math.max(0, el.scrollLeft + delta));
  if (next === el.scrollLeft) return false;
  el.scrollLeft = next;
  return true;
}

/**
 * The one wheel behaviour of every horizontal tab strip (editor tabs, agent chat tabs): a plain
 * vertical wheel scrolls the strip sideways, as in VS Code or Firefox. The listener is
 * non-passive on purpose (React's `onWheel` is passive and cannot `preventDefault`).
 */
export function useWheelScrollX(ref: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const onWheel = (event: WheelEvent) => {
      if (wheelScrollX(el, event)) event.preventDefault();
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [ref]);
}
