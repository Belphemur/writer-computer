import { useEffect, useRef, useState } from "react";
import type { EditorView } from "@codemirror/view";
import type { DocumentHeading } from "@/hooks/use-document-headings";
import { EDITOR_SAFE_SCROLL_MARGIN } from "./editor-scroll-container";

// Match the scroll-to-heading landing y so clicking a tick / row immediately
// activates the destination heading instead of keeping the previous one
// active. A small fudge protects against measurement jitter at the boundary.
const ACTIVE_OFFSET_PX = EDITOR_SAFE_SCROLL_MARGIN + 4;

export interface ActiveHeadings {
  activeIndex: number | null;
}

const EMPTY: ActiveHeadings = { activeIndex: null };

function computeActive(
  view: EditorView,
  scroller: HTMLElement,
  headings: DocumentHeading[],
): ActiveHeadings {
  if (headings.length === 0) return EMPTY;
  const docLen = view.state.doc.length;
  const scrollerRect = scroller.getBoundingClientRect();
  const threshold = scrollerRect.top + ACTIVE_OFFSET_PX;

  let activeIndex: number | null = null;
  for (let i = 0; i < headings.length; i++) {
    const h = headings[i];
    const pos = Math.min(h.pos, docLen);
    const block = view.lineBlockAt(pos);
    const screenY = view.documentTop + block.top;
    if (screenY > threshold) break;
    activeIndex = i;
  }
  // Before any heading has scrolled past the threshold we're still on the
  // first heading conceptually — fall back so the rail's first tick lights
  // up at the top of the document.
  if (activeIndex === null) activeIndex = 0;
  return { activeIndex };
}

export function useActiveHeadings(
  view: EditorView | null,
  scrollContainerRef: React.RefObject<HTMLElement | null>,
  headings: DocumentHeading[],
): ActiveHeadings {
  const [state, setState] = useState<ActiveHeadings>(EMPTY);
  const stateRef = useRef(state);
  stateRef.current = state;

  useEffect(() => {
    const scroller = scrollContainerRef.current;
    if (!view || !scroller) return;
    // The read goes through CodeMirror's measure phase (`requestMeasure`): it runs before
    // CodeMirror writes its viewport DOM in the same frame, so reading `documentTop` and the
    // scroller's rect forces no layout. One request is pending at a time.
    let queued = false;
    let live = true;
    const request = () => {
      if (queued) return;
      queued = true;
      view.requestMeasure({
        read: () => computeActive(view, scroller, headings),
        write: (next) => {
          queued = false;
          if (live && stateRef.current.activeIndex !== next.activeIndex) setState(next);
        },
      });
    };
    request();
    scroller.addEventListener("scroll", request, { passive: true });
    window.addEventListener("resize", request);
    return () => {
      live = false;
      scroller.removeEventListener("scroll", request);
      window.removeEventListener("resize", request);
    };
  }, [view, scrollContainerRef, headings]);

  // Without a live editor there is no active heading. Resolve this during
  // render instead of via an effect so the rail never paints a stale tick
  // from a previous file while the reset effect is pending.
  return view ? state : EMPTY;
}
