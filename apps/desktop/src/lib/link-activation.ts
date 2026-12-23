// Link activation: every clickable reference opens the way a browser link opens
// (SPECs/link-activation-spec.md). This module owns the gesture table (`linkIntent`), the
// actions (`activateLink`) and the three bindings (React, plain DOM, CodeMirror). No component
// hand-writes `button === 1` or `auxclick` for a link; tabs (middle-click closes) are the one
// exception, and `tests/link-activation-inventory.test.ts` enforces both.
import type { EditorView } from "@codemirror/view";
import { EditorView as CMEditorView } from "@codemirror/view";
import type { Extension } from "@codemirror/state";
import type { KeyboardEvent as ReactKeyboardEvent, MouseEvent as ReactMouseEvent } from "react";
import {
  getActiveFilePath,
  navigateToFile,
  openFileInNewTab,
  openFileFromLink,
} from "@/hooks/editor-api";
import type { LinkOpenOutcome } from "@/hooks/editor-api";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import {
  type AnchorOptions,
  consumePendingAnchor,
  revealAnchorInPlace,
  setPendingAnchor,
} from "@/lib/pending-anchor";
import { detectPlatform, type Platform } from "@/lib/platform";
import * as tauri from "@/lib/tauri";
import { useEditorStore } from "@/stores/editor-store";
import { useUIStore } from "@/stores/ui-store";
import { resolveWikiLink, type WikiLinkTarget } from "@/lib/wiki-links";

/** What a gesture asks for: the current tab, or a new tab that is shown right away (every new-tab
 *  gesture activates its tab; Navigate back on it returns to the tab the link was in). */
export type LinkIntent = "current" | "new-tab-active";

export type LinkTarget =
  | { kind: "note" | "file"; path: string }
  | { kind: "url"; href: string }
  /** A target that needs resolving first (a wiki link): it opens itself for the intent, using
   *  `openPath` once it knows the path. */
  | { kind: "custom"; open: (intent: LinkIntent) => void };

interface Gesture {
  button?: number;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
}

const MIDDLE = 1;

/** Is the platform's own modifier down: Cmd on macOS (Ctrl+click is the context menu there), Ctrl
 *  elsewhere. The one rule behind the link gestures and the editor's add-a-range click. */
export function hasPlatformModifier(
  g: Pick<Gesture, "metaKey" | "ctrlKey">,
  platform: Platform = detectPlatform(),
): boolean {
  return platform === "macos" ? g.metaKey : g.ctrlKey;
}

function modifierIntent(g: Gesture, platform: Platform): LinkIntent {
  return hasPlatformModifier(g, platform) ? "new-tab-active" : "current";
}

/** The one gesture table: left click, middle click and Cmd/Ctrl(+Shift)+click; null for any
 *  other button. Middle click and Cmd/Ctrl(+Shift)+click all open a new, active tab. */
export function linkIntent(g: Gesture, platform: Platform = detectPlatform()): LinkIntent | null {
  const button = g.button ?? 0;
  if (button === MIDDLE) return "new-tab-active";
  if (button !== 0) return null;
  return modifierIntent(g, platform);
}

/** Shift alone (no Cmd/Ctrl): in an editor that extends the text selection, so the CodeMirror
 *  binding leaves it to CodeMirror instead of opening the link. Other surfaces keep treating it as
 *  a plain click (`linkIntent` is unchanged). */
function isShiftExtend(g: Gesture, platform: Platform = detectPlatform()): boolean {
  return g.shiftKey && !hasPlatformModifier(g, platform) && (g.button ?? 0) === 0;
}

/** The keyboard twin: `Enter` is a left click, `Cmd/Ctrl+Enter` a modifier click. */
export function keyIntent(
  e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "shiftKey">,
  platform: Platform = detectPlatform(),
): LinkIntent | null {
  return e.key === "Enter" ? modifierIntent(e, platform) : null;
}

export interface OpenPathOptions {
  /** An explicit "Open in new tab" affordance (a context menu item, a "New tab" button): a fresh
   *  tab, placed like a link's (`placeNewTab`), never deduped. */
  fresh?: boolean;
  /** Not a gesture: the Obsidian plugin API's own `OpenViewState.active: false`
   *  (`openLinkText(..., newLeaf, { active: false })`, `leaf.openFile(file, { active: false })`),
   *  its one caller. The new tab is added behind the active one and scrolled into view. */
  background?: boolean;
  /** The tab the gesture was made in (`gestureSource`), for an open that waits on a resolve or a
   *  create first: the new tab goes next to it, and takes the focus only if that tab still has
   *  it. Default: the active tab when the open runs. */
  from?: string | null;
}

/** The tab a gesture is made in: capture it when the gesture happens, before any await, and pass
 *  it as `from` (`OpenPathOptions`). */
export function gestureSource(): string | null {
  return useEditorStore.getState().activeTabId;
}

/** A note or file path through the editor store's one open path: the current tab navigates in
 *  place; a new-tab gesture goes through the store's link-open action (next-to-source insertion,
 *  no duplicate for an open note, the new tab activated and remembering its opener). Returns what
 *  the store did (`undefined` for a current-tab navigation). */
