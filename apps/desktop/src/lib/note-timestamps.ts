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

/** The vault switch (`.writer/config`): are the two keys kept in this vault? Rust's
 *  `note_stamp::SETTING_KEY`, from the same file. */
export const NOTE_TIMESTAMPS_SETTING = stamp.setting;

const hasSuffix = (text: string, suffix: string) => text.toLowerCase().endsWith(suffix);

/** Does the note at `rel` (vault-relative, forward slashes) carry the two keys? Rust's
 *  `note_stamp::eligible`, pinned by the vectors in `shared/note-stamp.json` both sides read: a
 *  `.md` file that is not `.excalidraw.md`, outside every tool folder at any depth, but the vault's
 *  memory notes and its own chats. */
export function isEligibleNote(rel: string): boolean {
  if (!hasSuffix(rel, ".md") || hasSuffix(rel, ".excalidraw.md")) return false;
  const parts = rel.split("/");
  const name = parts[parts.length - 1] ?? "";
  if (name.length <= ".md".length) return false;
  const inToolFolder = parts.slice(0, -1).some((p) => stamp.toolFolders.includes(p));
  if (!inToolFolder) return true;
  const dir = parts.slice(0, -1).join("/");
  return rel.startsWith(`${stamp.memoryDir}/`) || dir === stamp.chatsDir;
}

/** Is `key` one of the two keys? Exactly: `Updated_At` is an ordinary property. */
export function isStampKey(key: string): boolean {
  return STAMP_KEYS.includes(key);
}

/** A top-level row holding one of the two keys with a value that is a stored date: shown in
 *  local time (an instant, whatever its kind says). An empty or garbled value is an ordinary row. */
export function isStampRow(row: PropertyRow): boolean {
  return (
    isStampKey(row.key) && typeof row.value === "string" && parseStoredDate(row.value) !== null
  );
}

/** A row Writer owns: a stamp row in a vault that keeps the two keys (`kept`, the switch), shown
 *  read-only with no type, rename or remove. Where nothing keeps them (the switch is off) Rust
 *  refuses nothing, so the row is an ordinary one that can be edited. */
export function isOwnedRow(row: PropertyRow, kept: boolean): boolean {
  return kept && isStampRow(row);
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

/** How a text ends its lines and whether it starts with a BOM: Writer's stamp keeps both. */
function lineStyle(raw: string): string {
  return `${raw.startsWith("\uFEFF") ? "bom" : ""}${raw.includes("\r\n") ? "crlf" : "lf"}`;
}

/** A text as the comparison reads it: no BOM, LF line ends. Only for comparing, never written. */
function comparable(raw: string): string {
  return raw.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
}

/** A raw note with its two keys' entries taken out, as Rust's `stamp_hash` reads it (an empty
 *  front matter counts as none). Its input is [`comparable`] text. */
function withoutStamps(raw: string): { frontmatter: string; body: string } {
  const parsed = parseFrontmatter(raw);
  let frontmatter = parsed.frontmatter ?? "";
  for (const key of STAMP_KEYS) {
    const range = entryRange(frontmatter, key);
    if (range) frontmatter = removeLines(frontmatter, range[0], range[1]);
  }
  return { frontmatter: frontmatter.trim() === "" ? "" : frontmatter, body: parsed.body };
}

/**
 * Did `after` differ from `before` in the two keys' entries only? What Writer's stamper does to a
 * note another program edited (`SPECs/note-timestamps-spec.md`, rule 6): the editor takes the two
 * values in place (`markSaved` with `stamped`) instead of reloading the note, so unsaved typing is
 * never dropped for a stamp. `false` for equal texts.
 */
export function isStampOnlyChange(before: string, after: string): boolean {
  if (before === after) return false;
  // another program that only converted the line ends or the BOM changed the file: not a stamp
  if (lineStyle(before) !== lineStyle(after)) return false;
  const a = withoutStamps(comparable(before));
  const b = withoutStamps(comparable(after));
  return a.frontmatter === b.frontmatter && a.body === b.body;
}
