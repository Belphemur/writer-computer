// The two front matter properties Writer owns on every note (SPECs/note-timestamps-spec.md): the
// panel shows them read-only, in local time, through `formatStoredDate`. The names are the Rust
// `note_stamp::KEYS`, read from the one file both sides test (`shared/note-stamp.json`).
import stamp from "@shared/note-stamp.json";
import { parseFrontmatter } from "@/lib/frontmatter";
import {
  keyText,
  openMap,
  pairLines,
  removeLines,
  splice,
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

/** The line range of the top-level entry `key` of a front matter, `null` when it has none (or the
 *  front matter does not parse). */
function entryRange(frontmatter: string, key: string): [number, number] | null {
  const opened = openMap(frontmatter);
  if (!opened.ok || !opened.map) return null;
  const pair = opened.map.items.find((p) => keyText(p) === key);
  return pair ? pairLines(frontmatter, pair) : null;
}

/**
 * The live buffer's front matter after a save that Writer stamped: `live` with its entries for the
 * two keys made the entries of `written` (the text that reached the disk, `WriteResult.written`),
 * byte for byte: set or added from the written entry's own text, removed when the written text
 * has none, an empty or garbled value included, so the panel never shows what is not on disk.
 * Nothing else is touched, and the front matter is not in the editor's document, so there is no
 * undo step. An edit that would leave the block unparsable is skipped for that key. A note whose
 * front matter the web does not split off (CRLF, a BOM: `parseFrontmatter` reads LF only) has its
 * block in the document, so `written` has none here and the buffer is left as it is; the next
 * save is compared without these lines and Rust's stamp is the authority
 * (`SPECs/note-timestamps-spec.md`, rule 5). `live` itself when nothing changes.
 */
export function adoptStamp(live: string | null, written: string): string | null {
  const stamped = parseFrontmatter(written).frontmatter;
  if (stamped === null && live === null) return live;
  const source = stamped ?? "";
  let text = live ?? "";
  for (const key of STAMP_KEYS) {
    const from = entryRange(source, key);
    const held = entryRange(text, key);
    const entry = from ? source.slice(from[0], from[1]) : null;
    let next: string;
    if (entry !== null && held) {
      if (text.slice(held[0], held[1]) === entry) continue;
      next = splice(text, held[0], held[1], entry);
    } else if (entry !== null) {
      next = text === "" || text.endsWith("\n") ? `${text}${entry}` : `${text}\n${entry}`;
    } else if (held) {
      next = removeLines(text, held[0], held[1]);
    } else {
      continue;
    }
    if (openMap(next).ok) text = next;
  }
  return text === (live ?? "") ? live : text;
}
