// Inline markdown of a table cell, parsed with the editor's own lezer config and turned into safe
// DOM (no raw HTML ever): bold, italic, code, strikethrough, links, wiki links, entities, emoji.
import type { SyntaxNode } from "@lezer/common";
import {
  GFM,
  parser as markdownParser,
  type InlineContext,
  type MarkdownConfig,
} from "@lezer/markdown";
import * as emoji from "node-emoji";
import { prosemarkMarkdownSyntaxExtensions } from "@/lib/prosemark-core/main";
import { decodeMarkdownEntity } from "@/lib/markdown-entity";
import { parseWikiLink } from "@/lib/wiki-links";
import { RENDERED_LINK_CLASS, WIKI_LINK_CLASS } from "@/lib/link-dom";

export type TableCellInlineNode =
  | { type: "text"; text: string }
  | { type: "break" }
  | {
      type: "element";
      tag: "strong" | "em" | "code" | "s" | "span";
      className?: string;
      href?: string;
      wikiTarget?: string;
      children: TableCellInlineNode[];
    };

// The renderer's own tree: a text node also says where each of its UTF-16 units comes from in the
// markdown source (`offsets[i]` for `text[i]`), so a point in the rendered cell maps back to the
// source the cell turns into when it is edited. Syntax the preview hides has no unit, so the map
// skips it; text the preview rewrites (an entity, `--`, `:emoji:`) points at where it starts.
type SourcedNode =
  | { type: "text"; text: string; offsets: number[] }
  | { type: "break" }
  | {
      type: "element";
      tag: "strong" | "em" | "code" | "s" | "span";
      className?: string;
      href?: string;
      wikiTarget?: string;
      children: SourcedNode[];
    };

const tableCellWikiLinkMarkdownSyntaxExtension: MarkdownConfig = {
  defineNodes: ["WikiLink", "WikiLinkMark"],
  parseInline: [
    {
      name: "WikiLink",
      before: "Link",
      parse: (cx: InlineContext, next: number, pos: number): number => {
        if (next !== 91 /* [ */ || cx.char(pos + 1) !== 91 /* [ */) return -1;

        for (let end = pos + 2; end < cx.end - 1; end++) {
          if (cx.char(end) === 92 /* \ */) {
            end++;
            continue;
          }
          if (cx.char(end) !== 93 /* ] */ || cx.char(end + 1) !== 93 /* ] */) continue;

          return cx.addElement(
            cx.elt("WikiLink", pos, end + 2, [
              cx.elt("WikiLinkMark", pos, pos + 2),
              cx.elt("WikiLinkMark", end, end + 2),
            ]),
          );
        }

        return -1;
      },
    },
  ],
};

const tableCellMarkdownParser = markdownParser.configure([
  GFM,
  prosemarkMarkdownSyntaxExtensions,
  tableCellWikiLinkMarkdownSyntaxExtension,
]);
const defaultHiddenMarkdownMarks = new Set([
  "CodeMark",
  "EmphasisMark",
  "EscapeMark",
  "LinkMark",
  "StrikethroughMark",
]);
const linkHiddenMarkdownNodes = new Set([
  ...defaultHiddenMarkdownMarks,
  "LinkLabel",
  "LinkTitle",
  "URL",
]);

/** Offsets `from`, `from + 1`, ... for `length` units: text the preview shows as it is written. */
function run(from: number, length: number): number[] {
  return Array.from({ length }, (_, i) => from + i);
}

/** `text` that stands for the source starting at `from`: every unit maps to the same place. */
function textAt(text: string, from: number): SourcedNode {
  return { type: "text", text, offsets: Array.from({ length: text.length }, () => from) };
}

function pushText(nodes: SourcedNode[], text: string, offsets: number[]) {
  if (!text) return;
  const last = nodes[nodes.length - 1];
  if (last?.type === "text") {
    last.text += text;
    // A loop, not `push(...offsets)`: a long run would exceed the engine's argument limit.
    for (const offset of offsets) last.offsets.push(offset);
    return;
  }
  nodes.push({ type: "text", text, offsets });
}

function pushNodes(nodes: SourcedNode[], next: SourcedNode[]) {
  for (const node of next) {
    if (node.type === "text") {
      pushText(nodes, node.text, node.offsets);
    } else {
      nodes.push(node);
    }
  }
}

function renderMarkdownChildren(
  markdown: string,
  node: SyntaxNode,
  hiddenNames = defaultHiddenMarkdownMarks,
): SourcedNode[] {
  const nodes: SourcedNode[] = [];
  let pos = node.from;
  const literal = (from: number, to: number) =>
    pushText(nodes, markdown.slice(from, to), run(from, to - from));

  for (let child = node.firstChild; child; child = child.nextSibling) {
    if (child.from > pos) literal(pos, child.from);
    if (!hiddenNames.has(child.name)) {
      pushNodes(nodes, renderMarkdownNode(markdown, child));
    }
    pos = child.to;
  }

  if (node.to > pos) literal(pos, node.to);

  return nodes;
}

function markdownElement(
  tag: Extract<TableCellInlineNode, { type: "element" }>["tag"],
  children: SourcedNode[],
  options: { className?: string; href?: string; wikiTarget?: string } = {},
): SourcedNode[] {
  return [{ type: "element", tag, children, ...options }];
}

function linkHref(markdown: string, node: SyntaxNode): string | undefined {
  const url = node.getChild("URL");
  if (!url) return undefined;
  return markdown.slice(url.from, url.to).trim();
}

function renderLink(markdown: string, node: SyntaxNode): SourcedNode[] {
  const children = renderMarkdownChildren(markdown, node, linkHiddenMarkdownNodes);
  const href = linkHref(markdown, node);
  if (children.length === 0 && href) {
    const url = node.getChild("URL");
    pushNodes(children, [textAt(href, url ? url.from : node.from)]);
  }
  return markdownElement("span", children, { className: RENDERED_LINK_CLASS, href });
}

