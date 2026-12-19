// Obsidian footnotes for `marked` renderers (ADR 2026-12-07, SPECs/footnotes-spec.md). The syntax
// is `syntax.ts` (labels, definition starts, inline brackets, continuation lines) and the numbering
// is `model.ts` (`buildFootnoteModel`), so the editor, the HTML renderers and the shim agree on
// what a footnote is. Both `marked` users install the one extension: the plugin renderer and the
// agent pane.
//
// Rendering has two steps because numbering depends on the whole document: tokenizers turn
// references, inline footnotes and definition blocks into tokens; `appendFootnoteSection` then
// numbers them from the model, marks every reference with its number and ids, and appends one
// `<section class="footnotes">` token at the end. `marked.parse` reaches that pass through the
// `processAllTokens` hook; the agent pane lexes once and parses each token on its own, so it calls
// `appendFootnoteSection` itself after `Lexer.lex`.
import type {
  MarkedExtension,
  RendererThis,
  Token,
  TokenizerAndRendererExtension,
  TokenizerThis,
} from "marked";
import { buildFootnoteModel, backrefLetter, type DefinitionItem, type FootnoteItem } from "./model";
import {
  FOOTNOTE_BACKREF_CLASS,
  FOOTNOTE_REF_CLASS,
  FOOTNOTES_SECTION_CLASS,
  footnoteEntryId,
  footnoteRefId,
} from "./html";
import {
  DEFINITION_INDENT,
  continuesDefinition,
  matchDefinitionStart,
  matchInlineFootnoteAtStart,
  matchReferenceAtStart,
} from "./syntax";

const escapeHtml = (s: string): string =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

interface FootnoteToken {
  type: "footnote";
  kind: "reference" | "inline";
  raw: string;
  label?: string;
  paragraphs: Token[][];
  number?: number;
  broken?: boolean;
  href?: string;
  id?: string;
}

interface FootnoteDefinitionToken {
  type: "footnote-definition";
  raw: string;
  label: string;
  paragraphs: Token[][];
}

interface SectionEntry {
  number: number;
  paragraphs: Token[][];
  refs: { href: string; text: string }[];
}

interface SectionExtra {
  label: string;
  paragraphs: Token[][];
}

interface FootnotesSectionToken {
  type: "footnotes";
  raw: "";
  entries: SectionEntry[];
  unused: SectionExtra[];
  shadowed: SectionExtra[];
}

/** Per-lexer state: while a footnote's own text is tokenized, nested footnotes are plain text. */
interface LexerState {
  footnoteDepth: number;
}

const lexerStates = new WeakMap<object, LexerState>();

function stateOf(lexer: object): LexerState {
  let state = lexerStates.get(lexer);
  if (!state) {
    state = { footnoteDepth: 0 };
    lexerStates.set(lexer, state);
  }
  return state;
}

// -- definition scanning ------------------------------------------------------------------------

interface Line {
  text: string;
  /** Offset of the next line (past its newline), or the end of the source. */
  next: number;
}

function readLine(src: string, at: number): Line {
  const nl = src.indexOf("\n", at);
  if (nl < 0) return { text: src.slice(at), next: src.length };
  return { text: src.slice(at, nl), next: nl + 1 };
}

/** Columns of leading whitespace, tabs to the next multiple of four (CommonMark's rule). */
function indentColumns(line: string): number {
  let col = 0;
  for (const c of line) {
    if (c === " ") col++;
    else if (c === "\t") col += 4 - (col % 4);
    else break;
  }
  return col;
}

function leadingChars(line: string): number {
  let i = 0;
  while (line[i] === " " || line[i] === "\t") i++;
  return i;
}

/** The definition start of a line, if any: `[^label]:` under four columns of indent. */
function definitionHead(line: string): { label: string; content: string } | null {
  if (indentColumns(line) >= DEFINITION_INDENT) return null;
  const body = line.slice(leadingChars(line));
  const start = matchDefinitionStart(body);
  if (!start) return null;
  return { label: start.label, content: body.slice(start.markLength) };
}

