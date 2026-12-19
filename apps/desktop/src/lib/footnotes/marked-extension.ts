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
  Rules,
  Token,
  Tokens,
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
  /** Source offset of the text after `[^label]:` within `raw`, and the end of its last line. */
  contentFrom?: number;
  contentTo?: number;
  /** Inline parsing waits until the block pass registered every link definition. */
  parseParagraphs?: () => Token[][];
}

interface SectionEntry {
  number: number;
  paragraphs: Token[][];
  refs: { href: string; text: string }[];
  /** The footnote text's source range (its definition's content or its inline text). */
  range: [number, number];
}

interface SectionExtra {
  label: string;
  paragraphs: Token[][];
  range: [number, number];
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

/** Full sources of manual `Lexer.lex` calls, keyed by their options object (the `preprocess` hook
 *  records `marked.parse` calls itself). `definitionExtension.start` indexes definition lines once
 *  per source instead of rescanning the remaining document for every paragraph. */
const footnoteSources = new WeakMap<object, string>();
const normalizeSource = (src: string): string => src.replace(/\r\n|\r/g, "\n");

/** Records the source passed to a manual `Lexer.lex(source, options)` call. */
export function withFootnoteSource<T extends object>(options: T, source: string): T {
  footnoteSources.set(options, normalizeSource(source));
  return options;
}

const definitionIndexes = new WeakMap<object, { source: string; starts: number[] }>();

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
function definitionHead(
  line: string,
): { label: string; content: string; contentOffset: number } | null {
  if (indentColumns(line) >= DEFINITION_INDENT) return null;
  const indent = leadingChars(line);
  const body = line.slice(indent);
  const start = matchDefinitionStart(body);
  if (!start) return null;
  return {
    label: start.label,
    content: body.slice(start.markLength),
    contentOffset: indent + start.markLength,
  };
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

/** Every offset in `src` where a definition line starts. */
function definitionStartsIn(src: string): number[] {
  const starts: number[] = [];
  let at = 0;
  while (at <= src.length) {
    const line = readLine(src, at);
    if (definitionHead(line.text)) starts.push(at);
    if (line.next >= src.length) break;
    at = line.next;
  }
  return starts;
}

/** Whether an unindented line interrupts an open footnote paragraph. Uses marked's own block
 *  rules, so a lazy continuation line follows marked's paragraph boundaries (a new definition,
 *  heading, list, quote, fence, rule, HTML block or table ends the paragraph; `===` does not). */
function interruptsDefinition(rules: Rules, line: string, rest: string): boolean {
  if (definitionHead(line)) return true;
  if (
    rules.block.heading.test(line) ||
    rules.block.hr.test(line) ||
    rules.block.fences.test(line) ||
    rules.block.html.test(line) ||
    rules.other.blockquoteStart.test(line) ||
    rules.other.listInterruptsParagraph.test(line)
  ) {
    return true;
  }
  return rules.block.table.exec(rest) !== null;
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
  start(this: TokenizerThis, src: string) {
    // Only a paragraph at a block's left edge needs a definition to interrupt it.
    if (!lexerIsTop(this.lexer)) return undefined;
    const lexer = this.lexer;
    if (!lexer.state.inBlockquote) {
      const source = footnoteSources.get(lexer.options as unknown as object);
      if (source !== undefined) {
        let index = definitionIndexes.get(lexer);
        if (!index || index.source !== source) {
          index = { source, starts: definitionStartsIn(source) };
          definitionIndexes.set(lexer, index);
        }
        const base = source.length - src.length;
        if (base >= 0) {
          const { starts } = index;
          let lo = 0;
          let hi = starts.length;
          while (lo < hi) {
            const mid = (lo + hi) >> 1;
            if (starts[mid]! < base) lo = mid + 1;
            else hi = mid;
          }
          return lo < starts.length ? starts[lo]! - base : undefined;
        }
      }
    }
    return nextDefinitionStart(src);
  },
  tokenizer(this: TokenizerThis, src: string) {
    // A definition sits at the left edge of a note or a quote, not inside a list item.
    if (!lexerIsTop(this.lexer)) return undefined;
    const first = readLine(src, 0);
    const head = definitionHead(first.text);
    if (!head) return undefined;
    const rules = this.lexer.tokenizer.rules;
    const lines = [head.content];
    let paragraphOpen = head.content.trim() !== "";
    let contentEnd = first.text.length;
    let at = first.next;
    let rawEnd = first.next;
    while (at < src.length) {
      const lineStart = at;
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
        paragraphOpen = false;
        contentEnd = lineStart;
        at = line.next;
        rawEnd = line.next;
        continue;
      }
      if (continuesDefinition(indentColumns(line.text), false)) {
        lines.push(stripIndent(line.text, DEFINITION_INDENT));
        paragraphOpen = true;
      } else if (paragraphOpen && !interruptsDefinition(rules, line.text, src.slice(at))) {
        // Lazy continuation, as in a list item: an unindented line right after the paragraph.
        lines.push(stripIndent(line.text, DEFINITION_INDENT));
      } else {
        break;
      }
      contentEnd = lineStart + line.text.length;
      at = line.next;
      rawEnd = line.next;
    }
    const lexer = this.lexer;
    return {
      type: "footnote-definition",
      raw: src.slice(0, rawEnd),
      label: head.label,
      contentFrom: head.contentOffset,
      contentTo: contentEnd,
      paragraphs: [],
      // Inline parsing waits until every block, and so every link definition, is registered.
      parseParagraphs: () => paragraphsOf(lexer, lines),
    } as unknown as Token;
  },
  renderer: () => "",
};

// -- references and inline footnotes ------------------------------------------------------------

function renderFootnote(this: RendererThis, token: Token): string {
  const t = token as FootnoteToken;
  if (t.broken || t.number === undefined) return escapeHtml(t.raw);
  return `<sup class="${FOOTNOTE_REF_CLASS}"><a href="${t.href}" id="${t.id}">${t.number}</a></sup>`;
}

const footnoteExtension: TokenizerAndRendererExtension = {
  name: "footnote",
  level: "inline",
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

/** The optional source-range attribute (`#start-end`) a renderer adds to each generated entry. */
const rangeAttrHtml = (attr: string | undefined, range: [number, number]): string =>
  attr ? ` ${attr}="#${range[0]}-${range[1]}"` : "";

function renderExtra(
  this: RendererThis,
  extra: SectionExtra,
  marker: string,
  rangeAttr?: string,
): string {
  const content = extra.paragraphs
    .map((tokens) => this.parser.parseInline(tokens))
    .filter(Boolean)
    .join(" ");
  return `<p${rangeAttrHtml(rangeAttr, extra.range)}>[^${escapeHtml(extra.label)}]${
    content ? ` ${content}` : ""
  } <em>${marker}</em></p>`;
}

function renderFootnotes(this: RendererThis, token: Token, rangeAttr?: string): string {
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
      return `<li id="${footnoteEntryId(entry.number)}"${rangeAttrHtml(
        rangeAttr,
        entry.range,
      )}>${body}</li>`;
    })
    .join("");
  const unused = t.unused
    .map((entry) => renderExtra.call(this, entry, "unused", rangeAttr))
    .join("");
  const shadowed = t.shadowed
    .map((entry) => renderExtra.call(this, entry, "duplicate", rangeAttr))
    .join("");
  return `<section class="${FOOTNOTES_SECTION_CLASS}"><h2>Footnotes</h2>${
    entries ? `<ol>${entries}</ol>` : ""
  }${unused}${shadowed}</section>`;
}

