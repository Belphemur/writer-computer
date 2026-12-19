/**
 * Assistant text -> sanitised HTML. The same pieces the plugin host and the README renderer use
 * (marked, then the shared strict DOMPurify allowlist in `lib/safe-html.ts`); the input is
 * untrusted model output. `[[wikilinks]]` become `#wikilink:<target>` anchors that the pane
 * resolves through the vault index on click; `http(s)`/`mailto` links open in the system browser.
 */
import { Lexer, Marked, Parser, type MarkedOptions, type Token } from "marked";
import { externalOrAnchorUriRegExp } from "@/lib/external-url";
import {
  appendFootnoteSection,
  createFootnoteMarkedExtension,
  hasFootnoteTokens,
  mayContainFootnotes,
  withFootnoteSource,
} from "@/lib/footnotes/marked-extension";
import { FOOTNOTE_CLASSES, FOOTNOTE_ID, SAFE_ATTR, SAFE_TAGS, sanitizeHtml } from "@/lib/safe-html";
import { matchWikiLinkAtStart, parseWikiLink } from "@/lib/wiki-links";

const MAX_CHARS = 200_000;
const URI_REGEXP = externalOrAnchorUriRegExp();
export const WIKILINK_PREFIX = "#wikilink:";

const escapeAttr = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const escapeText = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** Where a rendered block came from: `data-md="start-end"`, character offsets in the
 *  source (`sourceOffset` maps them when the rendered text was a transformed copy of it). The
 *  selection copy reads them to give back the exact Markdown of the blocks a selection covers. */
export const MD_RANGE_ATTR = "data-md";
// The value is `#start-end`: the sanitiser only lets a value through that matches the URI
// allowlist (which accepts `#...`), whatever the attribute is.
export const mdRange = (start: number, end: number) => `#${start}-${end}`;
export const parseMdRange = (value: string): [number, number] =>
  value.slice(1).split("-").map(Number) as [number, number];

/** One Marked instance with the agent renderer and wikilink extension; the footnote-enabled one
 *  also carries the shared footnotes extension (with source ranges for selection copy). The plain
 *  instance costs nothing on the common reply without footnote syntax: no block/inline start scan. */
function agentMarked(withFootnotes: boolean): Marked {
  const instance = new Marked({
    gfm: true,
    breaks: false,
    renderer: {
      // Raw HTML in model output is escaped, never passed through.
      html: ({ text }: { text: string }) => escapeText(text),
      checkbox: ({ checked }: { checked: boolean }) => (checked ? "☑ " : "☐ "),
      image: ({ text }: { text: string }) => escapeText(text),
    },
    extensions: [
      {
        name: "wikilink",
        level: "inline",
        start: (src: string) => src.indexOf("[["),
        tokenizer(src: string) {
          // The target keeps its `#heading`: the pane opens it like the editor's link does.
          const m = matchWikiLinkAtStart(src);
          if (!m) return undefined;
          const { target, alias } = parseWikiLink(m.inner);
          return { type: "wikilink", raw: m.raw, target, label: alias ?? target };
        },
        renderer(token) {
          const t = token as unknown as { target: string; label: string };
          return `<a href="${WIKILINK_PREFIX}${escapeAttr(encodeURIComponent(t.target))}">${escapeText(t.label)}</a>`;
        },
      },
    ],
  });
  if (withFootnotes) instance.use(createFootnoteMarkedExtension({ rangeAttr: MD_RANGE_ATTR }));
  return instance;
}

const markedPlain = agentMarked(false);
const markedWithFootnotes = agentMarked(true);

function hook(node: Element) {
  if (node.tagName === "A") {
    node.setAttribute("rel", "noopener noreferrer nofollow");
    node.removeAttribute("target");
  } else {
    node.removeAttribute("href");
  }
  if (node.tagName === "IMG") node.remove();
}

const TABLE_CLASS = "agent-md-table";

/** A top-level block a selection is copied from as text, never aligned to its source: a code
 *  block and a table (drawn inside its scrolling box). */
export const isOpaqueBlock = (el: Element): boolean =>
  el.tagName === "PRE" || el.classList.contains(TABLE_CLASS);

/** Finished top-level blocks keep their sanitised HTML across passes and remounts, keyed by
 *  `(breaks, start offset, raw)`: the output depends on nothing else (a document with reference
 *  link definitions skips it, there a block's HTML depends on text after it). Only a token that a
 *  later token follows is stored: the last one is still growing while text streams, and every pass
 *  would add a near-copy. Bounded by the characters held (keys and HTML), least recently used
 *  out first. Only sanitised output is stored. */
const BLOCK_CACHE_CHARS = 4_000_000;
const blockCache = new Map<string, string>();
let blockCacheChars = 0;
let blockCacheHits = 0;

