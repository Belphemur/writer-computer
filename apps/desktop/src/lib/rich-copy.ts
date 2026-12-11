/**
 * A note's Markdown as rich text for the clipboard ("Copy as rich text" in the editor's menu):
 * HTML that a mail client, a doc or a chat renders, with the Markdown itself as the plain-text
 * fallback. Obsidian's own syntax becomes what it reads as: `[[target|alias]]` its label,
 * `![[embed]]` its name, `==mark==` a highlight, `%%comment%%` nothing, a callout a quote with its
 * title in bold. Front matter is left out. The result goes through the shared strict sanitiser,
 * and only external links (the shared scheme list) and web images survive: vault paths mean
 * nothing elsewhere.
 */
import { Marked } from "marked";
import { writeHtml } from "@tauri-apps/plugin-clipboard-manager";
import { externalOrAnchorUriRegExp, externalSchemeOf, isExternalHref } from "@/lib/external-url";
import { SAFE_ATTR, SAFE_TAGS, sanitizeHtml } from "@/lib/safe-html";
import { matchWikiLinkAtStart, parseWikiLink } from "@/lib/wiki-links";

const escapeText = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

const URI_REGEXP = externalOrAnchorUriRegExp();

const marked = new Marked({
  gfm: true,
  breaks: false,
  renderer: {
    checkbox: ({ checked }: { checked: boolean }): string => (checked ? "☑ " : "☐ "),
  },
  extensions: [
    {
      name: "wikilink",
      level: "inline",
      start: (src: string) => {
        // an embed's `!` belongs to the token
        const at = src.indexOf("[[");
        return at > 0 && src[at - 1] === "!" ? at - 1 : at;
      },
      tokenizer(src: string) {
        const m = matchWikiLinkAtStart(src);
        if (!m) return undefined;
        const { target, alias } = parseWikiLink(m.inner);
        return { type: "wikilink", raw: m.raw, label: alias ?? target };
      },
      renderer(token) {
        return escapeText((token as unknown as { label: string }).label);
      },
    },
    {
      name: "highlight",
      level: "inline",
      start: (src: string) => src.indexOf("=="),
      tokenizer(src: string) {
        const m = /^==(?=\S)([^=\n]*?\S)==/.exec(src);
        if (!m) return undefined;
        return {
          type: "highlight",
          raw: m[0],
          tokens: this.lexer.inlineTokens(m[1]!),
        };
      },
      renderer(token) {
        const t = token as unknown as { tokens: never[] };
        return `<mark>${this.parser.parseInline(t.tokens)}</mark>`;
      },
    },
  ],
});

/** Obsidian's syntax Markdown does not know, rewritten before parsing: front matter and comments
 *  go, a callout's `[!type] Title` line becomes its title in bold. Fenced code is left alone. */
function prepare(markdown: string): string {
  const body = markdown.replace(/^---\r?\n[\s\S]*?\r?\n(?:---|\.\.\.)[ \t]*(?:\r?\n|$)/, "");
  const out: string[] = [];
  // prose lines wait here so a `%%comment%%` that spans lines goes as one
  let prose: string[] = [];
  const flush = () => {
    if (prose.length) out.push(prose.join("\n").replace(/%%[\s\S]*?%%/g, ""));
    prose = [];
  };
  let fence: string | null = null;
  for (const line of body.split("\n")) {
    const opens = /^\s*(`{3,}|~{3,})/.exec(line);
    if (fence) {
      if (opens && opens[1]!.startsWith(fence)) fence = null;
      out.push(line);
      continue;
    }
    if (opens) {
      flush();
      fence = opens[1]!;
      out.push(line);
      continue;
    }
    const callout = /^(\s*(?:>\s*)+)\[!([^\]\s]+)\][+-]?[ \t]*(.*)$/.exec(line);
    if (callout) {
      const [, quote, kind, title] = callout;
      const heading = title!.trim() || kind!.charAt(0).toUpperCase() + kind!.slice(1).toLowerCase();
      prose.push(`${quote}**${heading}**`);
      continue;
    }
    prose.push(line);
  }
  flush();
  return out.join("\n");
}

function keepWebOnly(node: Element) {
  if (node.tagName === "A") {
    // a link into the vault (a path, a `#heading`) loses its target; `unwrapLocalLinks` then
    // leaves only its text
    if (!isExternalHref(node.getAttribute("href"))) node.removeAttribute("href");
    node.removeAttribute("target");
  } else if (node.tagName === "IMG") {
    // a web image only: an external scheme with an authority (`https://...`)
    const src = node.getAttribute("src") ?? "";
    if (!isExternalHref(src) || !externalSchemeOf(src)?.authority) {
      node.replaceWith(node.ownerDocument.createTextNode(node.getAttribute("alt") ?? ""));
    }
  }
}

/** A link with no web target is its text: nothing of a vault path reaches the clipboard. */
function unwrapLocalLinks(html: string): string {
  const template = document.createElement("template");
  template.innerHTML = html;
  for (const a of template.content.querySelectorAll("a:not([href])"))
    a.replaceWith(...a.childNodes);
  return template.innerHTML;
}

/** The clipboard HTML of a note's Markdown. */
export function markdownToRichHtml(markdown: string): string {
  const html = marked.parse(prepare(markdown), { async: false }) as string;
  return unwrapLocalLinks(
    sanitizeHtml(
      html,
      { tags: [...SAFE_TAGS, "mark"], attrs: SAFE_ATTR, uriRegexp: URI_REGEXP },
      keepWebOnly,
    ),
  );
}

/** Puts `markdown` on the clipboard as rich text, with the Markdown as the plain-text fallback. */
export function copyMarkdownAsRichText(markdown: string): Promise<void> {
  return writeHtml(markdownToRichHtml(markdown), markdown);
}
