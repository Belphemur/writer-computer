// Finds secrets in a message before it is sent (ADR 2026-12-02, addendum 3, point 5). The shapes
// are `shared/secret-patterns.json`, with the vectors that pin them. Pure and local: the text is
// never logged, stored or sent anywhere by this module, and a match carries the value only so the
// composer can move it into the secret-entry window and take it out of the message.
import patterns from "@shared/secret-patterns.json";

export interface SecretMatch {
  /** The pattern's id (`github-token`, `high-entropy`...). */
  id: string;
  /** What the bar says it looks like ("GitHub token"), never the value. */
  label: string;
  /** A name to offer in the entry window. */
  suggestedName: string;
  start: number;
  end: number;
  /** The text of the match. Handed to the entry window, never shown. */
  value: string;
  /** Can "Save as secret" take this match? A private key cut off before its END line is held
   *  (the message is not sent) but not saved: a header alone is not the key. */
  savable: boolean;
}

const PREFIXED = patterns.patterns.map((p) => ({ ...p, re: new RegExp(p.regex, "g") }));
const ENTROPY = patterns.entropy;
const WORD = new RegExp(`[${ENTROPY.chars}]{${ENTROPY.minLength},}`, "g");
const HEX_ONLY = /^[0-9a-fA-F]+$/;
const UUID = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

/** Shannon entropy of `s`, in bits per character. */
export function bitsPerChar(s: string): number {
  if (s.length === 0) return 0;
  const counts = new Map<string, number>();
  for (const c of s) counts.set(c, (counts.get(c) ?? 0) + 1);
  let h = 0;
  for (const n of counts.values()) {
    const p = n / s.length;
    h -= p * Math.log2(p);
  }
  return h;
}

/** `text` with fenced code blocks and inline code replaced by spaces of the same length, so
 *  offsets stay valid. Only the entropy rule uses it: hashes, ids and base64 live in code, and a
 *  prefix pattern matches there anyway (a real token pasted in a `curl` line is still one). */
export function withoutCode(text: string): string {
  const blank = (m: string) => m.replace(/[^\n]/g, " ");
  return text
    .replace(/(^|\n)[ \t]*(```|~~~)[^\n]*\n[\s\S]*?(\n[ \t]*\2[^\n]*(?=\n|$)|$)/g, blank)
    .replace(/`[^`\n]+`/g, blank);
}

function looksRandom(word: string): boolean {
  if (UUID.test(word)) return false;
  if (HEX_ONLY.test(word.replace(/-/g, ""))) return false;
  if (!/[0-9]/.test(word) || !/[A-Za-z]/.test(word)) return false;
  return bitsPerChar(word) >= ENTROPY.minBitsPerChar;
}

function overlaps(a: { start: number; end: number }, list: SecretMatch[]): boolean {
  return list.some((b) => a.start < b.end && b.start < a.end);
}

/** Every secret in `text`, in order of position: a prefixed token or a private key anywhere
 *  (code included), and a long random-looking word outside code. */
export function findSecrets(text: string): SecretMatch[] {
  const found: SecretMatch[] = [];
  for (const p of PREFIXED) {
    p.re.lastIndex = 0;
    for (const m of text.matchAll(p.re)) {
      const start = m.index;
      const hit = { start, end: start + m[0].length };
      if (overlaps(hit, found)) continue;
      found.push({
        id: p.id,
        label: p.label,
        suggestedName: p.suggestedName,
        ...hit,
        value: m[0],
        savable: p.saveNeeds === undefined || m[0].includes(p.saveNeeds),
      });
    }
  }
  const prose = withoutCode(text);
  for (const m of prose.matchAll(WORD)) {
    const start = m.index;
    const hit = { start, end: start + m[0].length };
    // an id after a slash is a URL's or a path's, not a pasted key
    if (start > 0 && prose[start - 1] === "/") continue;
    if (overlaps(hit, found) || !looksRandom(m[0])) continue;
    found.push({
      id: ENTROPY.id,
      label: ENTROPY.label,
      suggestedName: ENTROPY.suggestedName,
      ...hit,
      value: m[0],
      savable: true,
    });
  }
  return found.sort((a, b) => a.start - b.start);
}

/** `text` without the span of `match`: what stays in the composer once its value moved to the
 *  entry window. The space the token leaves behind goes with it, and nothing else is touched. */
export function removeMatch(text: string, match: SecretMatch): string {
  let { start, end } = match;
  const spaceBefore = start > 0 && text[start - 1] === " ";
  const closes = end >= text.length || text[end] === " " || text[end] === "\n";
  if (spaceBefore && closes) start -= 1;
  else if (start === 0 && text[end] === " ") end += 1;
  return text.slice(0, start) + text.slice(end);
}
