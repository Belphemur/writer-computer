import { EditorView } from "@codemirror/view";
import { type Extension, Prec } from "@codemirror/state";
import * as editorApi from "@/hooks/editor-api";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { buildSlugIndex, parseDocumentHeadings } from "@/hooks/use-document-headings";
import type { DocumentHeading } from "@/hooks/use-document-headings";
import {
  openExternal,
  gestureSource,
  openPathAtAnchor,
  type LinkIntent,
  type LinkTarget,
  linkActivationExtension,
} from "@/lib/link-activation";
import { resolveLinkTarget } from "@/lib/paths";
import { findEditorView } from "@/lib/editor-views";
import { type AnchorOptions, registerAnchorReveal } from "@/lib/pending-anchor";
import { findBlockLine } from "@/lib/block-ids";
import { linkUrlAt, rawUrlAt } from "@/lib/prosemark-core/links";
import * as tauri from "@/lib/tauri";
import { findOuterScroller, scrollPosToSafeTop } from "./editor-scroll";
import { showEditorNotice } from "./editor-notice-store";
import { isExternalHref } from "@/lib/external-url";
import { RENDERED_LINK_CLASS, TAG_PILL_CLASS } from "@/lib/link-dom";
import { editorNotePath } from "@/lib/editor-views";
import { tagLinkTarget, wikiLinkTarget } from "@/lib/link-activation";
import { wikiTargetOf } from "./wiki-link-extension";

export function findHeadingBySlug(content: string, slug: string): DocumentHeading | undefined {
  return buildSlugIndex(parseDocumentHeadings(content, { maxDepth: 6, slugDepth: 6 })).get(slug);
}

/**
 * Where an anchor of a note points in `view`'s document, which shows `content`: a heading's slug
 * (`intro`), or `^id` for the block that id names (a table's first line, `lib/block-ids.ts`).
 * Undefined when the note has no such heading or block. The one reading of an anchor for the
 * editor: a link in the same note and a note opened at an anchor both come here.
 */
export function anchorPosition(
  view: EditorView,
  content: string,
  anchor: string,
): number | undefined {
  if (anchor.startsWith("^")) {
    const line = findBlockLine(content, anchor);
    const { doc } = view.state;
    return line === null ? undefined : doc.line(Math.min(line, doc.lines)).from;
  }
  return findHeadingBySlug(content, anchor)?.pos;
}

/** The notice for an anchor `anchorPosition` did not find, in `where` ("this document" or a name). */
export function anchorNotFoundNotice(anchor: string, where: string): string {
  return anchor.startsWith("^")
    ? `Block "${anchor}" not found in ${where}`
    : `Heading "#${anchor}" not found in ${where}`;
}

function scrollSameDocAnchor(
  view: EditorView,
  filePath: string,
  anchor: string,
  opts: AnchorOptions = {},
) {
  const file = editorApi.getOpenFile(filePath);
  const content = file?.content ?? view.state.doc.toString();
  const pos = anchorPosition(view, content, anchor);
  if (pos === undefined) {
    if (!opts.quiet) showEditorNotice(anchorNotFoundNotice(anchor, "this document"));
    return;
  }
  const scroller = findOuterScroller(view.dom);
  if (!scroller) return;
  scrollPosToSafeTop(view, scroller, pos, "smooth");
}

// The in-place half of `openPathAtAnchor`: the same scroll a same-document `#slug` link does.
registerAnchorReveal((path, anchor, opts) => {
  const view = findEditorView(path);
  if (!view) return false;
  scrollSameDocAnchor(view, path, anchor, opts);
  return true;
});

/** Navigate to `href` as written in the document: same-document anchors
 *  scroll, workspace files open in the tab (with a pending anchor), external
 *  URLs and other paths hand off to the OS. */
export async function followLink(
  href: string | null,
  view: EditorView,
  filePath: string,
  intent: LinkIntent = "current",
) {
  if (!href) return;
  const from = gestureSource(); // before the resolve: the user may switch tabs meanwhile

  const target = await resolveLinkTarget(href, filePath, getWorkspaceRoot(), (path) =>
    tauri.fileExists(path),
  );
  if (!target) return;

  if (target.kind === "same-doc-anchor") {
    scrollSameDocAnchor(view, filePath, target.anchor);
    return;
  }

  if (target.kind === "internal") {
    await openPathAtAnchor(target.path, target.anchor, intent, { from });
    return;
  }

  if (target.kind === "external-url") {
    await openExternal(target.url);
    return;
  }

  await tauri.openFileInDefaultApp(target.path);
}

