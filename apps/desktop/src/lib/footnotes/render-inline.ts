// Footnote text as DOM, built from the editor's own parse (ADR 2026-12-07): the hover card and the
// Footnotes section show what the note says, links and math included, with no second Markdown
// engine. It walks the definition's (or inline footnote's) Lezer nodes and writes elements and text
// nodes; note text never reaches `innerHTML` (KaTeX writes its own DOM). A link is only marked up
// here (class, `data-` target, the same markers as the editor's own rendered links): the surface
// that shows it binds the click through `lib/link-activation.ts`.
import { syntaxTree } from "@codemirror/language";
import type { EditorState } from "@codemirror/state";
import type { SyntaxNode } from "@lezer/common";
import { katexLibrary } from "@/components/editor-area/katex-loader";
import { wikiLinkElement } from "@/components/editor-area/wiki-link-extension";
import { editorNotePath } from "@/lib/editor-views";
import { RENDERED_LINK_CLASS, TAG_PILL_CLASS } from "@/lib/link-dom";
import { decodeMarkdownEntity } from "@/lib/markdown-entity";
import { normalizeMarkdownDestination } from "@/lib/paths";
import { scanLineTags } from "@/lib/tags";
import { FOOTNOTE_MATH_CLASS, FOOTNOTE_RAW_CLASS, FOOTNOTE_TEXT_CLASS } from "./dom";
import { matchWikiLinkAtStart, wikiLinkScanner } from "@/lib/wiki-links";
import type { DefinitionItem, InlineItem } from "./model";

export interface RenderContext {
  /** The state whose tree and text the item's ranges belong to. */
  state: EditorState;
  /** True once what asked for the DOM is gone: a late math render is dropped. */
  isDisposed?: () => boolean;
  /** Where the note icons of wiki links stop being watched: whoever shows the DOM calls these
   *  when it drops it (a widget's `destroy`, a tooltip's). Without it a link shows no icon. */
  disposers?: (() => void)[];
  /** Something painted after the first render (math) and may have changed the height. */
  onLayout?: () => void;
}

type Parent = HTMLElement;
type Handler = (ctx: RenderContext, node: SyntaxNode, out: Parent) => void;

// Nodes that only carry syntax: their wrapper renders what is between them.
const MARKS = new Set([
  "EmphasisMark",
  "StrikethroughMark",
  "CodeMark",
  "LinkMark",
  "QuoteMark",
  "FootnoteMark",
  "FootnoteLabel",
  "EscapeMark",
  "HeaderMark",
  "ListMark",
  "TaskMarker",
]);

const text = (ctx: RenderContext, from: number, to: number) => ctx.state.sliceDoc(from, to);

// -- text with the things the tree does not name (wiki links, tags) --------------------------------

function tagEl(tag: string, shown: string): HTMLElement {
  const el = document.createElement("span");
  el.className = TAG_PILL_CLASS;
  el.dataset.tag = tag;
  el.textContent = shown;
  return el;
}

function wikiLinkEl(ctx: RenderContext, raw: string): HTMLElement {
  const { el, dispose } = wikiLinkElement(raw, ctx.state.facet(editorNotePath)() || null);
  if (ctx.disposers) ctx.disposers.push(dispose);
  else dispose();
  return el;
}

function appendTags(out: Parent, plain: string) {
  let at = 0;
  for (const tag of scanLineTags(plain)) {
    if (tag.from > at) out.append(plain.slice(at, tag.from));
    out.append(tagEl(tag.tag, plain.slice(tag.from, tag.to)));
    at = tag.to;
  }
  if (at < plain.length) out.append(plain.slice(at));
}

/** Plain text between nodes: a soft line break is a space, `[[wiki links]]` and `#tags` are pills. */
function appendText(ctx: RenderContext, out: Parent, raw: string) {
  const flat = raw.replace(/[ \t]*\r?\n[ \t]*/g, " ");
  let at = 0;
  for (const m of flat.matchAll(wikiLinkScanner())) {
    appendTags(out, flat.slice(at, m.index));
    out.append(wikiLinkEl(ctx, m[2]!));
    at = m.index + m[0].length;
  }
  appendTags(out, flat.slice(at));
}

// -- nodes ---------------------------------------------------------------------------------------

function renderChildren(
  ctx: RenderContext,
  node: SyntaxNode,
  from: number,
  to: number,
  out: Parent,
) {
  let pos = from;
  for (let child = node.firstChild; child; child = child.nextSibling) {
    if (child.to <= pos) continue;
    if (child.from >= to) break;
    if (child.from > pos) appendText(ctx, out, text(ctx, pos, child.from));
    if (!MARKS.has(child.name)) renderNode(ctx, child, out);
    pos = Math.max(pos, child.to);
  }
  if (pos < to) appendText(ctx, out, text(ctx, pos, to));
}

/** The text of `node` without its own first and last mark (`**bold**` -> `bold`). */
function renderInside(ctx: RenderContext, node: SyntaxNode, out: Parent) {
  const first = node.firstChild;
  const last = node.lastChild;
  const from = first && MARKS.has(first.name) ? first.to : node.from;
  const to = last && last !== first && MARKS.has(last.name) ? last.from : node.to;
  renderChildren(ctx, node, from, to, out);
}

const wrap =
  (tag: string): Handler =>
  (ctx, node, out) => {
    const el = document.createElement(tag);
    renderInside(ctx, node, el);
    out.append(el);
  };

function linkEl(href: string): HTMLElement {
  const el = document.createElement("span");
  el.className = RENDERED_LINK_CLASS;
  el.dataset.href = href;
  return el;
}