/** Removes up to `columns` columns of leading indentation from a continuation line. */
function stripIndent(line: string, columns: number): string {
  let col = 0;
  let i = 0;
  while (i < line.length && col < columns) {
    const c = line[i]!;
    if (c === " ") {
      col++;
      i++;
    } else if (c === "\t") {
      const width = 4 - (col % 4);
      if (col + width > columns) break;
      col += width;
      i++;
    } else break;
  }
  return line.slice(i);
}

/** Offset of the next definition line at a line start in `src`, or undefined. Used as the block
 *  extension's `start`, so a definition interrupts a paragraph (no blank line needed). */
function nextDefinitionStart(src: string): number | undefined {
  let at = 0;
  while (at <= src.length) {
    const line = readLine(src, at);
    if (definitionHead(line.text)) return at;
    if (line.next >= src.length) break;
    at = line.next;
  }
  return undefined;
}

function splitParagraphs(lines: string[]): string[] {
  const out: string[] = [];
  let current: string[] = [];
  const flush = () => {
    const text = current.join("\n").trim();
    if (text) out.push(text);
    current = [];
  };
  for (const line of lines) {
    if (line.trim() === "") flush();
    else current.push(line);
  }
  flush();
  return out;
}

function inlineTokens(lexer: TokenizerThis["lexer"], src: string, inFootnote: boolean): Token[] {
  const state = stateOf(lexer);
  if (inFootnote) state.footnoteDepth++;
  try {
    return lexer.inlineTokens(src);
  } finally {
    if (inFootnote) state.footnoteDepth--;
  }
}

function paragraphsOf(lexer: TokenizerThis["lexer"], lines: string[]): Token[][] {
  return splitParagraphs(lines).map((paragraph) => inlineTokens(lexer, paragraph, true));
}

function lexerIsTop(lexer: TokenizerThis["lexer"]): boolean {
  const state = lexer as unknown as { state?: { top?: boolean } };
  return state.state?.top !== false;
}

const definitionExtension: TokenizerAndRendererExtension = {
  name: "footnote-definition",
  level: "block",
  start(src: string) {
    return nextDefinitionStart(src);
  },
  tokenizer(this: TokenizerThis, src: string) {
    // A definition sits at the left edge of a note or a quote, not inside a list item.
    if (!lexerIsTop(this.lexer)) return undefined;
    const first = readLine(src, 0);
    const head = definitionHead(first.text);
    if (!head) return undefined;
    const lines = [head.content];
    let at = first.next;
    let rawEnd = first.next;
    while (at < src.length) {
      const line = readLine(src, at);
      const blank = line.text.trim() === "";
      if (blank) {
        // A blank line stays in the definition only when an indented line follows it.
        let look = line.next;
        let next: Line | null = null;
        while (look < src.length) {
          const candidate = readLine(src, look);
          if (candidate.text.trim() !== "") {
            next = candidate;
            break;
          }
          look = candidate.next;
        }
        if (!next || !continuesDefinition(indentColumns(next.text), false)) break;
        lines.push("");
        at = line.next;
        rawEnd = line.next;
        continue;
      }
      if (!continuesDefinition(indentColumns(line.text), false)) break;
      lines.push(stripIndent(line.text, DEFINITION_INDENT));
      at = line.next;
      rawEnd = line.next;
    }
    return {
      type: "footnote-definition",
      raw: src.slice(0, rawEnd),
      label: head.label,
      paragraphs: paragraphsOf(this.lexer, lines),
    } as unknown as Token;
  },
  renderer: () => "",
};

// -- references and inline footnotes ------------------------------------------------------------

/** The earliest `[^` or `^[` in `src` that can start a footnote (not `[[^` and not escaped):
 *  the inline extension's `start`, so inline text stops before a reference. */
function nextFootnoteStart(src: string): number | undefined {
  let best = -1;
  for (const needle of ["[^", "^["]) {
    let from = 0;
    while (from < src.length) {
      const at = src.indexOf(needle, from);
      if (at < 0) break;
      if (src[at - 1] === "\\" || (needle === "[^" && src[at - 1] === "[")) {
        from = at + 1;
        continue;
      }
      if (best < 0 || at < best) best = at;
      break;
    }
  }
  return best >= 0 ? best : undefined;
}

