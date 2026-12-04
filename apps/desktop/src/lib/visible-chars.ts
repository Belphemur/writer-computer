/**
 * Characters a reader cannot see and a review must: control and format code points (bidi
 * overrides U+202A to U+202E and U+2066 to U+2069, zero-width U+200B to U+200F, the BOM U+FEFF,
 * a carriage return, the line and paragraph separators U+2028 and U+2029) other than the tab.
 * A zero-width joiner between two emoji (a family, a flag of professions) is part of the emoji
 * and is not marked. The one rule, used wherever text is shown (`components/diff`).
 */
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu;
const PICTOGRAPH = /\p{Extended_Pictographic}/u;
const EMOJI_TAIL = /[\uFE0F\p{Emoji_Modifier}]/u;
const ZWJ = "\u200D";

/** The visible mark of one hidden code point. */
export function hiddenMark(ch: string): string {
  if (ch === "\r") return "⟨CR⟩";
  const hex = ch.codePointAt(0)!.toString(16).toUpperCase().padStart(4, "0");
  return `⟨U+${hex}⟩`;
}

/** The code point just before `at`, past the variation selector and skin tone that may trail an emoji. */
function before(text: string, at: number): string {
  const chars = Array.from(text.slice(Math.max(0, at - 12), at));
  while (chars.length > 1 && EMOJI_TAIL.test(chars[chars.length - 1]!)) chars.pop();
  return chars[chars.length - 1] ?? "";
}

/** Is the hidden-class code point `ch` at `at` one to mark? */
function isHidden(text: string, ch: string, at: number): boolean {
  if (ch === "\t" || ch === "\n") return false;
  if (ch === ZWJ) {
    const next = String.fromCodePoint(text.codePointAt(at + 1) ?? 0x20);
    return !(PICTOGRAPH.test(before(text, at)) && PICTOGRAPH.test(next));
  }
  return true;
}

/** `text` cut at its hidden characters: `{ text, mark }` pieces, `mark` set on the stand-in of a
 *  hidden character (`text` is then the character itself). */
export function splitHidden(text: string): { text: string; mark: string | null }[] {
  const out: { text: string; mark: string | null }[] = [];
  let at = 0;
  for (const m of text.matchAll(HIDDEN)) {
    if (!isHidden(text, m[0], m.index)) continue;
    if (m.index > at) out.push({ text: text.slice(at, m.index), mark: null });
    out.push({ text: m[0], mark: hiddenMark(m[0]) });
    at = m.index + m[0].length;
  }
  if (at < text.length) out.push({ text: text.slice(at), mark: null });
  return out;
}

/** Does `text` hold a hidden character? */
export function hasHidden(text: string): boolean {
  return [...text.matchAll(HIDDEN)].some((m) => isHidden(text, m[0], m.index));
}
