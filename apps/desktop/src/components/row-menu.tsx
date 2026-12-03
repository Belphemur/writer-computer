import { useId, useRef, type RefObject } from "react";
import { useMenuKeyboard } from "@/hooks/use-menu-keyboard";
import { HugeiconsIcon, type IconSvgElement } from "@hugeicons/react";
import { Spinner } from "@/components/spinner";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";

export type RowMenuItem = {
  id: string;
  label: string;
  /** Drawn before the label; a menu of plain choices (a split button's) has none. */
  icon?: IconSvgElement;
  onSelect: () => void;
  disabled?: boolean;
  /** The action is running (a spinner takes the icon's place); pair it with `disabled`. */
  busy?: boolean;
  /** Tooltip; explains a disabled entry. */
  hint?: string;
  /** Destructive entry (archive, delete): drawn in the danger colour. */
  destructive?: boolean;
  /** One quiet line under the entry (what choosing it also means). */
  note?: string;
};

/** The shared actions menu of a "..." button or a right click (chat rows, project rows, the models
 *  table): arrow keys move, Enter picks, Esc and a click outside close it (the shared popover
 *  dismiss hook), and it is placed inside the window (`AnchoredPopover`). Focus goes to the first
 *  enabled entry on open and back to the anchor on close (unless the user moved it elsewhere). */
export function RowMenu({
  items,
  anchorRef,
  label,
  header,
  width = 176,
  returnFocusTo,
  onClose,
}: {
  items: RowMenuItem[];
  anchorRef: RefObject<HTMLElement | null>;
  label: string;
  /** A muted line above the entries (what they act on). */
  header?: string;
  /** The popover's width in px. */
  width?: number;
  /** Where focus goes back on close when the anchor is not focusable itself (a button group). */
  returnFocusTo?: RefObject<HTMLElement | null>;
  onClose: () => void;
}) {
  const bodyRef = useRef<HTMLDivElement>(null);
  const noteId = useId();

  const onKeyDown = useMenuKeyboard(bodyRef, {
    onClose,
    returnFocusTo: returnFocusTo ?? anchorRef,
  });

  return (
    <AnchoredPopover
      anchorRef={anchorRef}
      width={width}
      role="menu"
      label={label}
      onDismiss={onClose}
      onKeyDown={onKeyDown}
    >
      <div ref={bodyRef}>
        {header && (
          <div
            aria-hidden="true"
            className="px-2 pb-1 pt-1.5 text-[11.5px] text-[var(--text-muted)]"
          >
            {header}
          </div>
        )}
        {items.map((item, index) => (
          <div key={item.id}>
            <button
              type="button"
              role="menuitem"
              disabled={item.disabled}
              title={item.hint}
              // the position, not the item id: an id may hold spaces, which split an IDREF list
              aria-describedby={item.note ? `${noteId}-${index}` : undefined}
              onClick={() => {
                onClose();
                item.onSelect();
              }}
              className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12.5px] ${
                item.destructive ? "text-[var(--danger)]" : "text-[var(--text-secondary)]"
              } hover:bg-[var(--item-hover-bg)] focus:bg-[var(--item-hover-bg)] focus:outline-none disabled:opacity-50 disabled:hover:bg-transparent`}
            >
              {item.busy ? (
                <Spinner size={14} />
              ) : (
                item.icon && (
                  <HugeiconsIcon
                    icon={item.icon}
                    size={14}
                    strokeWidth={1.8}
                    className="shrink-0"
                  />
                )
              )}
              {item.label}
            </button>
            {item.note && (
              <p
                id={`${noteId}-${index}`}
                className="px-2 pb-1 text-[11.5px] text-text-muted"
                data-row-menu-note
              >
                {item.note}
              </p>
            )}
          </div>
        ))}
      </div>
    </AnchoredPopover>
  );
}