function renderFootnote(this: RendererThis, token: Token): string {
  const t = token as FootnoteToken;
  if (t.broken || t.number === undefined) return escapeHtml(t.raw);
  return `<sup class="${FOOTNOTE_REF_CLASS}"><a href="${t.href}" id="${t.id}">${t.number}</a></sup>`;
}

const footnoteExtension: TokenizerAndRendererExtension = {
  name: "footnote",
  level: "inline",
  start(src: string) {
    return nextFootnoteStart(src);
  },
  tokenizer(this: TokenizerThis, src: string) {
    if (stateOf(this.lexer).footnoteDepth > 0) return undefined;
    if (src.startsWith("[^")) {
      const match = matchReferenceAtStart(src);
      if (!match) return undefined;
      return {
        type: "footnote",
        kind: "reference",
        raw: src.slice(0, match.length),
        label: match.label,
        paragraphs: [],
      } as unknown as Token;
    }
    if (src.startsWith("^[")) {
      const match = matchInlineFootnoteAtStart(src);
      if (!match) return undefined;
      const raw = src.slice(0, match.length);
      const content = raw.slice(2, -1);
      return {
        type: "footnote",
        kind: "inline",
        raw,
        paragraphs: [inlineTokens(this.lexer, content, true)],
      } as unknown as Token;
    }
    return undefined;
  },
  renderer: renderFootnote,
};

// -- the section at the end ---------------------------------------------------------------------

function renderExtra(this: RendererThis, extra: SectionExtra, marker: string): string {
  const content = extra.paragraphs
    .map((tokens) => this.parser.parseInline(tokens))
    .filter(Boolean)
    .join(" ");
  return `<p>[^${escapeHtml(extra.label)}]${content ? ` ${content}` : ""} <em>${marker}</em></p>`;
}

function renderFootnotes(this: RendererThis, token: Token): string {
  const t = token as FootnotesSectionToken;
  const entries = t.entries
    .map((entry) => {
      const backrefs = entry.refs
        .map(
          (ref) =>
            `<a class="${FOOTNOTE_BACKREF_CLASS}" href="${ref.href}">${escapeHtml(ref.text)}</a>`,
        )
        .join(" ");
      let body: string;
      if (entry.paragraphs.length === 0) body = `<p>${backrefs}</p>`;
      else {
        const last = entry.paragraphs.length - 1;
        body = entry.paragraphs
          .map((tokens, i) => {
            const html = this.parser.parseInline(tokens);
            return `<p>${html}${i === last && backrefs ? ` ${backrefs}` : ""}</p>`;
          })
          .join("");
      }
      return `<li id="${footnoteEntryId(entry.number)}">${body}</li>`;
    })
    .join("");
  const unused = t.unused.map((entry) => renderExtra.call(this, entry, "unused")).join("");
  const shadowed = t.shadowed.map((entry) => renderExtra.call(this, entry, "duplicate")).join("");
  return `<section class="${FOOTNOTES_SECTION_CLASS}">${
    entries ? `<ol>${entries}</ol>` : ""
  }${unused}${shadowed}</section>`;
}

const sectionExtension: TokenizerAndRendererExtension = {
  name: "footnotes",
  renderer: renderFootnotes,
};

/** `[^label]` references, `^[inline]` footnotes and `[^label]: …` definitions as marked tokens. */
export const footnoteMarkedExtension: MarkedExtension = {
  extensions: [definitionExtension, footnoteExtension, sectionExtension],
  hooks: {
    processAllTokens: (tokens) => appendFootnoteSection(tokens as Token[]),
  },
};

// -- numbering and the end section --------------------------------------------------------------

type FootnoteItemToken = FootnoteToken | FootnoteDefinitionToken;

