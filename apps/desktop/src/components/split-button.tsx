import { useRef, useState, type ReactNode } from "react";
import { ArrowDown01Icon } from "@hugeicons/core-free-icons";
import { HugeiconsIcon } from "@hugeicons/react";
import { RowMenu } from "@/components/row-menu";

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
 * main half acts, the chevron half opens the shared `RowMenu` (arrows, Enter, Escape back to the
 * chevron). Content and choices are the caller's.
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
  return (
    <div ref={wrapRef} className="relative inline-flex" {...data}>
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
        <RowMenu
          items={items.map((item) => ({ ...item, id: item.label }))}
          anchorRef={wrapRef}
          returnFocusTo={chevronRef}
          width={240}
          label={menuLabel}
          onClose={() => setOpen(false)}
        />
      )}
    </div>
  );
}
