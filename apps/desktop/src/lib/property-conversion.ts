// Converting one note's value when its property's type changes. Pure text in, text out, through
// the same verified splices as every other panel edit (`frontmatter-properties.ts`), so comments,
// key order and CRLF stay and the caller applies the result as ONE frontmatter update (one undo
// step). A value that cannot be converted safely is never changed: the result is a refusal and the
// caller keeps the text (the row then shows its "does not fit" state).
//
// | from \ to   | text          | list (multitext/tags/aliases) | number        | checkbox          | date              | date & time        |
// | text / url  | -             | split on commas (`splitList`) | if parseable  | true/false/yes/no | common formats    | common formats     |
// | link        | -             | one item                      | refused       | refused           | refused           | refused            |
// | number      | its digits    | one item                      | -             | refused           | refused           | refused            |
// | checkbox    | true / false  | one item                      | refused       | -                 | refused           | refused            |
// | date        | -             | one item                      | refused       | refused           | -                 | `T00:00` appended  |
// | date & time | -             | one item                      | refused       | refused           | time dropped      | -                  |
// | list        | joined ", "   | -                             | refused       | refused           | refused           | refused            |
// | empty       | unchanged     | `[]`                          | unchanged     | unchanged         | unchanged         | unchanged          |
//
// Relationships (a link or a list of links; the single or list shape of the value is kept):
// | from \ to   | relationships                                                                     |
// | text / url  | one `[[x]]` stays a single link; `[[a]], [[b]]` splits into a list; plain text    |
// |             | only when it resolves by file name (`linkNames`), else "Not a link"               |
// | list        | every item must be (or resolve to) a link, else "Not a link"; stays a list        |
// | link        | unchanged (single)                                                                |
// | number, checkbox, date, date & time | refused ("Not a link")                                    |
// | empty       | unchanged                                                                         |
// URL (a web address or a list of them, `lib/url-value.ts`): the value is kept as written, text
// or list, valid or not (an invalid one shows "Not a URL" and is never rewritten); converting
// away keeps the text like any other text.
// Object (a map): a map stays a map; nothing else converts to or from it ("edit it in Source"),
// an empty value is unchanged.
//
// And from it: relationships -> text joins a list with ", " (a single link is already text);
// relationships -> list keeps the items as quoted link strings (a single link becomes one item).
import {
  setList,
  setScalar,
  type EditResult,
  type PropertyKind,
  type PropertyRow,
} from "./frontmatter-properties";
import { isUrl } from "./url-value";
import { isWikiLink } from "./wiki-links";
import { PROPERTY_TYPES, rowFitsType, type PropertyType } from "./property-types";

const MONTHS = [
  "january",
  "february",
  "march",
  "april",
  "may",
  "june",
  "july",
  "august",
  "september",
  "october",
  "november",
  "december",
];

function two(n: number): string {
  return String(n).padStart(2, "0");
}

function validDate(y: number, m: number, d: number): string | null {
  const probe = new Date(Date.UTC(y, m - 1, d));
  if (probe.getUTCFullYear() !== y || probe.getUTCMonth() !== m - 1 || probe.getUTCDate() !== d)
    return null;
  return `${String(y).padStart(4, "0")}-${two(m)}-${two(d)}`;
}

function monthNumber(word: string): number | null {
  const w = word.toLowerCase().replace(/\.$/, "");
  const i = MONTHS.findIndex((m) => m === w || (w.length >= 3 && m.startsWith(w)));
  return i < 0 ? null : i + 1;
}

/** `YYYY-MM-DD` from the unambiguous common spellings, else null. `3/4/2026` is refused (day or
 *  month first?) unless one part is above 12. */
export function parseDate(input: string): string | null {
  const s = input.trim();
  let m = /^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})(?:[T ].*)?$/.exec(s);
  if (m) return validDate(Number(m[1]), Number(m[2]), Number(m[3]));
  m = /^(\d{1,2})[-/.](\d{1,2})[-/.](\d{4})$/.exec(s);
  if (m) {
    const [a, b, y] = [Number(m[1]), Number(m[2]), Number(m[3])];
    if (a > 12 && b <= 12) return validDate(y, b, a);
    if (b > 12 && a <= 12) return validDate(y, a, b);
    return null;
  }
  m = /^([A-Za-z]+\.?)\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})$/.exec(s);
  if (m) {
    const month = monthNumber(m[1]);
    return month === null ? null : validDate(Number(m[3]), month, Number(m[2]));
  }
  m = /^(\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]+\.?),?\s+(\d{4})$/.exec(s);
  if (m) {
    const month = monthNumber(m[2]);
    return month === null ? null : validDate(Number(m[3]), month, Number(m[1]));
  }
  return null;
}

