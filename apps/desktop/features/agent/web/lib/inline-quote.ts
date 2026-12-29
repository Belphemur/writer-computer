/**
 * Inline quotes: a note selection that sits in the composer text as a blockquote, so the user can
 * type a comment right under the part it is about. The one definition of the shape, shared by the
 * composer (a block widget over each block), the prompt, the transcript card, the chat note and
 * the titles. Pure; the document keeps the text as typed, a quote is a VIEW of it.
 *
 *     > [from @Notes/a.md, lines 12-18]
 *     > verbatim line
 *     >
 *     > verbatim line
 *     <the comment, on the next line>
 *
 * A block starts at a header line and ends at the first line that does not start with `>`; a
 * second header line starts a new block. A line starting with `>` outside a block is the user's
 * own Markdown quote, left alone. The header path is a mention token (`mentionToken`), so a path
 * with spaces is quoted. A verbatim line is stored as `> ` + the line, so a quote inside the quote
 * survives. (Known limit: a verbatim line that itself reads like a header opens a new block.)
 */
import type { ContextRef, SelectionRef } from "./events";
import { mentionToken } from "./mentions";
import { tokenizeMessage } from "./trigger";

export type Quote = {
  /** Offsets of the whole block in the text: the header line start to the last quote line end. */
  from: number;
  to: number;
  path: string;
  fromLine: number;
  toLine: number;
  /** The verbatim text, quote markers removed. */
  text: string;
};

// The path is read by the message tokenizer (`tokenizeMessage`), never by a grammar of its own:
// the header holds exactly one mention token. Twin of `without_quotes` in `agent/title.rs`, pinned
// by `shared/inline-quote-vectors.json`.
const HEADER = /^>[ ]?\[from (.+), lines (\d+)-(\d+)\]$/;

/** A quote header's line number: a non-negative u32 integer, else null (a hand-edited larger
 *  number is not a header, matching the Rust `u32` parse). */
function quoteLineNumber(s: string): number | null {
  const n = Number(s);
  return Number.isInteger(n) && n >= 0 && n <= 0xffffffff ? n : null;
}

/** The path of `token` when it is exactly one mention token, else null. */
function pathOfToken(token: string): string | null {
  const segs = tokenizeMessage(token);
  const only = segs.length === 1 ? segs[0]! : null;
  return only?.kind === "mention" && only.raw === token ? only.path : null;
}

/** Can `path` be written in a header and read back? A path with a quote inside a quoted token, or a
 *  newline, cannot (the mention-token grammar has no escape). */
export const isQuotablePath = (path: string): boolean =>
  !path.includes("\n") && pathOfToken(mentionToken(path)) === path;

/** The blocks of `text`, in order. */
export function parseQuotes(text: string): Quote[] {
  const out: Quote[] = [];
  let cur: (Quote & { lines: string[] }) | null = null;
  const close = () => {
    if (cur) {
      const { lines, ...q } = cur;
      out.push({ ...q, text: lines.join("\n") });
      cur = null;
    }
  };
  let at = 0;
  for (const raw of text.split("\n")) {
    const end = at + raw.length;
    const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw; // a CRLF text reads the same
    const header = HEADER.exec(line);
    const fromLine = header ? quoteLineNumber(header[2]!) : null;
    const toLine = header ? quoteLineNumber(header[3]!) : null;
    const path = header && fromLine !== null && toLine !== null ? pathOfToken(header[1]!) : null;
    if (header && path !== null && fromLine !== null && toLine !== null) {
      close();
      cur = {
        from: at,
        to: end,
        path,
        fromLine,
        toLine,
        text: "",
        lines: [],
      };
    } else if (cur && line.startsWith(">")) {
      cur.lines.push(line.slice(line.startsWith("> ") ? 2 : 1));
      cur.to = end;
    } else close();
    at = end + 1;
  }
  close();
  return out;
}

