import { useUIStore } from "@/stores/ui-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import {
  createGraphTab,
  createPluginFileTab,
  createPluginViewTab,
  createSettingsTab,
  createTab,
  createTasksTab,
  useEditorStore,
  type OpenFile,
  type SelectionRange,
} from "@/stores/editor-store";
import { pageKind, type GraphLocation, type Location } from "@/components/editor-area/page-kinds";
export type { OpenFile, Tab, SessionTab, LinkOpenOutcome } from "@/stores/editor-store";
import type { TabOpenOptions } from "@/stores/editor-store";
export { NO_SELECTION } from "@/stores/editor-store";

export function getOpenFile(path: string) {
  return useEditorStore.getState().openFiles.get(path) ?? null;
}

export function getOpenFiles() {
  return useEditorStore.getState().openFiles;
}

export function getActiveFilePath() {
  return useEditorStore.getState().activeFilePath;
}

export function closeFile(path: string) {
  useEditorStore.getState().closeFile(path);
}

export function closeActiveTab() {
  // Programmatic (error recovery): closes even a pinned tab, unlike the user's Cmd+W.
  const { activeTabId, closeTab } = useEditorStore.getState();
  if (activeTabId) closeTab(activeTabId);
}

export function markSaved(
  path: string,
  diskContent: string,
  hasNewerChanges?: boolean,
  stamped?: boolean,
) {
  useEditorStore.getState().markSaved(path, diskContent, hasNewerChanges, stamped);
}

export function updateContent(path: string, content: string) {
  useEditorStore.getState().updateContent(path, content);
}

export function updateCursorPos(path: string, pos: number) {
  useEditorStore.getState().updateCursorPos(path, pos);
}

export function updateSelections(path: string, selections: readonly SelectionRange[]) {
  useEditorStore.getState().updateSelections(path, selections);
}

/** One selected range of the active file: 1-based lines and the text from the in-memory document
 *  (unsaved edits count, the open-tabs decision). */
export interface ActiveSelection {
  path: string;
  fromLine: number;
  toLine: number;
  text: string;
}

/** Most selection ranges a message carries (`Mod-d` and `Mod-Shift-l` can make thousands). The
 *  number only: the agent enforces it once over everything it would send (`contextForSend`, the
 *  pin entry); the sources (live selection, the right-click item) pass every range through, and a
 *  drag too long to carry says so with a marker flavour instead of a list. */
export const MAX_SELECTION_RANGES = 20;

/** The ranges `ranges` (document order, as CodeMirror keeps them) of `content` as
 *  `ActiveSelection`s: offsets clamped to the document (a range mirrored before a shrinking edit
 *  cannot read past it), lines counted in ONE forward pass over the ranges (CRLF numbers like LF:
 *  only `\n` counts, a `\r` is part of the line's text). The one line computation behind the
 *  store reads (`openFileSelections`), the drag source and the agent's pin builder
 *  (`features/agent/web/lib/selection.ts`). */
export function selectionsOf(
  path: string,
  content: string,
  ranges: readonly SelectionRange[],
): ActiveSelection[] {
  let pos = 0;
  let line = 1;
  const advance = (to: number) => {
    for (let i = content.indexOf("\n", pos); i !== -1 && i < to; i = content.indexOf("\n", i + 1))
      line++;
    pos = to;
  };
  return ranges.flatMap((r) => {
    const from = Math.max(0, Math.min(r.from, content.length));
    const to = Math.max(0, Math.min(r.to, content.length));
    if (from >= to) return [];
    if (from < pos) [pos, line] = [0, 1]; // out of order: count again from the top
    advance(from);
    const fromLine = line;
    advance(to);
    return [{ path, text: content.slice(from, to), fromLine, toLine: line }];
  });
}

/** The non-empty ranges of a CodeMirror selection, in document order: what the store mirrors and
 *  the drag carries. */
export function nonEmptyRanges(selection: {
  ranges: readonly { from: number; to: number; empty: boolean }[];
}): SelectionRange[] {
  return selection.ranges.filter((r) => !r.empty).map(({ from, to }) => ({ from, to }));
}

/** The ranges a store entry mirrors, as selections of the in-memory document; empty when
 *  collapsed or gone. The one read `getActiveSelections` shares (the mirror holds non-empty
 *  ranges only). */
export function openFileSelections(
  file: Pick<OpenFile, "path" | "content" | "selections">,
): ActiveSelection[] {
  return selectionsOf(file.path, file.content, file.selections);
}