export async function openPath(
  path: string,
  intent: LinkIntent,
  options: OpenPathOptions = {},
): Promise<void | LinkOpenOutcome> {
  if (intent === "current") return navigateToFile(path);
  const from = options.from ?? undefined; // none known: the active tab when the open runs
  if (options.fresh) {
    await openFileInNewTab(path, { from });
    return;
  }
  return openFileFromLink(path, { activate: !options.background, from });
}

/** A note or file path with the anchor its link asked for (a heading slug, a base view name).
 *  The file showing in the current tab is revealed in place; an already-open note (the open
 *  focuses or reveals its tab) is revealed in place too; otherwise the anchor is parked for the
 *  editor that loads the file, which takes it when the tab is shown (so a plugin's background
 *  tab scrolls when it is activated). */
export async function openPathAtAnchor(
  path: string,
  anchor: string | null | undefined,
  intent: LinkIntent,
  { background, from, ...opts }: AnchorOptions & Pick<OpenPathOptions, "background" | "from"> = {},
): Promise<void> {
  const openOptions = { background, from };
  if (!anchor) {
    await openPath(path, intent, openOptions);
    return;
  }
  if (
    intent === "current" &&
    getActiveFilePath() === path &&
    revealAnchorInPlace(path, anchor, opts)
  ) {
    return;
  }
  setPendingAnchor(path, anchor, opts);
  try {
    const opened = await openPath(path, intent, openOptions);
    // The note was already open: no editor mounts to take the parked anchor, so its live view
    // reveals it now. A view that cannot yet (a PDF whose tab was only revealed, or not rendered
    // as active yet) leaves it parked and takes it when its tab shows.
    if (opened === "existing" && revealAnchorInPlace(path, anchor, opts)) {
      consumePendingAnchor(path);
    }
  } catch (e) {
    consumePendingAnchor(path); // never leave a stale anchor for a later open
    throw e;
  }
}

/** A URL in the system browser, whatever the gesture: the one caller of `open_external_url`,
 *  which Rust checks (http, https, mailto) and starts with the user's environment, never the
 *  AppImage's. The Obsidian plugin host has its own trust-gated command (`plugin_open_url`). */
export function openExternal(href: string): Promise<void> {
  return tauri.openExternalUrl(href);
}

/** Why a wiki link did not open: reported to the caller's UI (a notice, a log), never swallowed. */
export type WikiLinkProblem = "no-workspace" | "unresolved" | "resolve-failed" | "open-failed";

/** Where a problem goes: a notice, a log line. */
export type WikiLinkReport = (problem: WikiLinkProblem, raw: string, error?: unknown) => void;

/** Resolves a wiki link written in `sourcePath` (null: vault-wide) through the vault index; the
 *  one binding of [`resolveWikiLink`] to the backend. */
export function resolveVaultLink(raw: string, sourcePath: string | null): Promise<WikiLinkTarget> {
  return resolveWikiLink(raw, sourcePath, tauri.resolveWikiLinkTarget);
}

/** The target of a wiki link written as `raw` (`Note`, `Note#Heading`, `[[`-less): it resolves
 *  against the note, then opens it at the link's heading for the gesture. The one
 *  path for the editor, rendered cells, the agent pane, property values and Bases cells. */
export function wikiLinkTarget(
  raw: string,
  getSourcePath: () => string | null,
  /** True once the surface that asked is gone (an editor view): nothing is opened or reported. */
  isDisposed: () => boolean = () => false,
  report?: WikiLinkReport,
): LinkTarget {
  const fail = (problem: WikiLinkProblem, error?: unknown) => {
    if (!isDisposed()) report?.(problem, raw, error);
  };
  return {
    kind: "custom",
    open: (intent) => {
      if (!getWorkspaceRoot()) return fail("no-workspace");
      const from = gestureSource(); // before the resolve: the user may switch tabs meanwhile
      void resolveVaultLink(raw, getSourcePath()).then(
        (result) => {
          if (isDisposed()) return;
          if (result.kind !== "internal") return fail("unresolved");
          return openPathAtAnchor(result.path, result.fragment, intent, {
            quiet: true,
            from,
          }).catch((e: unknown) => fail("open-failed", e));
        },
        (e: unknown) => fail("resolve-failed", e),
      );
    },
  };
}

/** The search query a tag opens: every note with the tag, nested tags included (`tag:` in the
 *  search syntax, `SPECs/search-spec.md`). The trailing space is for the next word. */
export function tagSearchQuery(tag: string): string {
  return `tag:${tag} `;
}

/** A `#tag`: opens the content search seeded with the tag, for every gesture (search is a
 *  palette, not a tab, so middle click and Cmd/Ctrl+click open the same search). `tag` is the normalised name without the `#`. */
export function tagLinkTarget(tag: string): LinkTarget {
  return {
    kind: "custom",
    open: () => useUIStore.getState().openCommandPalette("search-notes", tagSearchQuery(tag)),
  };
}