export type QuotePart = { kind: "text"; text: string } | { kind: "quote"; quote: Quote };

/** `text` cut into its quote blocks and the text between them (nothing empty), so a renderer can
 *  interleave the two. The text parts keep their newlines; joined back they are `text`. */
export function splitQuotes(text: string): QuotePart[] {
  const parts: QuotePart[] = [];
  let at = 0;
  for (const quote of parseQuotes(text)) {
    if (quote.from > at) parts.push({ kind: "text", text: text.slice(at, quote.from) });
    parts.push({ kind: "quote", quote });
    at = quote.to;
  }
  if (at < text.length) parts.push({ kind: "text", text: text.slice(at) });
  return parts;
}

/** The block for one selection (no trailing newline). */
export function formatQuote(q: Pick<Quote, "path" | "fromLine" | "toLine" | "text">): string {
  if (!isQuotablePath(q.path)) throw new Error("this path cannot be written in a quote header");
  const header = `> [from ${mentionToken(q.path)}, lines ${q.fromLine}-${q.toLine}]`;
  return q.text === ""
    ? header
    : [header, ...q.text.split("\n").map((l) => (l === "" ? ">" : `> ${l}`))].join("\n");
}

/** The newlines a block inserted at `pos` needs before it: it starts on its own line, and behind a
 *  quote line (mid-line, or the line above) a comment line stays between the two blocks. */
function leadFor(doc: string, pos: number): string {
  if (pos === 0) return "";
  const lineStart = doc.lastIndexOf("\n", pos - 1) + 1;
  if (lineStart < pos) return doc.startsWith(">", lineStart) ? "\n\n" : "\n";
  const above = doc.lastIndexOf("\n", pos - 2) + 1;
  return above < pos - 1 && doc.startsWith(">", above) ? "\n" : "";
}

/** The change that puts quote blocks for `sels` at `pos` of `doc`: the text to insert there and
 *  the offset the caret goes to, the empty comment line under the last block. A block always
 *  starts on its own line and never runs into a `>` line that follows; several selections are one
 *  block each with a comment line between them. */
export function quoteInsertion(
  doc: string,
  pos: number,
  sels: readonly Pick<SelectionRef, "path" | "fromLine" | "toLine" | "text">[],
): { insert: string; caret: number } {
  const lead = leadFor(doc, pos);
  const body = sels.map(formatQuote).join("\n\n");
  const trail = doc.startsWith(">", pos) ? "\n\n" : "\n";
  return { insert: `${lead}${body}${trail}`, caret: pos + lead.length + body.length + 1 };
}

/** `text` with each block replaced by what `fn` returns for it (and its index). */
export function mapQuotes(text: string, fn: (quote: Quote, index: number) => string): string {
  let out = "";
  let at = 0;
  parseQuotes(text).forEach((q, i) => {
    out += text.slice(at, q.from) + fn(q, i);
    at = q.to;
  });
  return out + text.slice(at);
}

/** What the user typed besides the quotes: what a token scan, a title and a preview read. */
export const stripQuotes = (text: string): string => mapQuotes(text, () => "");

/** The footer refs of the blocks of `text`: path and lines, no text (the text reaches the agent
 *  once, in the body). */
export function quoteRefs(text: string): SelectionRef[] {
  return parseQuotes(text).map((q) => ({
    kind: "selection",
    path: q.path,
    text: "",
    fromLine: q.fromLine,
    toLine: q.toLine,
  }));
}

/** Is `ref` the footer entry of an inline quote in `text` (a selection with no text, whose path and
 *  lines a block of `text` has)? The one test; a selection ref with no such block is a pin like
 *  any other. */
export function isQuoteRef(ref: ContextRef, text: string): boolean {
  return (
    ref.kind === "selection" &&
    ref.text === "" &&
    parseQuotes(text).some(
      (q) => q.path === ref.path && q.fromLine === ref.fromLine && q.toLine === ref.toLine,
    )
  );
}