/** Link href under a document position, whether rendered or a bare URL. */
export function linkHrefAtPos(view: EditorView, pos: number): string | null {
  return linkUrlAt(view.state, pos) ?? rawUrlAt(view.state, pos) ?? null;
}

/** The href a rendered link element carries (`data-href`, set by table cells and other widgets
 *  that cannot be mapped back to a source position), if the element is inside one. */
export function renderedLinkHrefOf(el: Element): string | null {
  return el.closest<HTMLElement>(`.${RENDERED_LINK_CLASS}`)?.dataset.href ?? null;
}

/** Resolve the link href under a mouse event, or null if it isn't a link.
 *  Shared by the mousedown (claim the press) and click (navigate) handlers. */
function linkHrefAt(event: MouseEvent, view: EditorView): string | null {
  const target = event.target;
  if (!(target instanceof Element)) return null;

  const htmlAnchor = target.closest(".cm-html-block-widget a");
  if (htmlAnchor instanceof HTMLAnchorElement) {
    return htmlAnchor.getAttribute("href");
  }

  const renderedLink = target.closest(`.${RENDERED_LINK_CLASS}`);
  const isRenderedLink = renderedLink !== null;
  const isRawUrl = target.closest(".cm-url") !== null;
  if (!isRenderedLink && !isRawUrl) return null;

  const carried = renderedLinkHrefOf(target);
  if (carried) return carried;
  const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
  if (pos === null) return null;
  return (isRenderedLink ? linkUrlAt(view.state, pos) : rawUrlAt(view.state, pos)) ?? null;
}

/** The target of a link `href` written in the document: the one way a rendered link opens, for
 *  the editor's own click handler and for rendered cells outside it (the fullscreen table). */
export function linkTargetFor(
  href: string,
  view: EditorView,
  getFilePath: () => string,
  isDisposed: () => boolean,
): LinkTarget {
  return {
    kind: "custom",
    open: (intent) =>
      void followLink(href, view, getFilePath(), intent).catch((error) => {
        if (!isDisposed()) console.error("[editor] Failed to open link:", error);
      }),
  };
}

/** What a rendered link, wiki link or tag pill inside `el` opens, for rendered text that lives
 *  outside the editor's own DOM (the hover card, the fullscreen table): the editor's link
 *  extensions do not see it, so this maps the same markers they read (`data-wiki-target`,
 *  `data-href`, `data-tag`) onto the same openers. `external` is an http(s)/mailto URL: it opens in
 *  the system browser and leaves the note where it is. Null when `el` is not in a link. */
export function renderedLinkTargetAt(
  el: Element,
  view: EditorView,
): { target: LinkTarget; external: boolean } | null {
  const notePath = view.state.facet(editorNotePath);
  const isDisposed = () => !view.dom.isConnected;
  const wiki = wikiTargetOf(el);
  if (wiki) return { target: wikiLinkTarget(wiki, notePath, isDisposed), external: false };
  const href = renderedLinkHrefOf(el);
  if (href) {
    return {
      target: linkTargetFor(href, view, notePath, isDisposed),
      external: isExternalHref(href),
    };
  }
  const tag = el.closest<HTMLElement>(`.${TAG_PILL_CLASS}`)?.dataset.tag;
  return tag ? { target: tagLinkTarget(tag), external: false } : null;
}

/** Left, middle and Cmd/Ctrl clicks on a link in the document (`lib/link-activation.ts`): the
 *  press is claimed on mousedown so CodeMirror does not move the caret into the link (which would
 *  unfold a rendered link); the navigation follows on click. */
export function linkNavigationExtension(
  getFilePath: () => string,
  isDisposed: () => boolean,
): Extension {
  return Prec.highest(
    linkActivationExtension((event, view) => {
      const href = linkHrefAt(event, view);
      if (href === null) return null;
      return linkTargetFor(href, view, getFilePath, isDisposed);
    }),
  );
}
