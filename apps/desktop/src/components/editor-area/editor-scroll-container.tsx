import type { ReactNode, Ref } from "react";

// The bottom edge fades over this many pixels; the top never fades, so the first lines of a
// note (its title and properties) are always fully readable.
const FADE_DISTANCE = 24;
// Under the note's status bar (`DocumentFooter`, `h-11`) the text is hidden, and it fades out
// over FOOTER_FADE above it, so the bar always reads on a clear background.
const FOOTER_HEIGHT = 44;
const FOOTER_FADE = 56;
const SCROLLBAR_GUTTER = "18px";
const verticalMask = (clear: number, fade: number) =>
  `linear-gradient(to bottom, black calc(100% - ${clear + fade}px), transparent calc(100% - ${clear}px))`;
const FADE_MASK_GUTTER = `linear-gradient(to right, black ${SCROLLBAR_GUTTER}, transparent ${SCROLLBAR_GUTTER}, transparent calc(100% - ${SCROLLBAR_GUTTER}), black calc(100% - ${SCROLLBAR_GUTTER}))`;
const FADE_MASK = `${verticalMask(0, FADE_DISTANCE)}, ${FADE_MASK_GUTTER}`;
const FOOTER_MASK = `${verticalMask(FOOTER_HEIGHT, FOOTER_FADE)}, ${FADE_MASK_GUTTER}`;

// Vertical inset that keeps content (the active search match, a heading jumped to) off the top
// edge; the bottom one also clears the bottom fade and, in a note, the status bar.
export const EDITOR_SAFE_SCROLL_MARGIN = FADE_DISTANCE + 20;
export const EDITOR_SAFE_SCROLL_MARGIN_BOTTOM = FOOTER_HEIGHT + FOOTER_FADE + 20;
export const EDITOR_SCROLLBAR_GUTTER = SCROLLBAR_GUTTER;

interface EditorScrollContainerProps {
  ref?: Ref<HTMLDivElement>;
  children: ReactNode;
  /** The note's status bar sits over the bottom edge: fade the text out before it. */
  footer?: boolean;
}

// The fade mask sits on a wrapper around the scroller, never on the scroller itself: a mask on
// the scrolling layer made WebKit re-composite it on every scroll step (measured in WKWebView,
// docs/editor.md "Keep the scroll path empty"). The wrapper is the same box, so the look is the same.
export function EditorScrollContainer({ ref, children, footer }: EditorScrollContainerProps) {
  const mask = footer ? FOOTER_MASK : FADE_MASK;
  return (
    <div
      className="relative h-full"
      style={{
        maskImage: mask,
        WebkitMaskImage: mask,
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
