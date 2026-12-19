import DOMPurify from "dompurify";
import { FOOTNOTE_CLASSES, FOOTNOTE_ID } from "./footnotes/html";

export { FOOTNOTE_CLASSES, FOOTNOTE_ID };

/** Shared DOMPurify core: one place for the strict element/attribute allowlist and the
 *  add-hook / sanitize / remove-hook dance. Callers (the plugin-browser README renderer, the
 *  Obsidian-plugin markdown renderer) pass their own config and per-node hook. */

/** The only elements untrusted markdown may produce by default. No script, style, iframe,
 *  object, embed, form, input, svg, math, link, meta or base. */
export const SAFE_TAGS = [
  "a",
  "abbr",
  "b",
  "blockquote",
  "br",
  "code",
  "dd",
  "del",
  "details",
  "div",
  "dl",
  "dt",
  "em",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "hr",
  "i",
  "img",
  "kbd",
  "li",
  "ol",
  "p",
  "pre",
  "s",
  "section",
  "span",
  "strong",
  "sub",
  "summary",
  "sup",
  "table",
  "tbody",
  "td",
  "tfoot",
  "th",
  "thead",
  "tr",
  "ul",
];

/** No `style`, no `on*`, no `id`/`class`/`name` (page-level DOM clobbering). A caller that needs
 *  classes or ids opts in through `SanitizeConfig.allowedClasses` / `.allowedIds`, which are
 *  filtered to their allowlist; nothing else survives. */
export const SAFE_ATTR = [
  "href",
  "src",
  "alt",
  "title",
  "align",
  "width",
  "height",
  "colspan",
  "rowspan",
  "open",
  "start",
  "rel",
  "target",
];

export interface SanitizeConfig {
  tags: readonly string[];
  attrs: readonly string[];
  uriRegexp: RegExp;
  /** The only class tokens kept, when `class` is allowed. Absent: `class` stays out. */
  allowedClasses?: readonly string[];
  /** The only id values kept, when `id` is allowed. Absent: `id` stays out. */
  allowedIds?: RegExp;
}

/** Sanitizes `html`; `hook` runs on every surviving node (after attribute filtering). */
export function sanitizeHtml(
  html: string,
  config: SanitizeConfig,
  hook: (node: Element) => void,
): string {
  const attrs = [...config.attrs];
  if (config.allowedClasses && !attrs.includes("class")) attrs.push("class");
  if (config.allowedIds && !attrs.includes("id")) attrs.push("id");
  const classSet = config.allowedClasses ? new Set(config.allowedClasses) : null;
  const filterAttributes = (node: Element) => {
    if (classSet) {
      const kept = (node.getAttribute("class") ?? "")
        .split(/\s+/)
        .filter((token) => token !== "" && classSet.has(token));
      if (kept.length > 0) node.setAttribute("class", kept.join(" "));
      else node.removeAttribute("class");
    }
    if (config.allowedIds) {
      const id = node.getAttribute("id");
      config.allowedIds.lastIndex = 0;
      if (id !== null && !config.allowedIds.test(id)) node.removeAttribute("id");
    }
  };
  DOMPurify.addHook("afterSanitizeAttributes", filterAttributes);
  DOMPurify.addHook("afterSanitizeAttributes", hook);
  try {
    return DOMPurify.sanitize(html, {
      ALLOWED_TAGS: [...config.tags],
      ALLOWED_ATTR: attrs,
      ALLOWED_URI_REGEXP: config.uriRegexp,
      ALLOW_DATA_ATTR: false,
      ALLOW_ARIA_ATTR: false,
      ALLOW_UNKNOWN_PROTOCOLS: false,
    });
  } finally {
    DOMPurify.removeHook("afterSanitizeAttributes", filterAttributes);
    DOMPurify.removeHook("afterSanitizeAttributes", hook);
  }
}