/** `YYYY-MM-DDTHH:mm` from an ISO-like date and time (seconds dropped); a date alone gets midnight. */
export function parseDatetime(input: string): string | null {
  const s = input.trim();
  const m = /^(.*?)[T ](\d{1,2}):(\d{2})(?::\d{2}(?:\.\d+)?)?\s*(?:Z|[+-]\d{2}:?\d{2})?$/.exec(s);
  if (!m) {
    const date = parseDate(s);
    return date === null ? null : `${date}T00:00`;
  }
  const date = parseDate(m[1]);
  const [h, min] = [Number(m[2]), Number(m[3])];
  if (date === null || h > 23 || min > 59) return null;
  return `${date}T${two(h)}:${two(min)}`;
}

const NUMBER_RE = /^[-+]?(?:\d+\.?\d*|\.\d+)$/;

function parseBoolean(input: string): boolean | null {
  const s = input.trim().toLowerCase();
  if (s === "true" || s === "yes") return true;
  if (s === "false" || s === "no") return false;
  return null;
}

/** The whitespace a list item is trimmed of: ASCII only (space, tab, LF, CR, VT, FF), the same set
 *  as the Rust twin (`String.prototype.trim` strips more, Rust's `trim` other ones). */
const ITEM_SPACE = " \t\n\r\v\f";

function trimItemStart(s: string): string {
  let a = 0;
  while (a < s.length && ITEM_SPACE.includes(s[a])) a++;
  return s.slice(a);
}

function trimItem(s: string): string {
  const t = trimItemStart(s);
  let b = t.length;
  while (b > 0 && ITEM_SPACE.includes(t[b - 1])) b--;
  return t.slice(0, b);
}

/**
 * One line of comma-separated items, trimmed, empty ones dropped (a quoted empty item, `""`, is
 * kept), an item wholly in quotes unquoted. A whole line that is one URL (`isUrl`) is one item,
 * its commas kept. A comma inside brackets (`[[Doe, John]]`, `[a](b, c)`) or inside an item that is wholly
 * quoted (`"Doe, John"`) does not split. A quote opens an item only where it starts the item and
 * its closing quote ends it (`'tis` is a word). When the brackets do not balance (`happy :)`), only
 * `[[` `]]` nest, so a link stays whole; only when those do not balance either is the line split
 * on every comma. The twin of `split_list_line` in `src-tauri/src/index/patch.rs`, both pinned by
 * `shared/list-text-vectors.json`.
 */
export function splitList(input: string): string[] {
  const whole = trimItem(input);
  return isUrl(whole) ? [whole] : splitItems(input);
}

/** {@link splitList} without the whole-URL rule: the comma split itself. */
function splitItems(input: string): string[] {
  const parts = splitNested(input, "brackets") ?? splitNested(input, "links") ?? input.split(",");
  return parts
    .map(trimItem)
    .filter((p) => p !== "")
    .map(unquote);
}

/** Join list items into one line that {@link splitList} and the Rust `patch::parse_list`
 *  (`property:set`) read back as the same items (the copy of a Bases list cell, a list turned
 *  into text; `shared/list-text-vectors.json` "join"). An item is written as a JSON string only
 *  when it would not survive as it is: a comma outside brackets, brackets that do not balance
 *  (they would swallow a neighbour's comma), a quote at either end, edge whitespace, a line break
 *  or a leading `- ` (one item per line to `parse_list`), or a `[` / `]` at an edge that is not a
 *  link (the whole text would look like a list). Links stay as written. */
export function joinList(items: readonly string[]): string {
  return items.map((i) => (survives(i) ? i : JSON.stringify(i))).join(", ");
}

