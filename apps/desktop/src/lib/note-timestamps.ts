// The two front matter properties Writer owns on every note (SPECs/note-timestamps-spec.md): the
// panel shows them read-only, in local time, through `formatStoredDate`. The names are the Rust
// `note_stamp::KEYS`, read from the one file both sides test (`shared/note-stamp.json`).
import stamp from "@shared/note-stamp.json";
import type { PropertyRow } from "@/lib/frontmatter-properties";
import { parseStoredDate } from "@/lib/stored-date";

export const STAMP_KEYS: readonly string[] = stamp.keys;

/** Is `key` one of the two keys? Exactly: `Updated_At` is an ordinary property. */
export function isStampKey(key: string): boolean {
  return STAMP_KEYS.includes(key);
}

/** A top-level row holding one of the two keys with a value that is a stored date: shown as a
 *  read-only date. An empty or garbled value is an ordinary row, editable and removable. */
export function isStampRow(row: PropertyRow): boolean {
  return (
    isStampKey(row.key) && typeof row.value === "string" && parseStoredDate(row.value) !== null
  );
}
