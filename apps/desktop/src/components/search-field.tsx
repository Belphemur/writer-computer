import { forwardRef } from "react";
import { HugeiconsIcon } from "@hugeicons/react";
import { Search01Icon } from "@hugeicons/core-free-icons";
import { INPUT } from "@/components/settings-panel/select-row";

const COMPACT =
  "h-7 w-full rounded-md border border-transparent bg-[var(--surface-input)] pr-2 pl-7 text-[12px] text-[var(--text-secondary)] font-[inherit] outline-none placeholder:text-[var(--text-muted)] focus:border-[var(--focus-border)] focus-visible:outline-none";

/**
 * The one search field (settings lists, the graph, a base tab): a magnifier in the input's left
 * padding, `label` for assistive tech, the placeholder "Search". Escape clears the text; with
 * nothing typed it blurs the field. `size="compact"` is the toolbar height. Extra props
 * (`data-*`) go to the input; `onKeyDown` runs first (Enter in the graph walks its matches).
 */
export const SearchField = forwardRef<
  HTMLInputElement,
  {
    label: string;
    value: string;
    onChange: (value: string) => void;
    size?: "default" | "compact";
    className?: string;
    onKeyDown?: (e: React.KeyboardEvent<HTMLInputElement>) => void;
    /** Called after Escape blurs the field (give the focus back to the page body). */
    onLeave?: () => void;
  } & { [attr: `data-${string}`]: string | boolean | undefined }
>(function SearchField(
  {
    label,
    value,
    onChange,
    size = "default",
    className = size === "compact" ? "block w-44 min-w-0 shrink" : "block min-w-[140px] flex-1",
    onKeyDown,
    onLeave,
    ...rest
  },
  ref,
) {
  return (
    <label className={`relative ${className}`}>
      <span
        className={`pointer-events-none absolute top-1/2 -translate-y-1/2 text-[var(--text-icon-muted)] ${size === "compact" ? "left-2" : "left-3"}`}
      >
        <HugeiconsIcon
          icon={Search01Icon}
          size={size === "compact" ? 13 : 14}
          strokeWidth={1.75}
          aria-hidden="true"
        />
      </span>
      <input
        {...rest}
        ref={ref}
        type="search"
        aria-label={label}
        placeholder="Search"
        value={value}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          onKeyDown?.(e);
          if (e.key !== "Escape" || e.defaultPrevented) return;
          e.preventDefault();
          e.stopPropagation();
          if (value) onChange("");
          else {
            e.currentTarget.blur();
            onLeave?.();
          }
        }}
        className={`${size === "compact" ? COMPACT : INPUT} ${size === "compact" ? "" : "pl-8"}`}
      />
    </label>
  );
});