function cachedBlock(key: string, render: () => string, store: boolean): string {
  const hit = blockCache.get(key);
  if (hit !== undefined) {
    blockCacheHits++;
    blockCache.delete(key);
    blockCache.set(key, hit);
    return hit;
  }
  const html = render();
  if (!store) return html;
  blockCache.set(key, html);
  blockCacheChars += key.length + html.length;
  for (const [k, v] of blockCache) {
    if (blockCacheChars <= BLOCK_CACHE_CHARS || k === key) break;
    blockCache.delete(k);
    blockCacheChars -= k.length + v.length;
  }
  return html;
}

/** What the block cache holds (entries and characters), and a way to empty it: tests only. */
export const markdownBlockCache = {
  stats: () => ({ entries: blockCache.size, chars: blockCacheChars, hits: blockCacheHits }),
  reset() {
    blockCache.clear();
    blockCacheChars = 0;
    blockCacheHits = 0;
  },
};

const sanitizeBlock = (html: string) =>
  sanitizeHtml(
    html,
    {
      tags: SAFE_TAGS,
      attrs: [...SAFE_ATTR.filter((a) => a !== "target"), MD_RANGE_ATTR],
      uriRegexp: URI_REGEXP,
      allowedClasses: FOOTNOTE_CLASSES,
      allowedIds: FOOTNOTE_ID,
    },
    hook,
  );

/** The sanitised HTML of one top-level token, stamped with its source range. A table sits in a
 *  scrolling wrapper (our markup, added after the sanitiser: it allows no `class`). */
function renderToken(token: Token, options: MarkedOptions, range: string): string {
  const out = Parser.parse([token], options);
  if (token.type === "space") return out;
  // Generated blocks (the Footnotes section) have no source range to stamp.
  if (!token.raw) return sanitizeBlock(out);
  if (token.type === "table")
    return `<div class="${TABLE_CLASS}" ${MD_RANGE_ATTR}="${range}">${sanitizeBlock(out)}</div>`;
  return sanitizeBlock(out.replace(/^<([a-z][a-z0-9]*)/, `<$1 ${MD_RANGE_ATTR}="${range}"`));
}

/** `breaks`: a single newline is a line break (the user's own messages, typed in a composer where
 *  Shift+Enter means "next line"); assistant text keeps CommonMark's soft breaks. Returns one
 *  sanitised HTML string per top-level block (whitespace between blocks rides with the one before
 *  it): the live message keeps a finished block's node and replaces only the last. */
export function renderAgentMarkdownBlocks(
  markdown: string,
  opts: { breaks?: boolean; sourceOffset?: (offset: number) => number } = {},
): string[] {
  const source = markdown.length > MAX_CHARS ? markdown.slice(0, MAX_CHARS) : markdown;
  const breaks = opts.breaks ?? false;
  const map = opts.sourceOffset ?? ((n: number) => n);
  const withFootnotes = mayContainFootnotes(source);
  const instance = withFootnotes ? markedWithFootnotes : markedPlain;
  // the static lexer and parser take the instance's options (renderer, extensions) explicitly
  const options = { ...instance.defaults, breaks, async: false as const };
  if (withFootnotes) withFootnoteSource(options, source);
  const tokens = Lexer.lex(source, options);
  if (withFootnotes) appendFootnoteSection(tokens, source);
  // A definition that arrives later (while the reply streams) changes the numbers and the section
  // above it, so a document with any real footnote token renders every block fresh; literal
  // footnote-like text in code (regex `[^a-z]`, `^[a-z]+$`) has no such token and stays cacheable.
  const cacheable =
    !opts.sourceOffset &&
    Object.keys(tokens.links).length === 0 &&
    !(withFootnotes && hasFootnoteTokens(tokens));
  // one pass per top-level token (the same output as one pass over all) to stamp its range
  const blocks: string[] = [];
  let pos = 0;
  // the last token that is not whitespace: it may still grow, so it is not stored
  let lastSolid = tokens.length - 1;
  while (lastSolid >= 0 && tokens[lastSolid]!.type === "space") lastSolid--;
  for (const [index, token] of tokens.entries()) {
    const start = pos;
    const range = mdRange(map(start), map(start + token.raw.trimEnd().length));
    pos += token.raw.length;
    const html = cacheable
      ? cachedBlock(
          `${breaks ? 1 : 0}|${start}|${token.raw}`,
          () => renderToken(token, options, range),
          index < lastSolid && token.type !== "space",
        )
      : renderToken(token, options, range);
    if (token.type === "space" && blocks.length > 0) blocks[blocks.length - 1] += html;
    else blocks.push(html);
  }
  if (pos !== source.length)
    return [sanitizeBlock(instance.parse(source, { async: false, breaks }) as string)];
  return blocks;
}

export function renderAgentMarkdown(
  markdown: string,
  opts: { breaks?: boolean; sourceOffset?: (offset: number) => number } = {},
): string {
  return renderAgentMarkdownBlocks(markdown, opts).join("");
}

/** `[[Note]]` target from an anchor href, or null for any other link. */
export function wikilinkTarget(href: string | null): string | null {
  if (!href?.startsWith(WIKILINK_PREFIX)) return null;
  try {
    return decodeURIComponent(href.slice(WIKILINK_PREFIX.length));
  } catch {
    return null;
  }
}
