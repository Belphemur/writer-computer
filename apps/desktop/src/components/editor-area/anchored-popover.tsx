import { useRef, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";
import { usePopoverDismiss } from "@/hooks/use-popover-dismiss";
import { usePopoverPlacement } from "@/hooks/use-popover-placement";

interface AnchoredPopoverProps {
  anchorRef: RefObject<HTMLElement | null>;
  /** Preferred width (px); shrinks to fit the window. */
  width: number;
  onDismiss: () => void;
  role: string;
  label: string;
  children: ReactNode;
  onKeyDown?: (e: React.KeyboardEvent<HTMLDivElement>) => void;
  /** Tallest the popover grows (px). */
  maxHeight?: number;
  /** No border, padding or background: the content draws its own card (a picker). */
  bare?: boolean;
  /** A popover opened from this one: a press inside it does not dismiss this one. */
  alsoInside?: RefObject<HTMLElement | null>;
  /** Which side of the anchor it opens on: `bottom` (default) or `top`, for anchors at the
   *  bottom of the window (footer items) so the popover grows upward and never covers it.
   *  `auto` opens upward when the room above holds `maxHeight`, else on the roomier side
   *  (`computePlacement`). */
  side?: "top" | "bottom" | "auto";
  /** The element id (a listbox that a combobox points at with `aria-controls`). */
  id?: string;
  /** A press inside does not move focus (a combobox whose input keeps it). */
  keepFocus?: boolean;
  /** Preferred left edge in viewport coordinates (a caret); `watch` re-measures it. */
  anchorX?: () => number | null;
  watch?: unknown;
}

/** A popover under its anchor, portalled to the body with fixed positioning so the panel's
 *  scroll container cannot clip it: kept inside the window (`usePopoverPlacement`) and closed on
 *  click-outside, Esc, resize or wheel (`usePopoverDismiss`). */
export function AnchoredPopover({
  anchorRef,
  width,
  onDismiss,
  role,
  label,
  children,
  onKeyDown,
  maxHeight = 280,
  bare = false,
  alsoInside,
  side: wanted = "bottom",
  id,
  keepFocus = false,
  anchorX,
  watch,
}: AnchoredPopoverProps) {
  const ref = useRef<HTMLDivElement>(null);
  const { style, side, fixed } = usePopoverPlacement(anchorRef, true, {
    width,
    maxHeight,
    side: wanted,
    anchorX,
    watch,
  });
  usePopoverDismiss(ref, anchorRef, onDismiss, true, alsoInside);

  return createPortal(
    <div
      ref={ref}
      id={id}
      onMouseDown={keepFocus ? (e) => e.preventDefault() : undefined}
      role={role}
      aria-label={label}
      onKeyDown={onKeyDown}
      style={{
        position: "fixed",
        ...(side === "top" ? { bottom: fixed.bottom } : { top: fixed.top }),
        left: fixed.left,
        width: style.width,
        maxHeight: style.maxHeight,
      }}
      className={`z-50 overflow-y-auto ${
        bare
          ? ""
          : "rounded-lg border border-[var(--border-color)] bg-[var(--surface-primary)] p-1 shadow-lg"
      }`}
    >
      {children}
    </div>,
    document.body,
  );
}
