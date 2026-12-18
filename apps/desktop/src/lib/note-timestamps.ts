// The two front matter properties Writer owns on every note (SPECs/note-timestamps-spec.md): the
// panel shows them read-only, in local time, through `formatStoredDate`. The names are the Rust
// `note_stamp::KEYS` (`shared/note-stamp.json`, a test in each language reads it).
import type { PropertyRow } from "@/lib/frontmatter-properties";

export const CREATED_AT = "created_at";
export const UPDATED_AT = "updated_at";
export const STAMP_KEYS: readonly string[] = [CREATED_AT, UPDATED_AT];

export function isStampKey(key: string): boolean {
  return STAMP_KEYS.includes(key);
}

/** A top-level row holding one of the two keys with a value: shown as a read-only date. */
export function isStampRow(row: PropertyRow): boolean {
  return isStampKey(row.key) && typeof row.value === "string" && row.value !== "";
}
