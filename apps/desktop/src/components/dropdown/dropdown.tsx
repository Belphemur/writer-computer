import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import { HugeiconsIcon } from "@hugeicons/react";
import { ArrowDown01Icon, Tick02Icon } from "@hugeicons/core-free-icons";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";
import { scrollIntoScroller } from "@/lib/scroll-into";
import { filterOptions, sectionsOf, type DropdownOption } from "./filter";

export type { DropdownOption } from "./filter";

/** Free entry: the search text itself becomes a choice (a model name that is not in the list). */
export interface DropdownFreeEntry {
  /** Is this text usable? An unusable one shows the row disabled, with `invalidHint`. */
  validate: (text: string) => boolean;
  /** Offer the row after the list even when something matches; by default only when nothing does. */
  always?: boolean;
  /** One line shown while the typed text is not valid. */
  invalidHint?: string;
}

export interface DropdownProps {
  /** The current value. One that no option has shows as itself, so a row never lies. */
  value: string;
  options: readonly DropdownOption[];
  /** Leading special rows ("Chat's own"): always shown at the top, outside the filter. */
  pinned?: readonly DropdownOption[];
  onChange: (value: string) => void;
  /** The trigger's accessible name (the visible label of its row). */
  ariaLabel: string;
  freeEntry?: DropdownFreeEntry;
  disabled?: boolean;
  /** Trigger text when `value` matches no row and is empty. */
  placeholder?: string;
  /** The trigger's look, replacing the settings look; layout and the chevron stay. */
  className?: string;
}

/** The settings-row look of the trigger, the same as the text inputs next to it. */
export const DROPDOWN_SETTINGS_CLASS =
  "h-9 min-w-[160px] max-w-[280px] rounded-lg border border-transparent bg-[var(--surface-input)] px-3 text-[13px] text-[var(--text-secondary)] font-[inherit] outline-none focus:border-[var(--focus-border)] focus-visible:outline-none disabled:opacity-50";

const NO_ROWS: readonly DropdownOption[] = [];
const MIN_POPOVER_WIDTH = 240;
const POPOVER_MAX_HEIGHT = 340;

type Row =
  | { kind: "option"; option: DropdownOption }
  | { kind: "free"; text: string; valid: boolean };

const sameText = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/**
 * The one dropdown picker of the app (`docs/design.md`, Overlays): a trigger that shows the current
 * label and a popover with a search field, focused on open, over the option list. Typing filters
 * with the shared fuzzy ranking, arrows, Home and End move, Enter picks, Escape closes and returns
 * to the trigger, Tab closes, a click outside closes. The current value is checked and scrolled into
 * view. Never a native select element (`tests/dropdown-inventory.test.ts`).
 */
