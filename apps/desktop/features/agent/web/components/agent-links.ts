import { useEffect, type RefObject } from "react";
import { openFileAtLine } from "@/components/editor-area/reveal-line";
import { getActiveFilePath } from "@/hooks/editor-api";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { wikilinkTarget } from "@features/agent/web/lib/markdown";
import { isExternalHref } from "@/lib/external-url";
import { watchLinkIcon } from "@/lib/file-icons";
import { footnoteFragment } from "@/lib/footnotes/html";
import { fillIconElement } from "@/lib/icon-picker/icon-dom";
import { LINK_ICON_CLASS } from "@/lib/link-dom";
import { scrollIntoScroller } from "@/lib/scroll-into";
import {
  bindLinkActivation,
  linkHandlers,
  wikiLinkTarget,
  type LinkTarget,
} from "@/lib/link-activation";

/** The link target of a vault-relative path (tool rows, chips, pills, Changes card); null when
 *  there is no workspace or the path would leave it. */
export function vaultTarget(relative: string): LinkTarget | null {
  const root = getWorkspaceRoot();
  if (!root || relative.startsWith("/") || relative.split("/").includes("..")) return null;
  return { kind: "note", path: `${root.replace(/\/$/, "")}/${relative}` };
}

/** Event props that open a vault-relative path like a browser link; nothing for an unusable path. */
export function vaultLinkHandlers(relative: string) {
  const target = vaultTarget(relative);
  return target ? linkHandlers(target) : {};
}

/** The source a Writer command resolves its `file=` from: none, the vault root (`cli::Ctx`'s
 *  `resolve_link("", name)`), so the link opens the file the command used, whichever note is
 *  active. */
const COMMAND_SOURCE = (): null => null;

/** Event props that open a note named like a wikilink (a Writer command's `file=`), resolved
 *  through the vault index as the command resolved it, like a browser link. */
export function noteLinkHandlers(name: string) {
  return linkHandlers(wikiLinkTarget(name, COMMAND_SOURCE));
}

/** The link target of a vault-relative note at a 1-based line (an inline quote's label): opens
 *  the note and reveals the line, for every gesture. */
export function vaultLineTarget(relative: string, line: number): LinkTarget | null {
  const target = vaultTarget(relative);
  if (!target || target.kind !== "note") return target;
  const { path } = target;
  return { kind: "custom", open: (intent) => void openFileAtLine(path, line, { intent }) };
}

/** Event props that open a vault-relative note at a line like a browser link. */
export function vaultLineHandlers(relative: string, line: number) {
  const target = vaultLineTarget(relative, line);
  return target ? linkHandlers(target) : {};
}

const SWALLOW: LinkTarget = { kind: "custom", open: () => {} };

/** The target of a footnote anchor (`#fn-N` / `#fnref-N-k`) inside the message that holds it: ids
 *  repeat from message to message, so the lookup stays inside the anchor's own markdown host. */
function footnoteTarget(anchor: Element, id: string): HTMLElement | null {
  const host = anchor.closest("[data-md-host]") ?? anchor.closest(".agent-markdown");
  return host?.querySelector<HTMLElement>(`#${id}`) ?? null;
}

/** What an anchor in rendered agent markdown opens: `[[wikilinks]]` resolve through the vault
 *  index, `http(s)`/`mailto` go to the system browser, a footnote anchor scrolls inside the chat's
 *  own scroller, any other anchor is swallowed so the webview never navigates. */
function markdownLinkTarget(el: Element): LinkTarget | null {
  const anchor = el.closest("a");
  if (!anchor) return null;
  const href = anchor.getAttribute("href");
  const wiki = wikilinkTarget(href);
  if (wiki) return wikiLinkTarget(wiki, getActiveFilePath);
  if (isExternalHref(href)) return { kind: "url", href };
  const footnote = footnoteFragment(href);
  if (footnote) {
    return {
      kind: "custom",
      open: () => {
        const target = footnoteTarget(anchor, footnote);
        if (target) scrollIntoScroller(target, { block: "center" });
      },
    };
  }
  return SWALLOW;
}

/** The icon of the note each `[[wikilink]]` anchor inside `el` points to (`lib/file-icons.ts`),
 *  before its text; the markdown is re-rendered as a reply streams, so new anchors are picked up
 *  as they appear and the watches of removed ones are dropped. Returns the cleanup. */
function bindLinkIcons(el: HTMLElement): () => void {
  const watching = new Map<Element, () => void>();
  const scan = () => {
    for (const [anchor, stop] of watching) {
      if (!anchor.isConnected) {
        stop();
        watching.delete(anchor);
      }
    }
    for (const anchor of el.querySelectorAll("a[href^='#wikilink:']")) {
      if (watching.has(anchor)) continue;
      const target = wikilinkTarget(anchor.getAttribute("href"));
      if (!target) continue;
      const holder = document.createElement("span");
      holder.className = LINK_ICON_CLASS;
      holder.setAttribute("aria-hidden", "true");
      holder.style.display = "none";
      holder.style.marginRight = "0.3em";
      holder.style.verticalAlign = "-0.1em";
      anchor.prepend(holder);
      watching.set(
        anchor,
        watchLinkIcon(target, getActiveFilePath(), (entry) =>
          fillIconElement(holder, entry?.icon, { color: entry?.color }),
        ),
      );
    }
  };
  scan();
  const observer = new MutationObserver(scan);
  observer.observe(el, { childList: true, subtree: true });
  return () => {
    observer.disconnect();
    for (const stop of watching.values()) stop();
  };
}

/** Link activation (left, middle, modifier clicks) and note icons for the rendered markdown inside
 *  `ref`. */
export function useMarkdownLinks(ref: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const el = ref.current;
    if (!el) return undefined;
    const unbind = bindLinkActivation(el, markdownLinkTarget);
    const unicons = bindLinkIcons(el);
    return () => {
      unbind();
      unicons();
    };
  }, [ref]);
}
