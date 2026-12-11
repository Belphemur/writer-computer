import type { ReactNode, Ref } from "react";

// The bottom edge fades over this many pixels; the top never fades, so the first lines of a
// note (its title and properties) are always fully readable.
const FADE_DISTANCE = 24;
const SCROLLBAR_GUTTER = "18px";
const FADE_MASK_VERTICAL = `linear-gradient(to bottom, black calc(100% - ${FADE_DISTANCE}px), transparent)`;
const FADE_MASK_GUTTER = `linear-gradient(to right, black ${SCROLLBAR_GUTTER}, transparent ${SCROLLBAR_GUTTER}, transparent calc(100% - ${SCROLLBAR_GUTTER}), black calc(100% - ${SCROLLBAR_GUTTER}))`;
const FADE_MASK = `${FADE_MASK_VERTICAL}, ${FADE_MASK_GUTTER}`;

// Vertical inset that keeps content (the active search match, a heading jumped to) clear of
// the bottom fade and off the very edges.
export const EDITOR_SAFE_SCROLL_MARGIN = FADE_DISTANCE + 20;
export const EDITOR_SCROLLBAR_GUTTER = SCROLLBAR_GUTTER;

interface EditorScrollContainerProps {
  ref?: Ref<HTMLDivElement>;
  children: ReactNode;
}

// The fade mask sits on a wrapper around the scroller, never on the scroller itself: a mask on
// the scrolling layer made WebKit re-composite it on every scroll step (measured in WKWebView,
// docs/editor.md "Keep the scroll path empty"). The wrapper is the same box, so the look is the same.
export function EditorScrollContainer({ ref, children }: EditorScrollContainerProps) {
  return (
    <div
      className="relative h-full"
      style={{
        maskImage: FADE_MASK,
        WebkitMaskImage: FADE_MASK,
        maskComposite: "add",
        WebkitMaskComposite: "source-over",
      }}
    >
      <div
        ref={ref}
        className="h-full overflow-y-auto [scrollbar-gutter:stable_both-edges]"
        style={{
          borderTop: "12px solid transparent",
          borderBottom: "12px solid transparent",
          boxSizing: "border-box",
        }}
      >
        {children}
      </div>
    </div>
  );
}