function renderMathInto(ctx: RenderContext, el: HTMLElement, formula: string) {
  const paint = (katex: NonNullable<ReturnType<typeof katexLibrary.loaded>>) => {
    try {
      katex.render(formula, el, { displayMode: false, throwOnError: false, output: "html" });
    } catch (error) {
      el.textContent = `$${formula}$`;
      el.classList.add("cm-math-error");
      el.title = error instanceof Error ? error.message : String(error);
    }
  };
  const katex = katexLibrary.loaded();
  if (katex) return paint(katex);
  // KaTeX loads on the first formula of the session: show the source until it is in.
  el.classList.add("cm-math-pending");
  el.textContent = `$${formula}$`;
  void katexLibrary.load().then(
    (lib) => {
      if (ctx.isDisposed?.()) return;
      el.classList.remove("cm-math-pending");
      el.textContent = "";
      paint(lib);
      ctx.onLayout?.();
    },
    () => undefined, // the loader logged it; the source stays
  );
}

const HANDLERS: Record<string, Handler> = {
  Emphasis: wrap("em"),
  StrongEmphasis: wrap("strong"),
  Strikethrough: wrap("s"),
  InlineCode: (ctx, node, out) => {
    // Verbatim: no link, tag or wiki link inside code.
    const marks = node.getChildren("CodeMark");
    const el = document.createElement("code");
    el.textContent = text(ctx, marks[0]?.to ?? node.from, marks[marks.length - 1]?.from ?? node.to);
    out.append(el);
  },
  Escape: (ctx, node, out) => out.append(text(ctx, node.from + 1, node.to)),
  Entity: (ctx, node, out) => out.append(decodeMarkdownEntity(text(ctx, node.from, node.to))),
  HardBreak: (_ctx, _node, out) => out.append(document.createElement("br")),
  Math: (ctx, node, out) => {
    const formula = node.getChild("MathFormula");
    const el = document.createElement("span");
    el.className = FOOTNOTE_MATH_CLASS;
    renderMathInto(ctx, el, formula ? text(ctx, formula.from, formula.to) : "");
    out.append(el);
  },
  Link: (ctx, node, out) => {
    const source = text(ctx, node.from, node.to);
    const wiki = matchWikiLinkAtStart(source);
    if (wiki && wiki.raw.length === source.length) return out.append(wikiLinkEl(ctx, wiki.inner));
    const url = node.getChild("URL");
    if (!url) return out.append(source); // `[x]`: a shortcut reference, plain text
    const el = linkEl(normalizeMarkdownDestination(text(ctx, url.from, url.to)));
    const marks = node.getChildren("LinkMark");
    const from = marks[0]?.to ?? node.from;
    const to = marks[1]?.from ?? url.from;
    renderChildren(ctx, node, from, to, el);
    out.append(el);
  },
  Autolink: (ctx, node, out) => {
    const url = node.getChild("URL");
    if (!url) return out.append(text(ctx, node.from, node.to));
    const shown = text(ctx, url.from, url.to);
    const el = linkEl(normalizeMarkdownDestination(shown));
    el.textContent = shown;
    out.append(el);
  },
  URL: (ctx, node, out) => {
    const shown = text(ctx, node.from, node.to);
    const el = linkEl(normalizeMarkdownDestination(shown));
    el.textContent = shown;
    out.append(el);
  },
  // An image is its description here: no file is loaded for a footnote.
  Image: (ctx, node, out) => {
    const marks = node.getChildren("LinkMark");
    const from = marks[0]?.to ?? node.from;
    const to = marks[1]?.from ?? node.to;
    out.append(text(ctx, from, to));
  },
};

function renderNode(ctx: RenderContext, node: SyntaxNode, out: Parent) {
  const handler = HANDLERS[node.name];
  // What has no handler (an emoji code, an HTML tag, a nested footnote) shows as written.
  if (handler) handler(ctx, node, out);
  else out.append(text(ctx, node.from, node.to));
}

// -- items ---------------------------------------------------------------------------------------

function nodeAt(state: EditorState, from: number, name: string): SyntaxNode | null {
  for (
    let node: SyntaxNode | null = syntaxTree(state).resolveInner(from, 1);
    node;
    node = node.parent
  ) {
    if (node.name === name) return node;
  }
  return null;
}

function paragraphEl(ctx: RenderContext, node: SyntaxNode): HTMLElement {
  const p = document.createElement("p");
  if (node.name === "Paragraph") renderChildren(ctx, node, node.from, node.to, p);
  else {
    // A list, a code block, a quote: shown as its text, never reinterpreted.
    p.className = FOOTNOTE_RAW_CLASS;
    p.textContent = text(ctx, node.from, node.to);
  }
  return p;
}

/** The rendered text of a definition (a `<p>` per paragraph) or an inline footnote (one `<p>`),
 *  inside a `.cm-footnote-text` box. An empty footnote gives an empty box. */
export function renderFootnoteText(
  ctx: RenderContext,
  item: DefinitionItem | InlineItem,
): HTMLElement {
  const box = document.createElement("div");
  box.className = FOOTNOTE_TEXT_CLASS;
  if (item.kind === "inline") {
    const node = nodeAt(ctx.state, item.from, "InlineFootnote");
    const p = document.createElement("p");
    if (node) renderChildren(ctx, node, item.contentFrom, item.contentTo, p);
    box.append(p);
    return box;
  }
  const node = nodeAt(ctx.state, item.from, "FootnoteDefinition");
  if (!node) return box;
  for (let child = node.firstChild; child; child = child.nextSibling) {
    if (child.name === "FootnoteMark" || child.name === "FootnoteLabel") continue;
    box.append(paragraphEl(ctx, child));
  }
  return box;
}
