import { useRef, useState, type ReactNode } from "react";
import { ArrowDown01Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";
import { useMenuKeyboard } from "@/hooks/use-menu-keyboard";

type DataAttrs = { [data: `data-${string}`]: unknown };

export interface SplitButtonItem {
  label: string;
  onSelect: () => void;
  /** One quiet line under the item (what choosing it also means). */
  note?: string;
}

interface SplitButtonProps extends DataAttrs {
  /** The main action's label and handler: what a click does. */
  label: ReactNode;
  onClick: () => void;
  /** The other choices, in the dropdown. */
  items: readonly SplitButtonItem[];
  /** The chevron's accessible name, also the menu's. */
  menuLabel: string;
  disabled?: boolean;
  /** The look of each half; the pair joins into one control. */
  className: string;
}

/**
 * A button with a dropdown of its other choices ("Allow once" with "Allow for this chat"): the
 * main half acts, the chevron half opens a menu with the keyboard of `useMenuKeyboard` (arrows,
 * Enter, Escape back to the chevron). Content and choices are the caller's.
 */
export function SplitButton({
  label,
  onClick,
  items,
  menuLabel,
  disabled = false,
  className,
  ...data
}: SplitButtonProps) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const chevronRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const onKeyDown = useMenuKeyboard(menuRef, {
    onClose: () => setOpen(false),
    returnFocusTo: chevronRef,
    open,
  });
  return (
    <div ref={wrapRef} className="relative inline-flex" onKeyDown={onKeyDown} {...data}>
      <button
        type="button"
        disabled={disabled}
        onClick={onClick}
        className={`${className} rounded-r-none`}
      >
        {label}
      </button>
      <button
        ref={chevronRef}
        type="button"
        disabled={disabled}
        aria-label={menuLabel}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className={`${className} -ml-px rounded-l-none px-1.5`}
      >
        <HugeiconsIcon icon={ArrowDown01Icon} size={12} />
      </button>
      {open && (
        <AnchoredPopover
          anchorRef={wrapRef}
          width={240}
          side="auto"
          role="menu"
          label={menuLabel}
          onDismiss={() => setOpen(false)}
        >
          <div ref={menuRef}>
            {items.map((item) => (
              <div key={item.label}>
                <button
                  role="menuitem"
                  type="button"
                  onClick={() => {
                    setOpen(false);
                    item.onSelect();
                  }}
                  className="block w-full rounded-md px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--item-hover-bg)]"
                >
                  {item.label}
                </button>
                {item.note && (
                  <p className="px-2 pb-1 text-[11.5px] text-text-muted" data-split-button-note>
                    {item.note}
                  </p>
                )}
              </div>
            ))}
          </div>
        </AnchoredPopover>
      )}
    </div>
  );
}
