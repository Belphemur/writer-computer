import { useEffect, type RefObject } from "react";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";
import { scrollIntoScroller } from "@/lib/scroll-into";

export type Suggestion = {
  id: string;
  label: string;
  /** Muted, right after the label: what a command takes (`[focus]`). */
  argumentHint?: string;
  detail?: string;
  /** Tooltip for the row (the complete path of a note). */
  title?: string;
  icon?: string;
  /** Muted tag at the right (a skill's source). */
  tag?: string;
  /** Status after the tag, e.g. `loaded`; shown with a check mark and read out as text. */
  status?: string;
};

/** Listbox popover for `@` mentions and `/` commands, portalled out of the page's scroller
 *  (`AnchoredPopover`: above the composer when there is room, else below, never over it). The
 *  editor keeps focus and drives `activeIndex` (combobox pattern), so typing never leaves the
 *  composer. */
export function SuggestionMenu({
  id,
  label,
  items,
  activeIndex,
  onPick,
  emptyText = "No matches",
  hint,
  anchorRef,
  onDismiss,
  anchorX,
  watch,
}: {
  id: string;
  label: string;
  items: readonly Suggestion[];
  activeIndex: number;
  onPick: (item: Suggestion) => void;
  /** Shown when `items` is empty. */
  emptyText?: string;
  /** A subtle line under the rows (not an option). */
  hint?: string;
  /** The composer: the menu opens next to it and a press on it is not "outside". */
  anchorRef: RefObject<HTMLElement | null>;
  onDismiss: () => void;
  /** The caret's left edge, so the menu starts under the token; `watch` re-reads it. */
  anchorX?: () => number | null;
  watch?: unknown;
}) {
  // The arrows move `activeIndex` while focus stays in the editor: keep that row in the menu's view.
  useEffect(() => {
    const row = document.getElementById(`${id}-${activeIndex}`);
    if (row) scrollIntoScroller(row, { block: "nearest" });
  }, [id, activeIndex, items]);
  return (
    <AnchoredPopover
      id={id}
      anchorRef={anchorRef}
      width={520}
      maxHeight={224}
      side="auto"
      role="listbox"
      label={label}
      onDismiss={onDismiss}
      keepFocus
      anchorX={anchorX}
      watch={watch}
    >
      {items.length === 0 ? (
        <p className="px-2 py-1.5 text-[12.5px] text-text-muted">{emptyText}</p>
      ) : (
        items.map((item, i) => (
          <div
            key={item.id}
            id={`${id}-${i}`}
            role="option"
            title={item.title}
            aria-selected={i === activeIndex}
            // the popover's `keepFocus` stops the press from blurring the editor
            onMouseDown={() => onPick(item)}
            className="flex cursor-pointer items-baseline gap-2 rounded-md px-2 py-1.5 text-[12.5px] aria-selected:bg-[var(--item-active-bg)]"
          >
            <span className="shrink-0 text-text-icon-muted">{item.icon}</span>
            <span className="truncate text-text-primary">{item.label}</span>
            {item.argumentHint && (
              <span className="shrink-0 text-text-muted">{item.argumentHint}</span>
            )}
            {item.detail && (
              <span className="min-w-0 flex-1 truncate text-text-muted">{item.detail}</span>
            )}
            {(item.tag || item.status) && (
              <span
                className="ml-auto shrink-0 text-[11px] text-text-muted"
                data-agent-suggestion-tag
              >
                {item.tag}
                {item.status && (
                  <>
                    {item.tag ? " · " : ""}
                    {item.status === "loaded" ? <span aria-hidden="true">✓ </span> : null}
                    {item.status}
                  </>
                )}
              </span>
            )}
          </div>
        ))
      )}
      {hint && <p className="px-2 pt-1 text-[11px] text-text-muted">{hint}</p>}
    </AnchoredPopover>
  );
}