/** How many ranges the ACTIVE file's editor holds selected: a cheap count, so a caller can refuse
 *  a huge selection before computing lines for it. */
export function getActiveSelectionCount(): number {
  const { activeFilePath, openFiles } = useEditorStore.getState();
  return (activeFilePath ? openFiles.get(activeFilePath)?.selections.length : 0) ?? 0;
}

/** The live selections of the ACTIVE file, in document order: empty unless the active tab's
 *  editor currently holds a non-collapsed selection. The mirror clears on a swap, a reload and the
 *  view going away, so a selection a tab switched away from cannot leak here (the agent ships no
 *  stale selection). */
export function getActiveSelections(): ActiveSelection[] {
  const { activeFilePath, openFiles } = useEditorStore.getState();
  const file = activeFilePath ? openFiles.get(activeFilePath) : undefined;
  return file ? openFileSelections(file) : [];
}

export function updateScrollPos(path: string, pos: number) {
  useEditorStore.getState().updateScrollPos(path, pos);
}

export function updateFrontmatter(path: string, frontmatter: string | null) {
  useEditorStore.getState().updateFrontmatter(path, frontmatter);
}

export function reloadFromDisk(path: string, rawContent: string) {
  useEditorStore.getState().reloadFromDisk(path, rawContent);
}

export function navigateToFile(path: string) {
  return useEditorStore.getState().navigateToFile(path);
}

/** Persist the selected view of a base tab in its location (restored with the session). */
export function setBaseTabView(tabId: string, view: string | undefined) {
  useEditorStore.getState().setBaseTabView(tabId, view);
}

/** Opens (or focuses) the global graph tab; with `center` the tab is centered on that note
 *  (vault-relative path) and a graph tab already open is re-centered on it. */
export function openGraphTab(target: { center?: string; depth?: number } = {}) {
  const store = useEditorStore.getState();
  const existing = store.tabs.find((t) => t.location.kind === "graph");
  if (existing && target.center !== undefined) {
    store.setGraphTabState(existing.id, { center: target.center, depth: target.depth });
  }
  store.openOrFocus(
    (tab) => tab.location.kind === "graph",
    () => createGraphTab(target),
  );
}

/** Opens (or focuses) the Tasks page. */
export function openTasksTab() {
  useEditorStore.getState().openOrFocus((tab) => tab.location.kind === "tasks", createTasksTab);
}

/** Opens (or focuses) the tab of `location`, found by the page kind's `tabKey` (one tab per key);
 *  a tab already open is re-targeted to `location`. A new one goes right after the active tab,
 *  activated, with that tab as its opener, like a link's new tab. The one way a keyed page kind is
 *  opened: a new kind declares its `tabKey` and needs no function here. */
export function openLocationTab(location: Location) {
  const key = pageKind(location).tabKey(location);
  const matches = (tab: { location: Location }) =>
    key !== undefined &&
    tab.location.kind === location.kind &&
    pageKind(tab.location).tabKey(tab.location) === key;
  useEditorStore.getState().openOrFocus(matches, () => createTab(location), { retarget: location });
}

/** Opens (or focuses) the Session changes tab of a chat, scrolled to `focus` (a vault-relative
 *  path). One tab per chat: a second "Diff" re-targets it. */
export function openSessionChangesTab(target: { chatId: string; focus?: string }) {
  openLocationTab({ kind: "session-changes", ...target });
}

/** Persist a graph tab's camera and pins in its location (restored with the session). */
export function setGraphTabState(tabId: string, state: Partial<Omit<GraphLocation, "kind">>) {
  useEditorStore.getState().setGraphTabState(tabId, state);
}

export function renameOpenFile(oldPath: string, newPath: string) {
  useEditorStore.getState().renameOpenFile(oldPath, newPath);
}

/** A file moved or was renamed on disk: the editor state that holds it by path (tab, saved
 *  session, closed tabs, active path) and a pinned file follow it. The one call after a file move,
 *  for the sidebar and for a chat note whose name follows its title. */
export function followFileMove(oldPath: string, newPath: string) {
  renameOpenFile(oldPath, newPath);
  useWorkspaceStore.getState().rewritePinnedPath(oldPath, newPath);
}

/** The explicit "Open in new tab": always a fresh tab, placed like a link's new tab. */
export function openFileInNewTab(path: string, options?: { from?: string | null }) {
  return useEditorStore.getState().openFileInNewTab(path, options);
}