/** `fresh` (an explicit "Open in new tab" affordance, see `openPath`) applies to note and file
 *  targets only: a custom target opens itself for the intent. */
export function activateLink(
  target: LinkTarget,
  intent: LinkIntent,
  options: Pick<OpenPathOptions, "fresh" | "from"> = {},
): void {
  switch (target.kind) {
    case "note":
    case "file":
      void openPath(target.path, intent, options);
      return;
    case "url":
      void openExternal(target.href);
      return;
    case "custom":
      target.open(intent);
  }
}

// -- React ------------------------------------------------------------------

export interface LinkHandlerOptions {
  /** Only the middle button opens the link: for a row whose left and modifier clicks mean
   *  something else (the file tree selects on Cmd/Shift+click, a cmdk item selects on click). */
  middleOnly?: boolean;
  /** What a plain left click does instead of opening the link (an embed that opens full screen);
   *  middle click and Cmd/Ctrl+click still open it. */
  onCurrent?: () => void;
}

/** Event props for a React element that is a link to `target`: spread them on it. A middle
 *  `mousedown` is claimed so the webview never autoscrolls or pastes. Enter on a focused button
 *  or anchor is a native click carrying its modifiers, so it needs no key handler. */
export function linkHandlers(target: LinkTarget, options: LinkHandlerOptions = {}) {
  const run = (e: ReactMouseEvent) => {
    const intent = linkIntent(e);
    if (!intent) return;
    if (options.middleOnly && e.button !== MIDDLE) return;
    e.preventDefault();
    e.stopPropagation();
    if (intent === "current" && options.onCurrent) options.onCurrent();
    else activateLink(target, intent);
  };
  return {
    onClick: run,
    onAuxClick: run,
    onMouseDown: (e: ReactMouseEvent) => {
      if (e.button === MIDDLE) e.preventDefault();
    },
  };
}

/** A picture in a note that is a link to its file (a drawing, a chart): the props of its element. A
 *  plain click or Enter runs `open` (its full screen); every other gesture is the link's. */
export function embedLinkProps(target: LinkTarget, open: () => void) {
  return {
    role: "link" as const,
    tabIndex: 0,
    ...linkHandlers(target, { onCurrent: open }),
    onKeyDown: (e: ReactKeyboardEvent) => {
      const intent = keyIntent(e);
      if (!intent) return;
      e.preventDefault();
      if (intent === "current") open();
      else activateLink(target, intent);
    },
  };
}

// -- Plain DOM ----------------------------------------------------------------

export interface BindLinkOptions {
  /** Claim every press on a link on mousedown, not only the middle button: for a link inside
   *  editable content, where a left press would otherwise focus the text and replace the link. */
  claimPress?: boolean;
}

/** A delegated listener for rendered HTML: `resolve(el)` maps the clicked element to a target
 *  (or null to leave the event alone). Returns the disposer. */
export function bindLinkActivation(
  container: HTMLElement,
  resolve: (el: Element) => LinkTarget | null,
  options: BindLinkOptions = {},
): () => void {
  const hit = (e: MouseEvent): LinkTarget | null => {
    const el = e.target instanceof Element ? e.target : null;
    return el && container.contains(el) ? resolve(el) : null;
  };
  const run = (e: MouseEvent) => {
    if (e.defaultPrevented) return; // something inside already handled it (a plugin's own UI)
    const target = hit(e);
    const intent = linkIntent(e);
    if (!target || !intent) return;
    e.preventDefault();
    activateLink(target, intent);
  };
  const down = (e: MouseEvent) => {
    if ((e.button === MIDDLE || (options.claimPress && linkIntent(e))) && hit(e))
      e.preventDefault();
  };
  container.addEventListener("click", run);
  container.addEventListener("auxclick", run);
  container.addEventListener("mousedown", down);
  return () => {
    container.removeEventListener("click", run);
    container.removeEventListener("auxclick", run);
    container.removeEventListener("mousedown", down);
  };
}

// -- CodeMirror ---------------------------------------------------------------

/** The CodeMirror binding: `resolve(event, view)` maps a pointer event to a target or null.
 *  Shift+click is left to CodeMirror (it extends the selection). Presses on a link are claimed on mousedown (the caret stays put, no autoscroll); the action
 *  runs on click and auxclick. */
export function linkActivationExtension(
  resolve: (event: MouseEvent, view: EditorView) => LinkTarget | null,
): Extension {
  const run = (event: MouseEvent, view: EditorView): boolean => {
    if (isShiftExtend(event)) return false;
    const intent = linkIntent(event);
    if (!intent) return false;
    const target = resolve(event, view);
    if (!target) return false;
    event.preventDefault();
    event.stopPropagation();
    activateLink(target, intent);
    return true;
  };
  return CMEditorView.domEventHandlers({
    mousedown(event, view) {
      if (isShiftExtend(event) || !linkIntent(event) || !resolve(event, view)) return false;
      event.preventDefault();
      event.stopPropagation();
      return true;
    },
    click: run,
    auxclick: run,
  });
}
