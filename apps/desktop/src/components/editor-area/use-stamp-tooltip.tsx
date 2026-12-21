import { useRef, type RefObject } from "react";
import { useHoverTooltip } from "@/components/hover-tooltip";
import { useDateFormat } from "@/hooks/use-date-format";
import { formatStoredDateFull } from "@/lib/stored-date";

/**
 * The tooltip of one of Writer's own timestamps: the full local time with seconds in the display
 * format setting, the stored text under it (`name · stored` when `name` says which property it
 * is). Spread `triggerProps` on the element holding the short text and render `tooltip` next to
 * it; `full` is the same full value, for a screen reader. `stored` null (a chip that is no
 * timestamp) gives no props and no tooltip.
 */
export function useStampTooltip(
  stored: string | null,
  { name, anchorRef }: { name?: string; anchorRef?: RefObject<HTMLElement | null> } = {},
) {
  const format = useDateFormat();
  const unmeasured = useRef<HTMLElement>(null); // `always`: the label is never measured
  const full = stored === null ? "" : formatStoredDateFull(stored, format);
  const { triggerProps, tooltip } = useHoverTooltip({
    labelRef: unmeasured,
    content: { title: full, detail: name ? `${name} · ${stored}` : (stored ?? undefined) },
    always: true,
    anchorRef,
  });
  return stored === null
    ? { full, triggerProps: null, tooltip: null }
    : { full, triggerProps, tooltip };
}