function walkTokens(list: Token[], visit: (token: Token) => boolean): void {
  for (const token of list) {
    if (!visit(token)) continue;
    if (token.type === "list") {
      for (const item of (token as { items?: { tokens?: Token[] }[] }).items ?? [])
        walkTokens(item.tokens ?? [], visit);
      continue;
    }
    if (token.type === "table") {
      const table = token as {
        header?: { tokens?: Token[] }[];
        rows?: { tokens?: Token[] }[][];
      };
      for (const cell of table.header ?? []) walkTokens(cell.tokens ?? [], visit);
      for (const row of table.rows ?? [])
        for (const cell of row) walkTokens(cell.tokens ?? [], visit);
      continue;
    }
    const children = (token as { tokens?: Token[] }).tokens;
    if (Array.isArray(children)) walkTokens(children, visit);
  }
}

/** Numbers the footnote tokens of a lexed document from the shared model, writes each reference's
 *  number and anchors on its token, and appends the one Footnotes section token at the end. The
 *  caller passes the array `Lexer.lex` returned; `marked.parse` does it through the hook. Returns
 *  the same array. Idempotent. */
export function appendFootnoteSection(tokens: Token[]): Token[] {
  if (tokens.some((token) => token.type === "footnotes")) return tokens;
  const items: FootnoteItem[] = [];
  const tokenByItem = new Map<FootnoteItem, FootnoteItemToken>();
  let pos = 0;
  walkTokens(tokens, (token) => {
    if (token.type === "footnotes") return false;
    if (token.type === "footnote") {
      const t = token as FootnoteToken;
      const from = pos;
      pos += t.raw.length;
      const item: FootnoteItem =
        t.kind === "reference"
          ? { kind: "reference", label: t.label!, from, to: pos }
          : { kind: "inline", from, to: pos, contentFrom: from + 2, contentTo: pos - 1 };
      items.push(item);
      tokenByItem.set(item, t);
      return false;
    }
    if (token.type === "footnote-definition") {
      const t = token as FootnoteDefinitionToken;
      const from = pos;
      pos += t.raw.length;
      const item: FootnoteItem = {
        kind: "definition",
        label: t.label,
        from,
        to: pos,
        contentFrom: from,
        contentTo: pos,
      };
      items.push(item);
      tokenByItem.set(item, t);
      return false;
    }
    return true;
  });
  if (items.length === 0) return tokens;

  const model = buildFootnoteModel(items);
  for (const ref of model.refs) {
    const token = tokenByItem.get(ref.item) as FootnoteToken | undefined;
    if (!token) continue;
    if (ref.entry === null) {
      token.broken = true;
      continue;
    }
    const entry = model.entries[ref.entry]!;
    token.number = entry.number;
    token.href = `#${footnoteEntryId(entry.number)}`;
    token.id = footnoteRefId(entry.number, ref.use + 1);
  }

  const paragraphsOfItem = (item: FootnoteItem): Token[][] =>
    (tokenByItem.get(item) as FootnoteItemToken | undefined)?.paragraphs ?? [];
  const extras = (definitions: readonly DefinitionItem[]): SectionExtra[] =>
    definitions.map((definition) => ({
      label: definition.label,
      paragraphs: paragraphsOfItem(definition),
    }));

  if (model.entries.length > 0 || model.unused.length > 0 || model.shadowed.length > 0) {
    const entries: SectionEntry[] = model.entries.map((entry) => {
      const multiple = entry.refs.length > 1;
      return {
        number: entry.number,
        paragraphs: paragraphsOfItem(entry.source),
        refs: entry.refs.map((refIndex) => {
          const use = model.refs[refIndex]!.use;
          return {
            href: `#${footnoteRefId(entry.number, use + 1)}`,
            text: multiple ? `↩ ${backrefLetter(use)}` : "↩",
          };
        }),
      };
    });
    tokens.push({
      type: "footnotes",
      raw: "",
      entries,
      unused: extras(model.unused),
      shadowed: extras(model.shadowed),
    } as unknown as Token);
  }
  return tokens;
}

/** Conservative test for the block cache: any `[^` or `^[` in the source may be footnote syntax,
 *  so the document's rendered HTML can depend on text after a block (a definition arriving later)
 *  and must not be cached per block. */
export function mayContainFootnotes(text: string): boolean {
  return text.includes("[^") || text.includes("^[");
}
