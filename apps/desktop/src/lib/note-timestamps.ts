// The two front matter properties Writer owns on every note (SPECs/note-timestamps-spec.md): the
// panel shows them read-only, in local time, through `formatStoredDate`. The names are the Rust
// `note_stamp::KEYS`, read from the one file both sides test (`shared/note-stamp.json`).
import stamp from "@shared/note-stamp.json";
import { parseFrontmatter } from "@/lib/frontmatter";
import {
  addProperty,
  parseProperties,
  setScalar,
  type PropertyRow,
} from "@/lib/frontmatter-properties";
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

/** The value of each of the two keys a front matter holds as text, by key. */
function stampValues(frontmatter: string): Map<string, string> {
  const parsed = parseProperties(frontmatter);
  const values = new Map<string, string>();
  if (!parsed.ok) return values;
  for (const row of parsed.rows) {
    if (isStampKey(row.key) && typeof row.value === "string") values.set(row.key, row.value);
  }
  return values;
}

/**
 * The live buffer's front matter after a save that Writer stamped: `live` with the two values of
 * `written` (the text that reached the disk, `WriteResult.written`) taken in, nothing else
 * touched. Edited in place by the verified patcher, one line per key, so the buffer holds what the
 * disk holds without a change to the note's body (and so without an undo step: the front matter is
 * not in the editor's document). A key the patcher cannot write keeps the buffer's own text; the
 * next save is compared without these lines and Rust's stamp is the authority
 * (`SPECs/note-timestamps-spec.md`, rule 5). `live` itself when nothing changes.
 */
export function adoptStamp(live: string | null, written: string): string | null {
  const stamped = parseFrontmatter(written).frontmatter;
  if (stamped === null) return live;
  let text = live ?? "";
  let changed = false;
  const held = live === null ? new Map<string, string>() : stampValues(live);
  for (const [key, value] of stampValues(stamped)) {
    if (held.get(key) === value) continue;
    const edit = held.has(key) ? setScalar(text, key, value, true) : addProperty(text, key, value);
    if (!edit.ok) continue;
    text = edit.text;
    changed = true;
  }
  return changed ? text : live;
}