function survives(item: string): boolean {
  if (item === "" || trimItem(item) !== item || /^["']|["']$/.test(item)) return false;
  if (/[\r\n]/.test(item) || item.startsWith("- ")) return false;
  if ((item.startsWith("[") || item.endsWith("]")) && !plainLink(item)) return false;
  // without the whole-URL rule: a URL's commas would split it once it has neighbours
  const alone = splitItems(item);
  return splitNested(item, "brackets") !== null && alone.length === 1 && alone[0] === item;
}

/** A whole wiki link that is not also a JSON array (`[[1,2]]` is one to `parse_list`). */
function plainLink(item: string): boolean {
  if (!isWikiLink(item)) return false;
  try {
    JSON.parse(item);
    return false;
  } catch {
    return true;
  }
}

/** {@link splitList} for a tags property: every leading `#` of an item dropped, the rest trimmed,
 *  an item left empty dropped (the twin of `parse_tag_list` in `patch.rs`). */
export function splitTags(input: string): string[] {
  return splitList(input)
    .map((i) => trimItem(i.replace(/^#+/, "")))
    .filter((i) => i !== "");
}

/** The parts of `input` split on the commas outside nesting and quoted items, or null when the
 *  nesting does not balance. Code points, like the Rust twin's chars. */
function splitNested(input: string, nesting: "brackets" | "links"): string[] | null {
  const chars = Array.from(input);
  const parts: string[] = [];
  let cur = "";
  let depth = 0;
  let k = 0;
  while (k < chars.length) {
    const c = chars[k];
    if ((c === '"' || c === "'") && trimItem(cur) === "") {
      const end = closingQuote(chars, k);
      if (end !== null) {
        const rest = trimItemStart(chars.slice(end + 1).join(""));
        if (rest === "" || rest.startsWith(",")) {
          cur += chars.slice(k, end + 1).join("");
          k = end + 1;
          continue;
        }
      }
    }
    const open =
      nesting === "brackets"
        ? c === "[" || c === "(" || c === "{"
        : c === "[" && chars[k + 1] === "[";
    const close =
      nesting === "brackets"
        ? c === "]" || c === ")" || c === "}"
        : c === "]" && chars[k + 1] === "]";
    const step = nesting === "links" && (open || close) ? 2 : 1;
    if (open) depth++;
    else if (close) {
      if (depth === 0) return null;
      depth--;
    } else if (c === "," && depth === 0) {
      parts.push(cur);
      cur = "";
      k++;
      continue;
    }
    cur += chars.slice(k, k + step).join("");
    k += step;
  }
  parts.push(cur);
  return depth === 0 ? parts : null;
}

/** The index of the quote closing the one at `open` (`\"` inside double quotes and `''` inside
 *  single quotes do not close), or null. */
function closingQuote(chars: string[], open: number): number | null {
  const q = chars[open];
  let j = open + 1;
  while (j < chars.length) {
    const c = chars[j];
    if (q === '"' && c === "\\") {
      j += 2;
      continue;
    }
    if (c === q) {
      if (q === "'" && chars[j + 1] === "'") {
        j += 2;
        continue;
      }
      return j;
    }
    j++;
  }
  return null;
}

const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;

/** An item wholly in double quotes (JSON escapes) or single quotes (`''` is a quote) loses them.
 *  Escapes that decode to a lone surrogate are not valid text (Rust refuses them too): the item
 *  keeps its quotes. */
function unquote(s: string): string {
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try {
      const v: unknown = JSON.parse(s);
      if (typeof v === "string" && !LONE_SURROGATE.test(v)) return v;
    } catch {
      // not a JSON string: kept as written
    }
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'"))
    return s.slice(1, -1).replace(/''/g, "'");
  return s;
}

const LIST_KINDS: readonly PropertyKind[] = ["list", "tags", "tagString"];
const SCALAR_KINDS: readonly PropertyKind[] = [
  "text",
  "url",
  "link",
  "number",
  "checkbox",
  "date",
  "datetime",
];

const IN_SOURCE = "This value cannot be converted here; edit it in Source.";

function refuse(error: string): EditResult {
  return { ok: false, error };
}

/** The scalar value of a row as the text a list item or text value would carry. */
function scalarText(row: PropertyRow): string {
  return row.value === null ? "" : String(row.value);
}

function listItems(row: PropertyRow, tags: boolean): string[] {
  if (LIST_KINDS.includes(row.kind)) return row.items;
  const text = scalarText(row);
  if (row.kind === "link") return [text];
  if (row.kind === "text" || row.kind === "url") {
    return tags ? splitTags(text) : splitList(text);
  }
  return text === "" ? [] : [text];
}

/** The items of a text or list value that are not wikilinks: what converting to relationships
 *  must resolve by file name first (see `resolveLinkNames`). */
export function plainLinkCandidates(row: PropertyRow): string[] {
  if (row.kind === "text" || row.kind === "url") return splitList(scalarText(row)).filter(plain);
  if (LIST_KINDS.includes(row.kind)) return row.items.filter(plain);
  return [];
}

function plain(item: string): boolean {
  return !isWikiLink(item);
}

/** The relationships value of a text or list row: its items as `[[links]]`. Plain items take the
 *  link text `linkNames` gives them (the file name), else the conversion is refused. */
function toLinks(row: PropertyRow, linkNames: Readonly<Record<string, string>>): string[] | null {
  const items = LIST_KINDS.includes(row.kind) ? row.items : splitList(scalarText(row));
  const out: string[] = [];
  for (const item of items) {
    if (isWikiLink(item)) out.push(item.trim());
    else if (linkNames[item]) out.push(`[[${linkNames[item]}]]`);
    else return null;
  }
  return out;
}

/** Convert the row's value in `text` for a property now typed `to`. Returns the (possibly
 *  unchanged) text, or a refusal that leaves the value as it is. `linkNames` maps a plain item to
 *  the file name it resolves to (only used for `relationships`). */
export function convertProperty(
  text: string,
  row: PropertyRow,
  to: PropertyType,
  linkNames: Readonly<Record<string, string>> = {},
): EditResult {
  const toList = to === "multitext" || to === "tags" || to === "aliases";
  if (row.kind === "object" && to === "object") return { ok: true, text };
  if (row.kind === "empty") return toList ? setList(text, row.key, []) : { ok: true, text };
  // to URL the value stays exactly as written, whatever it is: a bad one is marked, not changed
  if (to === "url") return { ok: true, text };
  if (!row.editable || !(SCALAR_KINDS.includes(row.kind) || LIST_KINDS.includes(row.kind)))
    return refuse(IN_SOURCE);
  if (rowFitsType(row, to) && row.kind !== "tagString") return { ok: true, text };
  const key = row.key;
  const isList = LIST_KINDS.includes(row.kind);
  const raw = scalarText(row);

  switch (to) {
    case "object": // only a map is an object
      return refuse(IN_SOURCE);
    case "relationships": {
      const refusal = refuse(PROPERTY_TYPES.relationships.warning);
      if (!(isList || row.kind === "text" || row.kind === "url")) return refusal;
      const links = toLinks(row, linkNames);
      if (links === null || links.length === 0) return refusal;
      // a text value stays a single link when it is one; a list stays a list
      return !isList && links.length === 1
        ? setScalar(text, key, links[0], true)
        : setList(text, key, links);
    }
    case "text":
    case "enum": // a text value; whether it is in the type's list is not checked
      if (isList) {
        const joined = joinList(row.items);
        return setScalar(text, key, joined === "" ? null : joined);
      }
      return setScalar(text, key, raw === "" ? null : raw);
    case "multitext":
    case "tags":
    case "aliases":
      if (row.kind === "tagString") return setList(text, key, row.items);
      return setList(text, key, listItems(row, to === "tags"));
    case "number": {
      if (row.kind !== "text" && row.kind !== "url") return refuse(PROPERTY_TYPES.number.warning);
      const t = raw.trim();
      if (!NUMBER_RE.test(t)) return refuse(PROPERTY_TYPES.number.warning);
      return setScalar(text, key, Number(t));
    }
    case "checkbox": {
      const b = row.kind === "text" ? parseBoolean(raw) : null;
      return b === null ? refuse(PROPERTY_TYPES.checkbox.warning) : setScalar(text, key, b);
    }
    case "date": {
      if (row.kind !== "text" && row.kind !== "datetime")
        return refuse(PROPERTY_TYPES.date.warning);
      const d = parseDate(raw);
      return d === null ? refuse(PROPERTY_TYPES.date.warning) : setScalar(text, key, d, true);
    }
    case "datetime": {
      if (row.kind !== "text" && row.kind !== "date")
        return refuse(PROPERTY_TYPES.datetime.warning);
      const d = parseDatetime(raw);
      return d === null ? refuse(PROPERTY_TYPES.datetime.warning) : setScalar(text, key, d, true);
    }
  }
}