/** A link open (middle click, Cmd/Ctrl(+Shift)+click; `SPECs/link-activation-spec.md`): the tab
 *  lands right after the tab the link comes from (`from`, captured at the gesture), activated and
 *  remembering it; an already-open note is focused instead of duplicated. Not activating is the
 *  Obsidian plugin API's background open only. Returns what the store did. */
export function openFileFromLink(
  path: string,
  options?: { activate?: boolean; from?: string | null },
) {
  return useEditorStore.getState().openFileFromLink(path, options);
}

/** Open a path as plain text in a new tab even when its kind has its own view (`.base` "Edit YAML"). */
export function openFileAsTextInNewTab(path: string) {
  return useEditorStore.getState().openFileAsTextInNewTab(path);
}

export function removePathReferences(path: string) {
  useEditorStore.getState().removePathReferences(path);
}

export function removePathsWithPrefix(prefix: string) {
  useEditorStore.getState().removePathsWithPrefix(prefix);
}

export function rewritePathPrefix(oldPrefix: string, newPrefix: string) {
  useEditorStore.getState().rewritePathPrefix(oldPrefix, newPrefix);
}

/** Opens (or focuses, if already open) the Settings page, optionally at a section id (see
 *  `settings-sections.ts`; a plugin's options are `pluginSectionId(owner, tabId)`). */
export function openSettings(sectionId?: string) {
  if (sectionId) useUIStore.getState().selectSettingsSection(sectionId);
  useEditorStore
    .getState()
    .openOrFocus((tab) => tab.location.kind === "settings", createSettingsTab);
}

/** Opens (or focuses) the editor tab that shows a plugin leaf's view (an Obsidian main-area leaf).
 *  `plugin` marks an open the plugin made on its own, not a gesture (`TabOpenOptions`). */
export function openPluginViewTab(
  target: { leafId: string; title: string },
  options: Pick<TabOpenOptions, "plugin"> = {},
) {
  useEditorStore.getState().openOrFocus(
    (tab) => tab.location.kind === "plugin-view" && tab.location.leafId === target.leafId,
    () => createPluginViewTab(target),
    options,
  );
}

/** Re-titles the plugin view tab of `leafId` (the view's display text changed). */
export function updatePluginViewTab(leafId: string, title: string) {
  useEditorStore.setState((state) => {
    let changed = false;
    const tabs = state.tabs.map((tab) => {
      if (
        tab.location.kind !== "plugin-view" ||
        tab.location.leafId !== leafId ||
        tab.location.title === title
      )
        return tab;
      changed = true;
      return { ...tab, location: { ...tab.location, title } };
    });
    return changed ? { tabs } : state;
  });
}

/** Closes the plugin view tab of `leafId`, if open. */
export function closePluginViewTab(leafId: string) {
  const state = useEditorStore.getState();
  const tab = state.tabs.find(
    (t) => t.location.kind === "plugin-view" && t.location.leafId === leafId,
  );
  if (tab) state.closeTab(tab.id);
}

/** The leaf ids that currently have an editor tab, and the id behind the active tab (or null). */
export function getPluginViewTabLeafIds(): { open: string[]; active: string | null } {
  const { tabs, activeTabId } = useEditorStore.getState();
  const open: string[] = [];
  let active: string | null = null;
  for (const tab of tabs) {
    if (tab.location.kind !== "plugin-view") continue;
    open.push(tab.location.leafId);
    if (tab.id === activeTabId) active = tab.location.leafId;
  }
  return { open, active };
}

/** Closes the tab with this id (the view behind it closed itself). */
export function closeTab(tabId: string) {
  useEditorStore.getState().closeTab(tabId, { remember: false });
}

/** The tab with this id, if open. */
export function getTabLocation(tabId: string) {
  return useEditorStore.getState().tabs.find((tab) => tab.id === tabId)?.location ?? null;
}

/** Shows the file of a plugin-file tab as text, or a file as its plugin view, in the same tab. */
export function replaceTabLocation(tabId: string, location: Location) {
  return useEditorStore.getState().replaceTabLocation(tabId, location);
}

/** Opens a new tab for a file view a plugin created in its own leaf; returns the tab's id. */
export function openPluginFileTab(
  target: { path: string; viewType: string },
  options: Pick<TabOpenOptions, "plugin"> = {},
): string | null {
  useEditorStore.getState().openOrFocus(
    () => false,
    () => createPluginFileTab(target),
    options,
  );
  return useEditorStore.getState().activeTabId;
}