export function Dropdown({
  value,
  options,
  pinned = NO_ROWS,
  onChange,
  ariaLabel,
  freeEntry,
  disabled = false,
  placeholder = "",
  className = DROPDOWN_SETTINGS_CLASS,
}: DropdownProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [width, setWidth] = useState(MIN_POPOVER_WIDTH);
  const trigger = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  // what the next layout pass does with the active row: centre it (just opened), keep it in view
  // (the keyboard moved it), or nothing (the pointer did: the row is already under it)
  const follow = useRef<"center" | "nearest" | null>(null);
  const uid = useId();
  const listId = `${uid}-list`;
  const popupId = `${uid}-popup`;
  const triggerId = `${uid}-trigger`;

  const selected = [...pinned, ...options].find((o) => o.value === value);
  const triggerText = selected?.label ?? (value || placeholder);

  const shown = useMemo(() => filterOptions(options, query), [options, query]);
  const sections = useMemo(() => sectionsOf(shown), [shown]);
  const freeRow = useMemo((): Row | null => {
    const text = query.trim();
    if (!freeEntry || !text) return null;
    if (!freeEntry.always && shown.length > 0) return null;
    if ([...pinned, ...options].some((o) => sameText(o.value, text) || sameText(o.label, text))) {
      return null;
    }
    return { kind: "free", text, valid: freeEntry.validate(text) };
  }, [freeEntry, query, shown, pinned, options]);

  // The rows in the order they are drawn, the ones arrows can reach: pinned, the list by section,
  // then the free-entry row.
  const rows = useMemo(() => {
    const out: Row[] = [];
    for (const option of pinned) out.push({ kind: "option", option });
    for (const s of sections) for (const option of s.options) out.push({ kind: "option", option });
    if (freeRow) out.push(freeRow);
    return out;
  }, [pinned, sections, freeRow]);
  const reachable = useMemo(
    () =>
      rows
        .map((row, index) => ({ row, index }))
        .filter(({ row }) => (row.kind === "free" ? row.valid : !row.option.disabled))
        .map(({ index }) => index),
    [rows],
  );
  const activeRow = rows[active];
  const rowId = (index: number) => `${uid}-row-${index}`;

  const openList = () => {
    const index = rows.findIndex((r) => r.kind === "option" && r.option.value === value);
    // closed, the query is blank: `rows` is the whole list
    setActive(reachable.includes(index) ? index : (reachable[0] ?? 0));
    setWidth(Math.max(trigger.current?.offsetWidth ?? 0, MIN_POPOVER_WIDTH));
    follow.current = "center";
    setOpen(true);
  };
  const close = (refocus: boolean) => {
    setOpen(false);
    setQuery("");
    if (refocus) trigger.current?.focus();
  };
  const pick = (row: Row | undefined) => {
    if (!row) return;
    const next = row.kind === "free" ? row.text : row.option.value;
    if (row.kind === "free" ? !row.valid : row.option.disabled) return;
    close(true);
    if (next !== value) onChange(next);
  };

  useEffect(() => {
    if (open) input.current?.focus();
  }, [open]);

  // the active row stays inside the list: centred when it opens (the current value is visible),
  // the nearest edge after; a first row of a group scrolls its sticky header into view with it
  useLayoutEffect(() => {
    const block = follow.current;
    follow.current = null;
    if (!open || !block) return;
    const el = list.current?.querySelector<HTMLElement>(`[id="${rowId(active)}"]`);
    if (!el) return;
    const header = el.previousElementSibling;
    const target =
      header instanceof HTMLElement && header.dataset.dropdownHeader !== undefined ? header : el;
    scrollIntoScroller(target, { scroller: list.current, block });
    // `rowId` only reads `uid`
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, active, rows]);

  const hover = (at: number) => {
    follow.current = null; // the row is under the pointer already: no scrolling
    setActive(at);
  };
  const move = (to: number) => {
    if (reachable.length === 0) return;
    follow.current = "nearest";
    setActive(reachable[(to + reachable.length) % reachable.length]!);
  };
  const step = (delta: number) => {
    const at = reachable.indexOf(active);
    move(at < 0 ? (delta > 0 ? 0 : -1) : at + delta);
  };

  const onInputKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing) return;
    switch (e.key) {
      case "ArrowDown":
        step(1);
        break;
      case "ArrowUp":
        step(-1);
        break;
      case "Home":
        move(0);
        break;
      case "End":
        move(reachable.length - 1);
        break;
      case "Enter":
        pick(activeRow);
        break;
      case "Escape":
        close(true);
        break;
      case "Tab":
        // focus goes back to the trigger first, so the default Tab moves on from there; a focus
        // trap that already moved it (a modal wrapping from its last control) is left alone
        close(!e.defaultPrevented);
        return;
      default:
        return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  // after the query changes the first reachable row is the active one
  useEffect(() => {
    if (!open) return;
    follow.current = "nearest";
    // a typed query highlights the first real match, else a valid free entry; a pinned row only
    // when neither exists (so Enter after typing never picks "Chat's own")
    const real = query.trim() ? reachable.find((i) => i >= pinned.length) : undefined;
    setActive(real ?? reachable[0] ?? 0);
    // only when the typed text changes, never when the list is re-read
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query]);

  let index = pinned.length;
  const optionRow = (option: DropdownOption, at: number) => {
    const isActive = at === active;
    const isSelected = option.value === value;
    return (
      <div
        key={option.value}
        id={option.disabled ? undefined : rowId(at)}
        role="option"
        aria-selected={isSelected}
        aria-disabled={option.disabled || undefined}
        data-dropdown-option={option.value}
        data-active={isActive ? "" : undefined}
        onMouseDown={(e) => e.preventDefault()}
        onMouseMove={() => !option.disabled && hover(at)}
        onClick={() => pick({ kind: "option", option })}
        className={`flex min-w-0 items-center gap-2 rounded px-2 py-1 text-[13px] leading-[1.4] ${
          option.disabled
            ? "cursor-default text-[var(--text-muted)] opacity-60"
            : "cursor-pointer text-[var(--text-primary)]"
        } ${isActive ? "bg-[var(--item-hover-bg)]" : ""}`}
      >
        <span className="min-w-0 truncate">{option.label}</span>
        {option.detail && (
          <span className="min-w-0 shrink-[2] truncate text-[12px] text-[var(--text-muted)]">
            {option.detail}
          </span>
        )}
        {option.badge && (
          <span className="shrink-0 rounded bg-[var(--surface-subtle)] px-1 text-[11px] text-[var(--text-muted)]">
            {option.badge}
          </span>
        )}
        <span className="ml-auto flex w-3.5 shrink-0 justify-end">
          {isSelected && (
            <HugeiconsIcon icon={Tick02Icon} size={14} color="currentColor" strokeWidth={2} />
          )}
        </span>
      </div>
    );
  };

  return (
    <>
      <button
        ref={trigger}
        type="button"
        id={triggerId}
        aria-label={triggerText ? `${ariaLabel}: ${triggerText}` : ariaLabel}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? popupId : undefined}
        disabled={disabled}
        data-dropdown-trigger={ariaLabel}
        onKeyDown={(e) => {
          if (open || disabled) return;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            openList();
          }
        }}
        onClick={() => (open ? close(false) : openList())}
        className={`flex items-center justify-between gap-2 text-left ${className}`}
      >
        <span className={`min-w-0 truncate ${triggerText ? "" : "text-[var(--text-muted)]"}`}>
          {triggerText}
        </span>
        <HugeiconsIcon
          icon={ArrowDown01Icon}
          size={12}
          color="currentColor"
          strokeWidth={2}
          className="shrink-0 text-[var(--text-icon-muted)]"
        />
      </button>
      {open && (
        <AnchoredPopover
          anchorRef={trigger}
          width={width}
          maxHeight={POPOVER_MAX_HEIGHT}
          bare
          role="group"
          label={ariaLabel}
          onDismiss={() => close(false)}
        >
          <div
            id={popupId}
            data-dropdown-popup=""
            data-dropdown-owner={triggerId}
            // keeps focus in the search field when a press lands on the card or a row
            onMouseDown={(e) => {
              if (e.target !== input.current) e.preventDefault();
            }}
            className="flex max-h-[inherit] flex-col rounded-lg border border-[var(--border-color)] bg-[var(--surface-primary)] shadow-lg"
          >
            <input
              ref={input}
              type="text"
              role="combobox"
              aria-label={`Search ${ariaLabel}`}
              aria-autocomplete="list"
              aria-expanded="true"
              aria-controls={listId}
              aria-activedescendant={reachable.includes(active) ? rowId(active) : undefined}
              placeholder={freeEntry ? "Search or type a name" : "Search"}
              autoComplete="off"
              spellCheck={false}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={onInputKey}
              className="mx-1 mt-1 shrink-0 rounded bg-[var(--surface-subtle)] px-2 py-1 text-[13px] leading-[1.4] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)] focus-visible:ring-1 focus-visible:ring-[var(--focus-border)]"
            />
            <div
              ref={list}
              id={listId}
              role="listbox"
              aria-label={ariaLabel}
              className="min-h-0 flex-1 overflow-y-auto p-1"
            >
              {pinned.length > 0 && (
                <div
                  data-dropdown-pinned=""
                  className={
                    shown.length > 0 || freeRow
                      ? "mb-1 border-b border-[var(--line-subtler)] pb-1"
                      : ""
                  }
                >
                  {pinned.map((option, at) => optionRow(option, at))}
                </div>
              )}
              {sections.map((s) => {
                const rendered = s.options.map((option) => optionRow(option, index++));
                if (s.group === undefined) return rendered;
                return (
                  <div key={s.group} role="group" aria-label={s.group}>
                    <div
                      aria-hidden="true"
                      data-dropdown-header=""
                      className="sticky top-0 z-10 bg-[var(--surface-primary)] px-2 pb-0.5 pt-1.5 text-[11px] font-medium text-[var(--text-muted)]"
                    >
                      {s.group}
                    </div>
                    {rendered}
                  </div>
                );
              })}
              {freeRow?.kind === "free" && (
                <div
                  id={freeRow.valid ? rowId(rows.length - 1) : undefined}
                  role="option"
                  aria-selected={false}
                  aria-disabled={!freeRow.valid || undefined}
                  data-dropdown-free=""
                  data-active={active === rows.length - 1 ? "" : undefined}
                  onMouseDown={(e) => e.preventDefault()}
                  onMouseMove={() => freeRow.valid && hover(rows.length - 1)}
                  onClick={() => pick(freeRow)}
                  className={`mt-0.5 min-w-0 truncate rounded px-2 py-1 text-[13px] leading-[1.4] ${
                    freeRow.valid
                      ? "cursor-pointer text-[var(--text-primary)]"
                      : "cursor-default text-[var(--text-muted)]"
                  } ${active === rows.length - 1 && freeRow.valid ? "bg-[var(--item-hover-bg)]" : ""}`}
                >
                  Use &quot;{freeRow.text}&quot;
                </div>
              )}
            </div>
            {freeRow?.kind === "free" && !freeRow.valid && freeEntry?.invalidHint && (
              <div role="alert" className="px-2 pb-1 text-[12px] text-[var(--danger)]">
                {freeEntry.invalidHint}
              </div>
            )}
            {shown.length === 0 && !freeRow && (
              <div className="px-2 py-1.5 text-[12px] text-[var(--text-muted)]">No matches</div>
            )}
          </div>
        </AnchoredPopover>
      )}
    </>
  );
}