/** Stops inline text right before `^[` (a reference's `[` already stops marked's own text rule),
 *  so no inline `start` callback has to rescan the remaining paragraph at every token. */
const inlineTextTokenizer = {
  inlineText(src: string): Tokens.Text | undefined {
    const proto = Object.getPrototypeOf(this) as {
      inlineText(src: string): Tokens.Text | undefined;
    };
    const token = proto.inlineText.call(this, src);
    if (!token || token.raw.length <= 1 || token.raw.length >= src.length) return token;
    if (!token.raw.endsWith("^") || src[token.raw.length] !== "[") return token;
    token.raw = token.raw.slice(0, -1);
    if (token.text.endsWith("^")) token.text = token.text.slice(0, -1);
    return token;
  },
};

export interface FootnoteMarkedOptions {
  /** Attribute name stamped on each generated entry with its source range as `#start-end`
   *  (the agent transcript's copy-on-select contract). Absent: no range attribute is emitted. */
  rangeAttr?: string;
}

/** `[^label]` references, `^[inline]` footnotes and `[^label]: …` definitions as marked tokens. */
export function createFootnoteMarkedExtension(
  options: FootnoteMarkedOptions = {},
): MarkedExtension {
  const sectionExtension: TokenizerAndRendererExtension = {
    name: "footnotes",
    renderer(this: RendererThis, token: Token) {
      return renderFootnotes.call(this, token, options.rangeAttr);
    },
  };
  return {
    extensions: [definitionExtension, footnoteExtension, sectionExtension],
    tokenizer: inlineTextTokenizer,
    hooks: {
      preprocess(markdown) {
        const opts = (this as unknown as { options?: object }).options;
        if (opts) footnoteSources.set(opts, normalizeSource(markdown));
        return markdown;
      },
      processAllTokens(this: unknown, tokens) {
        const opts = (this as { options?: object }).options;
        const source = opts ? footnoteSources.get(opts) : undefined;
        return appendFootnoteSection(tokens as Token[], source);
      },
    },
  };
}

export const footnoteMarkedExtension: MarkedExtension = createFootnoteMarkedExtension();

// -- numbering and the end section --------------------------------------------------------------

type FootnoteItemToken = FootnoteToken | FootnoteDefinitionToken;

function walkTokens(list: readonly Token[], visit: (token: Token) => boolean): void {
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
 *  caller passes the array `Lexer.lex` returned; `marked.parse` does it through the hook. When
 *  `source` is passed, each token's real source offsets are located (the model and the section's
 *  copy ranges need them). Returns the same array. Idempotent. */
