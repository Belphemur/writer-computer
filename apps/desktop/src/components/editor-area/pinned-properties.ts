// The pinned properties of a note (ADR 2026-11-19): which rows are pinned, in which order, and the
// short text of a collapsed-header chip. Pure; the pins themselves live in the property types store.
import type { PropertyRow } from "@/lib/frontmatter-properties";
import { typeKey, type PropertyTypeInfo } from "@/lib/property-types";
import { isOwnedRow, isStampRow, STAMP_KEYS } from "@/lib/note-timestamps";
import { formatStoredDate, type DateFormatOptions } from "@/lib/stored-date";
import { wikilinkLabel } from "./property-wikilink";
import { isWikiLink } from "@/lib/wiki-links";

/** Chips the collapsed header shows before `+n`. */
export const PINNED_VISIBLE = 4;
/** Items of a list value a chip shows before `+n`. */
const LIST_ITEMS = 2;

/** `tags` keep their own collapsed display, so they have no pin. */
export function isPinnable(row: PropertyRow): boolean {
  return row.kind !== "tags" && row.kind !== "tagString";
}

function placeOf(row: PropertyRow, byKey: Record<string, PropertyTypeInfo>): number | null {
  return isPinnable(row) ? (byKey[typeKey(row.key)]?.pinned ?? null) : null;
}

export function isPinned(row: PropertyRow, byKey: Record<string, PropertyTypeInfo>): boolean {
  return placeOf(row, byKey) !== null;
}

/** The note's pinned rows in pin order. */
export function pinnedRows(
  rows: readonly PropertyRow[],
  byKey: Record<string, PropertyTypeInfo>,
): PropertyRow[] {
  return rows
    .flatMap((row) => {
      const place = placeOf(row, byKey);
      return place === null ? [] : [{ row, place }];
    })
    .sort((a, b) => a.place - b.place)
    .map((p) => p.row);
}

/** Display order of the expanded panel: Writer's own rows first (`created_at`, then `updated_at`,
 *  whatever their place in the file; only where `kept` says Writer owns them), then the pinned
 *  rows in pin order, then the others in the note's order. A pinned owned row sits with the owned
 *  rows here; its chip in the collapsed header is unaffected. Display only: the file's key order
 *  never changes. */
export function orderRows(
  rows: readonly PropertyRow[],
  byKey: Record<string, PropertyTypeInfo>,
  kept = false,
): PropertyRow[] {
  const owned = STAMP_KEYS.flatMap((key) => {
    const row = rows.find((r) => r.key === key && isOwnedRow(r, kept));
    return row ? [row] : [];
  });
  const rest = rows.filter((r) => !owned.includes(r));
  const pinned = pinnedRows(rest, byKey);
  return [...owned, ...pinned, ...rest.filter((r) => !pinned.includes(r))];
}

/** A list item as a chip shows it: a link as its title, a stored date in the display format,
 *  anything else as written (`formatStoredDate` returns what is not a date unchanged). */
function itemText(item: string, format: DateFormatOptions): string {
  return isWikiLink(item) ? wikilinkLabel(item) : formatStoredDate(item, format);
}

/** The chip's text for a row, formatted as the panel shows it (dates in the configured format,
 *  links as their title, lists joined and cut with `+n`); `null` when the value is empty or has
 *  no short form. */
export function chipText(row: PropertyRow, format: DateFormatOptions = {}): string | null {
  // Writer's own timestamps are stored as UTC instants whatever the row's kind says
  if (isStampRow(row)) return formatStoredDate(String(row.value), format);
  switch (row.kind) {
    case "list": {
      const items = row.items.filter((i) => i !== "").map((i) => itemText(i, format));
      if (items.length === 0) return null;
      const more = items.length - LIST_ITEMS;
      return items.slice(0, LIST_ITEMS).join(", ") + (more > 0 ? ` +${more}` : "");
    }
    case "date":
    case "datetime":
      return row.value === null || row.value === ""
        ? null
        : formatStoredDate(String(row.value), format);
    case "checkbox":
      return row.value === true ? "Yes" : "No";
    case "link":
      return itemText(String(row.value ?? ""), format) || null;
    case "text":
      // a stored date a date control cannot hold (`Z`, an offset) shows as the panel's row does
      return row.value === null || String(row.value).trim() === ""
        ? null
        : formatStoredDate(String(row.value), format);
    case "url":
    case "number":
      return row.value === null || String(row.value).trim() === "" ? null : String(row.value);
    default:
      return null; // empty, object, multiline, raw
  }
}