/** The source text of `node` as a rendered text node (it is shown as written). */
function literalNode(markdown: string, node: SyntaxNode): SourcedNode {
  return {
    type: "text",
    text: markdown.slice(node.from, node.to),
    offsets: run(node.from, node.to - node.from),
  };
}

function renderMarkdownNode(markdown: string, node: SyntaxNode): SourcedNode[] {
  switch (node.name) {
    case "Document":
    case "Paragraph":
      return renderMarkdownChildren(markdown, node);
    case "StrongEmphasis":
      return markdownElement("strong", renderMarkdownChildren(markdown, node));
    case "Emphasis":
      return markdownElement("em", renderMarkdownChildren(markdown, node));
    case "Strikethrough":
      return markdownElement("s", renderMarkdownChildren(markdown, node));
    case "InlineCode":
      return markdownElement("code", renderMarkdownChildren(markdown, node), {
        className: "cm-inline-code",
      });
    case "Link":
    case "Autolink":
      return renderLink(markdown, node);
    case "WikiLink": {
      const rawTarget = markdown.slice(node.from + 2, node.to - 2);
      const display = parseWikiLink(rawTarget).displayText;
      // The shown text is usually the tail of what was written (`[[note|alias]]` shows `alias`).
      const at = rawTarget.lastIndexOf(display);
      const text: SourcedNode =
        at >= 0
          ? { type: "text", text: display, offsets: run(node.from + 2 + at, display.length) }
          : textAt(display, node.from + 2);
      return markdownElement("span", [text], {
        className: WIKI_LINK_CLASS,
        wikiTarget: rawTarget,
      });
    }
    case "URL":
      return markdownElement("span", [literalNode(markdown, node)], {
        className: RENDERED_LINK_CLASS,
        href: markdown.slice(node.from, node.to),
      });
    case "Image": {
      const alt = renderMarkdownChildren(markdown, node, linkHiddenMarkdownNodes);
      return alt.length > 0 ? alt : [literalNode(markdown, node)];
    }
    case "Escape":
      return [
        {
          type: "text",
          text: markdown.slice(node.from + 1, node.to),
          offsets: run(node.from + 1, node.to - node.from - 1),
        },
      ];
    case "Entity": {
      const raw = markdown.slice(node.from, node.to);
      const decoded = decodeMarkdownEntity(raw);
      // an unknown entity stays literal: each of its characters keeps its own source offset
      return decoded === raw ? [literalNode(markdown, node)] : [textAt(decoded, node.from)];
    }
    case "HardBreak":
      return [{ type: "break" }];
    case "Dash": {
      const dashCount = node.to - node.from;
      if (dashCount === 2) return [textAt("\u2013", node.from)];
      if (dashCount === 3) return [textAt("\u2014", node.from)];
      return [literalNode(markdown, node)];
    }
    case "Emoji": {
      const emojiName = markdown.slice(node.from + 1, node.to - 1);
      const shown = emoji.get(emojiName);
      return [shown ? textAt(shown, node.from) : literalNode(markdown, node)];
    }
    default:
      if (node.firstChild) return renderMarkdownChildren(markdown, node);
      return [literalNode(markdown, node)];
  }
}

function sourcedCellNodes(markdown: string): SourcedNode[] {
  return renderMarkdownNode(markdown, tableCellMarkdownParser.parse(markdown).topNode);
}

function withoutOffsets(nodes: SourcedNode[]): TableCellInlineNode[] {
  return nodes.map((node): TableCellInlineNode => {
    if (node.type === "text") return { type: "text", text: node.text };
    if (node.type === "break") return node;
    return { ...node, children: withoutOffsets(node.children) };
  });
}

export function parseTableCellInlineMarkdown(markdown: string): TableCellInlineNode[] {
  return withoutOffsets(sourcedCellNodes(markdown));
}

/**
 * Where, in `markdown`, a caret placed at `renderedOffset` characters into the rendered cell
 * (`textContent` of what `setCellMarkdownContent` builds) belongs once the cell shows its source:
 * hidden syntax (`**`, link targets, the escaping backslash) takes no rendered character, so the
 * two offsets differ. At or past the end of the text it is the end of the source.
 */
export function sourceOffsetForRendered(markdown: string, renderedOffset: number): number {
  let remaining = Math.max(0, renderedOffset);
  const find = (nodes: SourcedNode[]): number | null => {
    for (const node of nodes) {
      if (node.type === "text") {
        if (remaining < node.text.length) return node.offsets[remaining];
        remaining -= node.text.length;
      } else if (node.type === "element") {
        const found = find(node.children);
        if (found !== null) return found;
      }
    }
    return null;
  };
  return find(sourcedCellNodes(markdown)) ?? markdown.length;
}

function appendInlineMarkdownNodes(parent: HTMLElement, nodes: TableCellInlineNode[]) {
  for (const node of nodes) {
    if (node.type === "text") {
      parent.appendChild(document.createTextNode(node.text));
      continue;
    }
    if (node.type === "break") {
      parent.appendChild(document.createElement("br"));
      continue;
    }

    const child = document.createElement(node.tag);
    if (node.className) child.className = node.className;
    if (node.href) child.dataset.href = node.href;
    if (node.wikiTarget) child.dataset.wikiTarget = node.wikiTarget;
    appendInlineMarkdownNodes(child, node.children);
    parent.appendChild(child);
  }
}

export function setCellMarkdownContent(cell: HTMLElement, markdown: string) {
  cell.replaceChildren();
  appendInlineMarkdownNodes(cell, parseTableCellInlineMarkdown(markdown));
}