export function appendFootnoteSection(tokens: Token[], source?: string): Token[] {
  if (tokens.some((token) => token.type === "footnotes")) return tokens;
  const items: FootnoteItem[] = [];
  const tokenByItem = new Map<FootnoteItem, FootnoteItemToken>();
  const text = source === undefined ? undefined : normalizeSource(source);
  let searchAt = 0;
  let fallbackPos = 0;

  const findStart = (raw: string, kind: "footnote" | "footnote-definition"): number => {
    if (text === undefined) return -1;
    const firstLine = raw.split("\n", 1)[0]!;
    let from = searchAt;
    while (from <= text.length) {
      const idx = text.indexOf(firstLine, from);
      if (idx < 0) return -1;
      let valid = true;
      if (kind === "footnote-definition") {
        const lineStart = text.lastIndexOf("\n", idx - 1) + 1;
        valid = /^(?: {0,3}> ?)*$/.test(text.slice(lineStart, idx));
      } else {
        if (text[idx - 1] === "\\") valid = false;
        if (raw.startsWith("[^") && text[idx - 1] === "[") valid = false;
      }
      if (valid) return idx;
      from = idx + 1;
    }
    return -1;
  };

  // Maps an offset inside a token's `raw` to its offset in the source. A blockquote's token raw
  // has its `> ` prefixes stripped on continuation lines, so align those lines when needed.
  const mapRaw = (idx: number, raw: string, offset: number): number => {
    if (text === undefined) return idx + offset;
    if (text.startsWith(raw, idx)) return idx + offset;
    const rawLines = raw.split("\n");
    const starts = [idx];
    let srcPos = idx + rawLines[0]!.length;
    for (let i = 1; i < rawLines.length; i++) {
      const nl = text.indexOf("\n", srcPos);
      srcPos = nl < 0 ? text.length : nl + 1;
      const line = rawLines[i]!;
      const found = line === "" ? srcPos : text.indexOf(line, srcPos);
      if (found >= 0) srcPos = found;
      starts.push(srcPos);
      srcPos += line.length;
    }
    let line = 0;
    let rem = offset;
    while (line < rawLines.length - 1 && rem > rawLines[line]!.length) {
      rem -= rawLines[line]!.length + 1;
      line++;
    }
    return starts[line]! + rem;
  };

  const locate = (
    raw: string,
    kind: "footnote" | "footnote-definition",
  ): { from: number; to: number; at: (offset: number) => number } => {
    const idx = findStart(raw, kind);
    if (idx >= 0) {
      const to = mapRaw(idx, raw, raw.length);
      searchAt = to;
      return { from: idx, to, at: (offset) => mapRaw(idx, raw, offset) };
    }
    const from = fallbackPos;
    fallbackPos += raw.length;
    return { from, to: fallbackPos, at: (offset) => from + offset };
  };

  walkTokens(tokens, (token) => {
    if (token.type === "footnotes") return false;
    if (token.type === "footnote") {
      const t = token as FootnoteToken;
      const { from, to } = locate(t.raw, "footnote");
      const item: FootnoteItem =
        t.kind === "reference"
          ? { kind: "reference", label: t.label!, from, to }
          : { kind: "inline", from, to, contentFrom: from + 2, contentTo: to - 1 };
      items.push(item);
      tokenByItem.set(item, t);
      return false;
    }
    if (token.type === "footnote-definition") {
      const t = token as FootnoteDefinitionToken;
      if (t.parseParagraphs) {
        t.paragraphs = t.parseParagraphs();
        t.parseParagraphs = undefined;
      }
      const { from, to, at } = locate(t.raw, "footnote-definition");
      const contentFrom = at(t.contentFrom ?? 0);
      const item: FootnoteItem = {
        kind: "definition",
        label: t.label,
        from,
        to,
        contentFrom,
        contentTo: Math.max(contentFrom, at(t.contentTo ?? t.raw.length)),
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
      range: [definition.from, definition.to],
    }));

  if (model.entries.length > 0 || model.unused.length > 0 || model.shadowed.length > 0) {
    const entries: SectionEntry[] = model.entries.map((entry) => {
      const multiple = entry.refs.length > 1;
      return {
        number: entry.number,
        paragraphs: paragraphsOfItem(entry.source),
        range: [entry.source.contentFrom, entry.source.contentTo],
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

/** Conservative test for choosing the footnote-enabled lexer: any `[^` or `^[` in the source may
 *  be footnote syntax. */
export function mayContainFootnotes(text: string): boolean {
  return text.includes("[^") || text.includes("^[");
}

/** Whether any footnote reference, inline footnote or definition token survived lexing. The agent
 *  block cache keys on this, not on raw source text: `[^a-z]` inside code stays cacheable. */
export function hasFootnoteTokens(tokens: readonly Token[]): boolean {
  let found = false;
  walkTokens(tokens, (token) => {
    if (found) return false;
    if (token.type === "footnote" || token.type === "footnote-definition") {
      found = true;
      return false;
    }
    return token.type !== "footnotes";
  });
  return found;
}
