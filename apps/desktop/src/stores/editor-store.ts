import { create } from "zustand";
import type { FileContent } from "@/types/fs";
import * as tauri from "@/lib/tauri";
import { getFrontmatterDisplayDate, inferTitle, type TitleSource } from "@/lib/frontmatter";
import { adoptStamp } from "@/lib/note-timestamps";
import { dateFormatOptions } from "@/lib/stored-date";
import { useSettingsStore } from "@/stores/settings-store";
import { parseOpenedFile } from "@/lib/open-file-parse";
import { noteTyping } from "@/lib/typing-idle";
import { getDocumentStats, type DocumentStats } from "@/lib/document-stats";
import { cancelSave, flushSave, scheduleSave, registerSaveStore } from "@/lib/save";
import { registerBeforeWindowClose } from "@/lib/features/before-window-close";
import {
  locationBehavior,
  locationForPath,
  opensAsDocument,
  serializeLocation,
  deserializeLocation,
  withGraphState,
  type GraphLocation,
  type Location,
  type SerializedLocation,
} from "@/components/editor-area/page-kinds";

/** A non-collapsed selection range, document offsets. */
export type SelectionRange = { from: number; to: number };

/** The shared "nothing selected" list (stable identity, so subscribers do not re-render). */
export const NO_SELECTION: readonly SelectionRange[] = [];

export interface OpenFile {
  path: string;
  frontmatter: string | null;
  content: string;
  title: string;
  titleSource: TitleSource;
  diskContent: string;
  isDirty: boolean;
  isLoading: boolean;
  saveError: string | null;
  reloadVersion: number;
  scrollPos: number;
  cursorPos: number;
  /** The live editor's non-collapsed selection ranges (document offsets, in document order: one
   *  per Cmd/Ctrl-added range), mirrored by `storeSyncExtension`. Empty once collapsed, swapped
   *  or reloaded away, or the view went away: a stale one must never be read back
   *  (`getActiveSelections`). */
  selections: readonly SelectionRange[];
  displayDate: string | null;
  stats: DocumentStats;
}

export interface Tab {
  id: string;
  location: Location;
  back: Location[];
  forward: Location[];
  /** Pinned tabs form the leading group of the strip (see `SPECs/pinned-tabs-spec.md`). */
  pinned?: boolean;
  /** The tab this one was opened from (a link's new tab, "Open in new tab", a keyed page tab;
   *  `placeNewTab`): Navigate back on this tab, once its own back history is empty, switches to
   *  it while it is still open (`backTabOf`). Kept for the tab's life and saved with the session
   *  (as an index). */
  opener?: string;
  /** The tab a link gesture (or Navigate forward) just came from to focus this existing one:
   *  Navigate back returns there first (`backTabOf`). A focus mark: dropped when the tab navigates
   *  (`navigated`), when the focus leaves it (`applyFocusRule`) or when it is used; never saved. */
  cameFrom?: string;
  /** The tab Navigate back last left for this one: Navigate forward here returns to it while it is
   *  still open (`forwardTabOf`). A focus mark, like `cameFrom`. */
  returnTo?: string;
  /** Where closing this tab puts the focus (`closeTab`): the tab a link gesture (or Navigate
   *  forward) came from to show it. Unlike `cameFrom` it survives navigating inside this tab; it
   *  goes only when the focus leaves it (`applyFocusRule`); never saved. */
  closeTo?: string;
}

export function isTabPinned(tab: Pick<Tab, "pinned">): boolean {
  return tab.pinned === true;
}

/** How many tabs lead the strip pinned. The store keeps pinned tabs contiguous at the start. */
export function pinnedTabCount(tabs: readonly Tab[]): number {
  let n = 0;
  while (n < tabs.length && isTabPinned(tabs[n]!)) n += 1;
  return n;
}

/** Can this tab be pinned? Everything but the blank new-tab page. */
export function isTabPinnable(tab: Pick<Tab, "location">): boolean {
  return tab.location.kind !== "launcher";
}

/** What a link open did: a fresh tab, or the note was already open in a tab (focused or
 *  revealed instead of duplicated). */
export type LinkOpenOutcome = "opened" | "existing";

/** A closed tab with the position it had, so reopening puts it back where it was. */
export interface ClosedTab {
  tab: Tab;
  index: number;
  /** Cursor and scroll the file had when the tab closed (the open-file entry is pruned then). */
  view: { cursorPos: number; scrollPos: number } | null;
}

/** How many closed tabs are remembered (Chrome keeps about this many per window). */
export const MAX_CLOSED_TABS = 25;

export type { Location, FileLocation } from "@/components/editor-area/page-kinds";

export interface SessionTab {
  location: SerializedLocation;
  back: SerializedLocation[];
  forward: SerializedLocation[];
  /** Omitted when false; session files written before pinned tabs have no field. */
  pinned?: boolean;
  /** The index (in this saved list) of the tab's opener (`Tab.opener`); omitted with none. */
  opener?: number;
}

interface EditorState {
  openFiles: Map<string, OpenFile>;
  tabs: Tab[];
  /** Recently closed tabs, newest last, capped at `MAX_CLOSED_TABS` (the reopen stack). */
  closedTabs: ClosedTab[];
  activeTabId: string | null;
  activeFilePath: string | null;
  /** The tab a background link open (`openFileFromLink` with `activate: false`, only the Obsidian
   *  plugin API asks for one) last revealed or added, so the strip scrolls it into view. A new
   *  object per reveal: a repeat reveal re-scrolls even when it is the same tab. Never restored
   *  with the session. */
  revealedTab: { tabId: string } | null;

  openFile: (path: string) => Promise<void>;
  openCompactFile: (path: string, prefetched?: FileContent | null) => Promise<void>;
  /** The explicit "Open in new tab" (a context menu item, a "New tab" button): always a fresh
   *  tab, even when the file is open, placed and activated by `placeNewTab`. */
  openFileInNewTab: (path: string, options?: Pick<TabOpenOptions, "from">) => Promise<void>;
  /**
   * A link open (middle click, Cmd/Ctrl(+Shift)+click; `SPECs/link-activation-spec.md`): a note
   * already open is focused instead of duplicated (`focusExistingTab`), else a fresh tab is placed
   * by `placeNewTab`. `from` is the tab the gesture was made in, for an open that waited (see
   * `TabOpenOptions`). `activate: false` is the Obsidian plugin API's background open, its only
   * caller: the focus stays and the tab (new or found) is marked in `revealedTab`. The `navigateToFile` fallbacks (a plugin view or a pinned active tab) are link
   * navigations and call this; `openFileInNewTab` stays the explicit fresh-tab action behind the
   * "Open in new tab" affordances (`openPath`'s fresh option: the sidebar and graph menus, the
   * "New tab" buttons).
   */
  openFileFromLink: (
    path: string,
    options?: { activate?: boolean; from?: string | null },
  ) => Promise<LinkOpenOutcome>;
  /** Open a path as plain text in a new tab even when its kind has its own view (`.base`). */
  openFileAsTextInNewTab: (path: string) => Promise<void>;
  openNewTab: () => void;
  ensureLauncherTab: () => void;
  /** Focuses the tab `match` finds (`focusExistingTab`; `retarget` moves it to that location
   *  first), else places the one `factory` makes (`placeNewTab`). */
  openOrFocus: (
    match: (tab: Tab) => boolean,
    factory: () => Tab,
    options?: { retarget?: Location } & Pick<TabOpenOptions, "plugin">,
  ) => void;
  replaceTabWithFile: (tabId: string, path: string) => Promise<void>;
  /**
   * Shows `location` in tab `tabId`, keeping the old one in the back history (a file switching
   * between its text editor and its plugin view). A text (`file`) location loads the document.
   */
  replaceTabLocation: (tabId: string, location: Location) => Promise<void>;
  closeFile: (path: string) => void;
  /** `remember: false` skips the reopen stack (failed opens, deleted files). */
  closeTab: (tabId: string, options?: { remember?: boolean }) => void;
  /** Cmd+W and the palette's Close Current Tab: a pinned active tab is unpinned instead of closed. */
  closeActiveTab: () => void;
  /** A user close gesture (middle click, Cmd+W): a pinned tab is unpinned, an unpinned one closes. */
  closeTabByUser: (tabId: string) => void;
  /** Closes every tab but `keepTabId` and the pinned ones. */
  closeOtherTabs: (keepTabId: string) => void;
  /** Closes every tab that is not pinned. */
  closeAllTabs: () => void;
  /** Moves a tab to the end of the pinned group; no-op for the launcher or an already pinned tab. */
  pinTab: (tabId: string) => void;
  /** Moves a tab to the start of the unpinned group. */
  unpinTab: (tabId: string) => void;
  /** Moves a tab to `toIndex`, clamped to its own group (pinned and unpinned never mix). */
  moveTab: (tabId: string, toIndex: number) => void;
  /** Reopens the most recently closed tab (browser-style Cmd+Shift+T), at its old position. */
  reopenClosedTab: () => Promise<boolean>;
  setActiveFile: (path: string) => void;
  setActiveTab: (tabId: string) => void;
  /** Navigates the active tab in place; its fallbacks (a plugin view or a pinned active tab) take
   *  the link semantics through `openFileFromLink` and return what it did. */
  navigateToFile: (path: string) => Promise<void | LinkOpenOutcome>;
  /** The active tab's own back history; with none, its opener (`backTabOf`). */
  navigateBack: () => Promise<void>;
  /** Back to the tab Navigate back left (`forwardTabOf`), else the own forward history. */
  navigateForward: () => Promise<void>;
  renameOpenFile: (oldPath: string, newPath: string) => void;
  removePathReferences: (path: string) => void;
  removePathsWithPrefix: (prefix: string) => void;
  rewritePathPrefix: (oldPrefix: string, newPrefix: string) => void;
  restoreSession: (
    tabs: SessionTab[],
    activeIndex: number | null,
    prefetchedActiveFile?: FileContent | null,
  ) => Promise<void>;
  updateContent: (path: string, content: string) => void;
  updateFrontmatter: (path: string, frontmatter: string | null) => void;
  /** `stamped`: `diskContent` is the text Writer stamped (`WriteResult.written`), so its two keys
   *  are taken into the buffer's front matter. Only the save's own answer says so: any other
   *  caller (git's apply) hands over text the buffer did not send. */
  markSaved: (
    path: string,
    diskContent: string,
    hasNewerChanges?: boolean,
    stamped?: boolean,
  ) => void;
  setSaveError: (path: string, error: string | null) => void;
  setBaseTabView: (tabId: string, view: string | undefined) => void;
  /** Persists a graph tab's own state (camera, pins) in its location, restored with the session. */
  setGraphTabState: (tabId: string, state: Partial<Omit<GraphLocation, "kind">>) => void;
  reloadFromDisk: (path: string, rawContent: string) => void;
  updateScrollPos: (path: string, pos: number) => void;
  updateCursorPos: (path: string, pos: number) => void;
  /** The store mirror of the live editor's selection; null clears it (collapse, swap, reload). */
  updateSelections: (path: string, selections: readonly SelectionRange[]) => void;
}

type EditorStateSetter = (
  partial:
    | EditorState
    | Partial<EditorState>
    | ((state: EditorState) => EditorState | Partial<EditorState>),
  replace?: boolean,
) => void;

const pendingLoads = new Map<string, Promise<void>>();
const pendingNavigationVersionByTabId = new Map<string, number>();

// How long openFile waits for a fresh file to finish loading before falling
// back to creating the tab with a "Loading..." placeholder. Below ~100 ms is
// imperceptible, so fast disk reads never flash the spinner.
const OPEN_FILE_GRACE_MS = 40;

let tabSequence = 0;

function createTabId() {
  tabSequence += 1;
  return `tab-${tabSequence}`;
}

export function createLauncherTab(id = createTabId()): Tab {
  return { id, location: { kind: "launcher" }, back: [], forward: [] };
}

/** A tab for a workspace file: the location kind is decided by the page-kind registry
 *  (`locationForPath`), so a `.base` opens as a table and everything else as a document. */
export function createFileTab(path: string, id = createTabId()): Tab {
  return { id, location: locationForPath(path), back: [], forward: [] };
}

export function createSettingsTab(id = createTabId()): Tab {
  return { id, location: { kind: "settings" }, back: [], forward: [] };
}

export function createTasksTab(id = createTabId()): Tab {
  return { id, location: { kind: "tasks" }, back: [], forward: [] };
}

/** A tab for the global graph, optionally centered on a vault-relative note. */
export function createGraphTab(
  target: { center?: string; depth?: number } = {},
  id = createTabId(),
): Tab {
  return { id, location: withGraphState({ kind: "graph" }, target), back: [], forward: [] };
}

export function createPluginViewTab(
  target: { leafId: string; title: string },
  id = createTabId(),
): Tab {
  return { id, location: { kind: "plugin-view", ...target }, back: [], forward: [] };
}

/** A tab for a file a plugin's view shows (a plugin-created leaf adopted as a tab). */
export function createPluginFileTab(
  target: { path: string; viewType: string },
  id = createTabId(),
): Tab {
  return { id, location: { kind: "plugin-file", ...target }, back: [], forward: [] };
}

/** A tab for `location`, whatever its kind: what the page-kind registry opens generically
 *  (`openLocationTab`), so a new page kind needs no `create*Tab` of its own. */
export function createTab(location: Location, id = createTabId()): Tab {
  return { id, location, back: [], forward: [] };
}

/** A tab for the diff of a chat's changed notes, scrolled to `focus`. */
export function createSessionChangesTab(
  target: { chatId: string; focus?: string },
  id = createTabId(),
): Tab {
  return { id, location: { kind: "session-changes", ...target }, back: [], forward: [] };
}

const EMPTY_STATS: DocumentStats = { words: 0, characters: 0, paragraphs: 0 };

/** A copy of `files` with a loading entry for `path`, or `undefined` when none is needed:
 *  already present, or the path is not a text document (a `.base` is rendered by its own kind). */
function withLoadingEntry(
  files: Map<string, OpenFile>,
  path: string,
  asText = false,
): Map<string, OpenFile> | undefined {
  if (files.has(path) || !(asText || opensAsDocument(path))) return undefined;
  return new Map(files).set(path, createLoadingFile(path));
}

function createLoadingFile(path: string): OpenFile {
  return {
    path,
    frontmatter: null,
    content: "",
    title: "",
    titleSource: "none",
    diskContent: "",
    isDirty: false,
    isLoading: true,
    saveError: null,
    reloadVersion: 0,
    scrollPos: 0,
    cursorPos: 0,
    selections: NO_SELECTION,
    displayDate: null,
    stats: EMPTY_STATS,
  };
}

function withDerivedDate<T extends { frontmatter: string | null }>(file: T) {
  return {
    ...file,
    displayDate: getFrontmatterDisplayDate(
      file.frontmatter,
      dateFormatOptions(useSettingsStore.getState().settings),
    ),
  };
}

// Word/character/paragraph counts are display-only (status bar) and cost a
// full-document pass, so edits refresh them on a trailing timer instead of
// synchronously on every keystroke. Loads and reloads still derive them
// eagerly via `withDerived`.
const STATS_REFRESH_MS = 150;
const statsRefreshTimers = new Map<string, ReturnType<typeof setTimeout>>();

function scheduleStatsRefresh(path: string, set: EditorStateSetter) {
  const pending = statsRefreshTimers.get(path);
  if (pending) clearTimeout(pending);
  statsRefreshTimers.set(
    path,
    setTimeout(() => {
      statsRefreshTimers.delete(path);
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;
        const stats = getDocumentStats(file.content);
        const files = new Map(state.openFiles);
        files.set(path, { ...file, stats });
        return { openFiles: files };
      });
    }, STATS_REFRESH_MS),
  );
}

function withDerived<T extends { frontmatter: string | null; content: string }>(file: T) {
  return {
    ...file,
    displayDate: getFrontmatterDisplayDate(
      file.frontmatter,
      dateFormatOptions(useSettingsStore.getState().settings),
    ),
    stats: getDocumentStats(file.content),
  };
}

function cloneTab(tab: Tab): Tab {
  return { ...tab, back: [...tab.back], forward: [...tab.forward] };
}

/** `tab` after it navigated in place to `location`: the one place a tab's history moves, so a
 *  navigation always drops the jump marks (`cameFrom`, `returnTo`: a jump between tabs holds only
 *  while the tab has not navigated since). The close target (`closeTo`) stays: navigating inside
 *  a tab is not leaving it. */
function navigated(tab: Tab, location: Location, back: Location[], forward: Location[]): Tab {
  const { cameFrom: _from, returnTo: _to, ...rest } = tab;
  return { ...rest, location, back, forward };
}

/** `tab` without any focus mark (`cameFrom`, `returnTo`, `closeTo`): what it keeps once the focus
 *  has left it (`applyFocusRule`) or when it is reopened. */
function withoutFocusMarks(tab: Tab): Tab {
  if (tab.cameFrom === undefined && tab.returnTo === undefined && tab.closeTo === undefined) {
    return tab;
  }
  const { cameFrom: _from, returnTo: _to, closeTo: _close, ...rest } = tab;
  return rest;
}

/** The focus marks hold only while their tab keeps the focus: a write that moves the focus away
 *  (a tab click, a link, a close, a palette) also takes them off the tab left. Applied to every
 *  write of the store's own actions (its `set`), so no action has to remember it and there is one
 *  write. */
function applyFocusRule(prev: EditorState, patch: Partial<EditorState>): Partial<EditorState> {
  if (patch === prev || patch.activeTabId === undefined) return patch;
  if (patch.activeTabId === prev.activeTabId || prev.activeTabId === null) return patch;
  const tabs = patch.tabs ?? prev.tabs;
  const left = tabs.find((tab) => tab.id === prev.activeTabId);
  if (!left || withoutFocusMarks(left) === left) return patch;
  return { ...patch, tabs: tabs.map((tab) => (tab === left ? withoutFocusMarks(tab) : tab)) };
}

/** One store write for a jump between tabs (Navigate back to where a link was clicked, Navigate
 *  forward again): activate `toId`, giving it `mark` (the way to jump back). The tab left loses
 *  its own marks (`applyFocusRule`). */
function jumpToTab(
  set: EditorStateSetter,
  toId: string,
  mark: Pick<Tab, "cameFrom" | "returnTo" | "closeTo">,
) {
  set((state) => {
    const tabs = state.tabs.map((tab) => (tab.id === toId ? { ...tab, ...mark } : tab));
    return { tabs, activeTabId: toId, activeFilePath: deriveActiveFilePath(tabs, toId) };
  });
}

/** The open tab `id` names, if any: an opener or a marked tab may have been closed since. */
function openTabById(tabs: readonly Tab[], id: string | null | undefined): Tab | null {
  return (id != null && tabs.find((candidate) => candidate.id === id)) || null;
}

/** Where Navigate back on `tab` switches to instead of moving in its own history: the tab a link
 *  gesture just came from to focus it (`cameFrom`, first: the most recent step), else, once the
 *  tab's own back history is empty, the tab its link created it from (`opener`); null when
 *  neither is open. */
export function backTabOf(tabs: readonly Tab[], tab: Tab): Tab | null {
  return (
    openTabById(tabs, tab.cameFrom) ??
    (tab.back.length === 0 ? openTabById(tabs, tab.opener) : null)
  );
}

/** Where Navigate forward on `tab` switches to: the tab Navigate back just left for it, while that
 *  tab is still open and `tab` has neither navigated nor lost the focus since. Wins over the tab's
 *  own forward history (it is the most recent step back). */
export function forwardTabOf(tabs: readonly Tab[], tab: Tab): Tab | null {
  return openTabById(tabs, tab.returnTo);
}

/** Can Navigate back do anything on `tab`: the one rule behind the action and its buttons. */
export function canNavigateBack(tabs: readonly Tab[], tab: Tab | null): boolean {
  return tab !== null && (tab.back.length > 0 || backTabOf(tabs, tab) !== null);
}

/** Can Navigate forward do anything on `tab`. */
export function canNavigateForward(tabs: readonly Tab[], tab: Tab | null): boolean {
  return tab !== null && (tab.forward.length > 0 || forwardTabOf(tabs, tab) !== null);
}

/** Where a tab open comes from, and how it shows. */
export interface TabOpenOptions {
  /** The tab the gesture was made in, captured at the gesture (an open that waits on a resolve
   *  or a create). Default: the active tab. Closed since: the active tab. Not active any more (the
   *  user switched meanwhile): the tab goes next to it but is only revealed, never activated. */
  from?: string | null;
  /** Not a gesture: an open the Obsidian plugin API makes on its own, which keeps Obsidian's
   *  behaviour and remembers nothing (no opener, no mark). `"background"`: its
   *  `OpenViewState.active: false`, the tab is added after the active one and revealed, the focus
   *  stays. `"main-tab"`: a main-area leaf the plugin made, appended at the end and shown. */
  plugin?: "background" | "main-tab";
}

/** Which tab an open comes from and whether it may take the focus. */
function openSource(state: EditorState, options: TabOpenOptions) {
  const from = openTabById(state.tabs, options.from);
  const source = from ?? getActiveTab(state);
  const activate =
    options.plugin !== "background" && (from === null || from.id === state.activeTabId);
  return { source, activate };
}

/** The one rule for a newly made tab (a link's new tab, "Open in new tab", a keyed page tab):
 *  right after the tab it comes from, never inside the pinned group (no source: at the end), and
 *  activated, remembering that tab as its `opener` (Navigate back once its history is empty) and
 *  its `closeTo` (closing it returns there while it kept the focus). An active launcher it comes
 *  from is replaced in place instead, with no opener. Not activated (`TabOpenOptions`): revealed
 *  in the strip. A plugin's main tab: appended at the end, shown, nothing remembered. Returns the
 *  state patch, the id the tab got and the launcher it replaced, if any. */
function placeNewTab(
  state: EditorState,
  tab: Tab,
  options: TabOpenOptions,
): { patch: Partial<EditorState>; id: string; replaced?: Tab } {
  if (options.plugin === "main-tab") {
    const tabs = [...state.tabs, tab];
    return {
      id: tab.id,
      patch: { tabs, activeTabId: tab.id, activeFilePath: deriveActiveFilePath(tabs, tab.id) },
    };
  }
  const { source, activate } = openSource(state, options);
  if (activate && source?.location.kind === "launcher") {
    const tabs = state.tabs.map((t) => (t.id === source.id ? { ...tab, id: source.id } : t));
    return {
      id: source.id,
      replaced: source,
      patch: {
        tabs,
        activeTabId: source.id,
        activeFilePath: deriveActiveFilePath(tabs, source.id),
      },
    };
  }
  const remember = source !== null && !options.plugin && source.location.kind !== "launcher";
  const next: Tab = remember
    ? { ...tab, opener: source.id, ...(activate ? { closeTo: source.id } : {}) }
    : tab;
  const index = source
    ? Math.max(getTabIndex(state.tabs, source.id) + 1, pinnedTabCount(state.tabs))
    : state.tabs.length;
  const tabs = [...state.tabs];
  tabs.splice(index, 0, next);
  return {
    id: next.id,
    patch: activate
      ? { tabs, activeTabId: next.id, activeFilePath: deriveActiveFilePath(tabs, next.id) }
      : { tabs, revealedTab: { tabId: next.id } },
  };
}

/** The other half of the rule: a new-tab open whose page is already open in `existing` focuses
 *  it, and Navigate back returns to the tab the open came from (`cameFrom`, until the tab
 *  navigates or the focus leaves it), as does closing it (`closeTo`, until the focus leaves it).
 *  Not activated: revealed. A plugin's open just focuses it. Null when nothing changes. */
function focusExistingTab(
  state: EditorState,
  existing: Tab,
  options: TabOpenOptions,
): Partial<EditorState> | null {
  const { source, activate } = openSource(state, options);
  if (!activate) {
    // A new object per reveal, so a repeat reveal re-scrolls even for the same tab.
    return existing.id === state.activeTabId ? null : { revealedTab: { tabId: existing.id } };
  }
  if (existing.id === state.activeTabId) return null;
  const mark =
    source && !options.plugin && source.location.kind !== "launcher" ? source.id : undefined;
  const tabs = state.tabs.map((t) =>
    t.id === existing.id
      ? { ...withoutFocusMarks(t), ...(mark ? { cameFrom: mark, closeTo: mark } : {}) }
      : t,
  );
  return {
    tabs,
    activeTabId: existing.id,
    activeFilePath: deriveActiveFilePath(tabs, existing.id),
  };
}

function locationPaths(location: Location): string[] {
  return locationBehavior(location).paths(location);
}

function locationPrimaryPath(location: Location): string | null {
  return locationBehavior(location).primaryPath(location);
}

function deriveActiveFilePath(tabs: Tab[], activeTabId: string | null): string | null {
  const activeTab = tabs.find((tab) => tab.id === activeTabId);
  return activeTab ? locationPrimaryPath(activeTab.location) : null;
}

function getTabIndex(tabs: Tab[], tabId: string) {
  return tabs.findIndex((tab) => tab.id === tabId);
}

/** Where a reopened tab goes: its old index, kept inside its own group (pinned or not). */
function reopenIndex(tabs: readonly Tab[], tab: Tab, index: number): number {
  const pinned = pinnedTabCount(tabs);
  return isTabPinned(tab)
    ? Math.min(index, pinned)
    : Math.min(Math.max(index, pinned), tabs.length);
}

function getActiveTab(state: Pick<EditorState, "tabs" | "activeTabId">) {
  return state.tabs.find((tab) => tab.id === state.activeTabId) ?? null;
}

/** The first tab showing `path` the way opening it would (same page kind), optionally restricted
 *  to a group (pinned or not). */
function findTabFor(
  tabs: readonly Tab[],
  path: string,
  group?: (tab: Tab) => boolean,
): Tab | undefined {
  const kind = locationForPath(path).kind;
  return tabs.find(
    (tab) =>
      (!group || group(tab)) &&
      tab.location.kind === kind &&
      locationPrimaryPath(tab.location) === path,
  );
}

/** The pinned tab that already shows `path` the way opening it would (same page kind), if any. */
function findPinnedTabFor(tabs: readonly Tab[], path: string): Tab | undefined {
  return findTabFor(tabs, path, isTabPinned);
}

/** Focuses the pinned tab that shows `path` (opening a file never duplicates it), as any open
 *  that finds its note already open does (`focusExistingTab`: Navigate back returns). */
function focusPinnedTabFor(state: EditorState, path: string, set: EditorStateSetter): boolean {
  const pinned = findPinnedTabFor(state.tabs, path);
  if (!pinned) return false;
  set((current) => focusExistingTab(current, pinned, {}) ?? current);
  return true;
}

function collectReferencedPaths(tabs: Tab[]) {
  const paths = new Set<string>();
  for (const tab of tabs) {
    for (const p of locationPaths(tab.location)) paths.add(p);
    for (const loc of tab.back) for (const p of locationPaths(loc)) paths.add(p);
    for (const loc of tab.forward) for (const p of locationPaths(loc)) paths.add(p);
  }
  return paths;
}

function maybePruneFiles(
  state: Pick<EditorState, "openFiles" | "tabs">,
  nextTabs: Tab[],
  candidatePaths: string[],
) {
  const referenced = collectReferencedPaths(nextTabs);
  let files: Map<string, OpenFile> | null = null;

  for (const path of candidatePaths) {
    if (referenced.has(path)) continue;
    const file = (files ?? state.openFiles).get(path);
    if (!file || file.isDirty) continue;
    cancelSave(path);
    if (!files) files = new Map(state.openFiles);
    files.delete(path);
  }

  return files;
}

function tabPaths(tab: Tab): string[] {
  const paths = new Set<string>();
  for (const p of locationPaths(tab.location)) paths.add(p);
  for (const loc of tab.back) for (const p of locationPaths(loc)) paths.add(p);
  for (const loc of tab.forward) for (const p of locationPaths(loc)) paths.add(p);
  return [...paths];
}

function startNavigation(tabId: string) {
  const nextVersion = (pendingNavigationVersionByTabId.get(tabId) ?? 0) + 1;
  pendingNavigationVersionByTabId.set(tabId, nextVersion);
  return nextVersion;
}

function isNavigationCurrent(tabId: string, version: number) {
  return pendingNavigationVersionByTabId.get(tabId) === version;
}

function rewriteLocation(location: Location, from: string, to: string): Location | null {
  return locationBehavior(location).rewritePath(location as never, from, to) as Location | null;
}

function removeFromLocation(location: Location, path: string): Location | null {
  return locationBehavior(location).removePath(location as never, path) as Location | null;
}

function applyRewriteToTab(tab: Tab, rewrite: (loc: Location) => Location | null): Tab | null {
  const newLocation = rewrite(tab.location);
  if (!newLocation) return null;
  const back = tab.back.map(rewrite).filter((l): l is Location => l !== null);
  const forward = tab.forward.map(rewrite).filter((l): l is Location => l !== null);
  return { ...tab, location: newLocation, back, forward };
}

/** Follows a rename or delete into the reopen stack; an entry whose tab is gone is dropped. */
function rewriteClosedTabs(
  closedTabs: ClosedTab[],
  rewrite: (loc: Location) => Location | null,
): ClosedTab[] {
  return closedTabs.flatMap((entry) => {
    const tab = applyRewriteToTab(entry.tab, rewrite);
    return tab ? [{ ...entry, tab }] : [];
  });
}

/** Is `path` a document: opened as text by default, or held by a `file` location of some tab
 *  (a `.base` opened with "Edit YAML" is a text document in that tab). */
function needsDocument(path: string, tabs: readonly Tab[]): boolean {
  if (opensAsDocument(path)) return true;
  return tabs.some((tab) =>
    [tab.location, ...tab.back, ...tab.forward].some((l) => l.kind === "file" && l.path === path),
  );
}

async function ensureFileLoaded(
  path: string,
  set: EditorStateSetter,
  get: () => EditorState,
  /** Tabs about to be added, so a path only they hold as text (a `.base` as YAML) still loads. */
  pendingTabs: readonly Tab[] = [],
) {
  if (!needsDocument(path, [...get().tabs, ...pendingTabs])) return;
  const existing = get().openFiles.get(path);
  if (existing && !existing.isLoading) return;

  const pending = pendingLoads.get(path);
  if (pending) {
    await pending;
    return;
  }

  if (!existing) {
    set((state) => {
      if (state.openFiles.has(path)) return state;
      const files = new Map(state.openFiles);
      files.set(path, createLoadingFile(path));
      return { openFiles: files };
    });
  }

  const loadPromise = tauri
    .readFile(path)
    .then((raw) => {
      const parsed = parseOpenedFile(path, raw.content);
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;
        const files = new Map(state.openFiles);
        files.set(
          path,
          withDerived({
            ...file,
            path,
            frontmatter: parsed.frontmatter,
            content: parsed.body ?? "",
            title: parsed.title,
            titleSource: parsed.titleSource,
            diskContent: raw.content,
            isLoading: false,
          }),
        );
        return { openFiles: files };
      });
    })
    .catch((error) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;
        const files = new Map(state.openFiles);
        files.delete(path);
        return { openFiles: files };
      });
      throw error;
    })
    .finally(() => {
      pendingLoads.delete(path);
    });

  pendingLoads.set(path, loadPromise);
  await loadPromise;
}

/** The one undo of an open whose first load of `path` failed in tab `tabId` (a new tab, or the
 *  new-tab page `launcher` it turned into). Only while that load is still the tab's latest
 *  navigation and the tab still shows `path`, so a late failure never undoes what the user did
 *  meanwhile: the new-tab page comes back in its place, else the tab closes (focusing the tab it
 *  came from, `closeTab`). */
function undoFailedOpen(
  path: string,
  tabId: string,
  version: number,
  launcher: Tab | null,
  set: EditorStateSetter,
  get: () => EditorState,
) {
  if (!isNavigationCurrent(tabId, version)) return;
  const tab = openTabById(get().tabs, tabId);
  if (!tab || locationPrimaryPath(tab.location) !== path) return;
  if (!launcher) {
    get().closeTab(tabId, { remember: false });
    return;
  }
  set((state) => {
    const tabs = state.tabs.map((t) => (t.id === tabId ? launcher : t));
    const files = maybePruneFiles(state, tabs, [path]);
    return {
      tabs,
      activeFilePath: deriveActiveFilePath(tabs, state.activeTabId),
      ...(files ? { openFiles: files } : {}),
    };
  });
}

/** `current` put back at `previous`'s page after a navigation that failed to load: its location
 *  and history only. Its focus marks stay as they are now (the navigation took the jump marks, a
 *  focus change since took the rest), so a failure never brings back a mark that expired. */
function navigationUndone(current: Tab, previous: Tab): Tab {
  return {
    ...current,
    location: previous.location,
    back: previous.back,
    forward: previous.forward,
  };
}

/** Places `tab` for `path` (`placeNewTab`) with its loading entry in one write, then loads it; a
 *  failed load undoes the open (`undoFailedOpen`) and rethrows. */
async function openNewFileTab(
  tab: Tab,
  path: string,
  options: TabOpenOptions,
  set: EditorStateSetter,
  get: () => EditorState,
  asText = false,
) {
  let id = tab.id;
  let replaced: Tab | null = null;
  set((state) => {
    const placed = placeNewTab(state, tab, options);
    id = placed.id;
    replaced = placed.replaced ?? null;
    const openFiles = withLoadingEntry(state.openFiles, path, asText);
    return { ...placed.patch, ...(openFiles ? { openFiles } : {}) };
  });
  const version = startNavigation(id);
  try {
    await ensureFileLoaded(path, set, get);
  } catch {
    undoFailedOpen(path, id, version, replaced, set, get);
    throw new Error(`Failed to open ${path}`);
  }
}

export const useEditorStore = create<EditorState>((rawSet, get) => {
  // Every write of the store's own actions goes through the focus rule (`applyFocusRule`).
  const set: EditorStateSetter = (partial) =>
    rawSet((state) =>
      applyFocusRule(state, typeof partial === "function" ? partial(state) : partial),
    );
  return {
    openFiles: new Map(),
    tabs: [],
    closedTabs: [],
    activeTabId: null,
    activeFilePath: null,
    revealedTab: null,

    openFile: async (path: string) => {
      const state = get();
      if (focusPinnedTabFor(state, path, set as EditorStateSetter)) return;
      const activeTab = getActiveTab(state);

      if (activeTab?.location.kind === "launcher") {
        await state.replaceTabWithFile(activeTab.id, path);
        return;
      }

      // Reuse the active file (or base) tab by navigating in-place.
      if (activeTab && locationPrimaryPath(activeTab.location) !== null) {
        await state.navigateToFile(path);
        return;
      }

      // No tabs at all — create one.
      const loadPromise = ensureFileLoaded(path, set as EditorStateSetter, get);
      loadPromise.catch(() => {});

      const loadFailedBeforeGrace = await Promise.race([
        loadPromise.then(
          () => false,
          () => true,
        ),
        new Promise<false>((resolve) => setTimeout(() => resolve(false), OPEN_FILE_GRACE_MS)),
      ]);
      if (loadFailedBeforeGrace) return;

      const nextTab = createFileTab(path);
      set((state) => ({
        tabs: [...state.tabs, nextTab],
        activeTabId: nextTab.id,
        activeFilePath: path,
      }));

      try {
        await loadPromise;
      } catch {
        get().closeTab(nextTab.id, { remember: false });
      }
    },

    openCompactFile: async (path: string, prefetched: FileContent | null = null) => {
      // Seed the prefetched content (standalone startup hands the file over
      // in the startup IPC) so the editor mounts loaded; `ensureFileLoaded`
      // then short-circuits on the non-loading entry.
      if (prefetched && prefetched.path === path) {
        const parsed = parseOpenedFile(path, prefetched.content);
        set((state) => {
          const files = new Map(state.openFiles);
          files.set(
            path,
            withDerived({
              ...createLoadingFile(path),
              frontmatter: parsed.frontmatter,
              content: parsed.body ?? "",
              title: parsed.title,
              titleSource: parsed.titleSource,
              diskContent: prefetched.content,
              isLoading: false,
            }),
          );
          return { openFiles: files };
        });
      }

      const previousTabIds = get().tabs.map((tab) => tab.id);
      const loadPromise = ensureFileLoaded(path, set as EditorStateSetter, get);
      loadPromise.catch(() => {});

      const nextTab = createFileTab(path);
      set((state) => {
        const candidatePaths = [
          ...new Set(state.tabs.flatMap((tab) => tabPaths(tab).filter((p) => p !== path))),
        ];
        const filesWithTarget = state.openFiles.has(path)
          ? null
          : new Map(state.openFiles).set(path, createLoadingFile(path));
        const baseState = filesWithTarget ? { ...state, openFiles: filesWithTarget } : state;
        const tabs = [nextTab];
        const prunedFiles = maybePruneFiles(baseState, tabs, candidatePaths);
        return {
          tabs,
          activeTabId: nextTab.id,
          activeFilePath: path,
          ...(prunedFiles
            ? { openFiles: prunedFiles }
            : filesWithTarget
              ? { openFiles: filesWithTarget }
              : {}),
        };
      });

      for (const tabId of previousTabIds) {
        pendingNavigationVersionByTabId.delete(tabId);
      }

      try {
        await loadPromise;
      } catch {
        get().closeTab(nextTab.id, { remember: false });
      }
    },

    // Always create a fresh tab for `path`, even if another tab already shows it.
    // The explicit fresh-tab action behind the "Open in new tab" affordances (the sidebar and graph
    // context menus, the "New tab" buttons), reached through `openPath`'s `fresh` option — link
    // gestures go through `openFileFromLink` instead.
    openFileInNewTab: async (path: string, options = {}) => {
      await openNewFileTab(createFileTab(path), path, options, set as EditorStateSetter, get);
    },

    // The link-open path (middle click, Cmd/Ctrl(+Shift)+click). A note already open — a pinned
    // tab included — is focused instead of duplicated (and gets no opener: its own history stays
    // its back); a fresh tab lands right after the tab the link comes from, kept out of the pinned
    // group, and remembers that tab as its opener (`SPECs/link-activation-spec.md`). The plugin
    // API's background open (`activate: false`) keeps the focus and marks the tab in `revealedTab`.
    openFileFromLink: async (path: string, options = {}) => {
      const open: TabOpenOptions = {
        from: options.from,
        ...(options.activate === false ? { plugin: "background" as const } : {}),
      };
      const existing = findTabFor(get().tabs, path);
      if (existing) {
        set((state) => focusExistingTab(state, existing, open) ?? state);
        return "existing";
      }
      await openNewFileTab(createFileTab(path), path, open, set as EditorStateSetter, get);
      return "opened";
    },

    openFileAsTextInNewTab: async (path: string) => {
      const existing = get().tabs.find(
        (tab) => tab.location.kind === "file" && tab.location.path === path,
      );
      if (existing) {
        get().setActiveTab(existing.id);
        return;
      }
      const nextTab = createTab({ kind: "file", path });
      await openNewFileTab(nextTab, path, {}, set as EditorStateSetter, get, true);
    },

    openNewTab: () => {
      const nextTab = createLauncherTab();
      set((state) => ({
        tabs: [...state.tabs, nextTab],
        activeTabId: nextTab.id,
        activeFilePath: null,
      }));
    },

    ensureLauncherTab: () => {
      set((state) => {
        if (state.tabs.length > 0) return state;
        const launcherTab = createLauncherTab();
        return {
          tabs: [launcherTab],
          activeTabId: launcherTab.id,
          activeFilePath: null,
        };
      });
    },

    openOrFocus: (match, factory, options = {}) => {
      const { retarget, ...open } = options;
      set((state) => {
        const found = state.tabs.find(match);
        if (!found) return placeNewTab(state, factory(), open).patch;
        // A re-target is a navigation of that tab (its focus marks go with it).
        const existing = retarget ? navigated(found, retarget, found.back, found.forward) : found;
        const current = retarget
          ? { ...state, tabs: state.tabs.map((t) => (t.id === found.id ? existing : t)) }
          : state;
        return focusExistingTab(current, existing, open) ?? current;
      });
    },

    replaceTabWithFile: async (tabId: string, path: string) => {
      const targetTab = get().tabs.find((tab) => tab.id === tabId);
      if (!targetTab || targetTab.location.kind !== "launcher") {
        await get().openFile(path);
        return;
      }

      const nextTab = createFileTab(path, tabId);
      const version = startNavigation(tabId);

      set((state) => {
        const index = getTabIndex(state.tabs, tabId);
        if (index === -1) return state;
        if (state.tabs[index]?.location.kind !== "launcher") return state;
        const tabs = [...state.tabs];
        tabs[index] = nextTab;
        const openFiles = withLoadingEntry(state.openFiles, path);
        return {
          tabs,
          activeFilePath: state.activeTabId === tabId ? path : state.activeFilePath,
          ...(openFiles ? { openFiles } : {}),
        };
      });

      try {
        await ensureFileLoaded(path, set as EditorStateSetter, get);
      } catch {
        undoFailedOpen(path, tabId, version, targetTab, set as EditorStateSetter, get);
      }
    },

    closeFile: (path: string) => {
      const { activeTabId, tabs } = get();
      const activeTab = activeTabId ? tabs.find((tab) => tab.id === activeTabId) : null;
      if (activeTab && locationPrimaryPath(activeTab.location) === path) {
        get().closeTab(activeTab.id, { remember: false });
        return;
      }

      const targetTab = tabs.find((tab) => locationPrimaryPath(tab.location) === path);
      if (targetTab) get().closeTab(targetTab.id, { remember: false });
    },

    closeTab: (tabId: string, options?: { remember?: boolean }) => {
      set((state) => {
        const index = getTabIndex(state.tabs, tabId);
        if (index === -1) return state;

        const closedTab = state.tabs[index]!;
        // Blank launcher tabs are not worth reopening (browsers skip empty new-tab pages too).
        // A plugin view holds a live leaf that dies with the tab: nothing to reopen.
        const remember =
          options?.remember !== false &&
          closedTab.location.kind !== "launcher" &&
          closedTab.location.kind !== "plugin-view";
        const primary = locationPrimaryPath(closedTab.location);
        const openFile = primary ? state.openFiles.get(primary) : undefined;
        const closedTabs = remember
          ? [
              ...state.closedTabs,
              {
                tab: closedTab,
                index,
                view: openFile
                  ? { cursorPos: openFile.cursorPos, scrollPos: openFile.scrollPos }
                  : null,
              },
            ].slice(-MAX_CLOSED_TABS)
          : state.closedTabs;
        let tabs = state.tabs.filter((tab) => tab.id !== tabId);

        let activeTabId = state.activeTabId;
        if (tabs.length === 0) {
          const launcherTab = createLauncherTab();
          tabs = [launcherTab];
          activeTabId = launcherTab.id;
        } else if (state.activeTabId === tabId) {
          // The tab a link just came from to show this one, while the focus never left it; else a
          // neighbour.
          activeTabId =
            openTabById(tabs, closedTab.closeTo)?.id ??
            tabs[index]?.id ??
            tabs[index - 1]?.id ??
            null;
        }

        const files = maybePruneFiles(state, tabs, tabPaths(closedTab));

        return {
          tabs,
          closedTabs,
          activeTabId,
          activeFilePath: deriveActiveFilePath(tabs, activeTabId),
          ...(files ? { openFiles: files } : {}),
        };
      });

      pendingNavigationVersionByTabId.delete(tabId);
    },

    reopenClosedTab: async () => {
      // Newest first; an entry whose file is gone is dropped and the next older one is tried.
      for (;;) {
        const stack = get().closedTabs;
        const entry = stack[stack.length - 1];
        if (!entry) return false;
        set({ closedTabs: stack.slice(0, -1) });

        const primary = locationPrimaryPath(entry.tab.location);
        const wasOpen = primary !== null && get().openFiles.has(primary);
        if (primary !== null) {
          try {
            await ensureFileLoaded(primary, set as EditorStateSetter, get, [entry.tab]);
          } catch {
            continue;
          }
        }

        // A new id, and no focus marks: they held only while the tab had the focus.
        const reopened: Tab = { ...withoutFocusMarks(entry.tab), id: createTabId() };
        set((state) => {
          // A lone blank launcher tab is replaced rather than left next to the reopened tab.
          const onlyLauncher =
            state.tabs.length === 1 && state.tabs[0]!.location.kind === "launcher";
          const tabs = onlyLauncher ? [] : [...state.tabs];
          tabs.splice(reopenIndex(tabs, reopened, entry.index), 0, reopened);
          // Cursor and scroll come back unless another tab kept the file open meanwhile.
          const file = primary !== null && !wasOpen ? state.openFiles.get(primary) : undefined;
          let openFiles: Map<string, OpenFile> | undefined;
          if (file && entry.view) {
            openFiles = new Map(state.openFiles);
            openFiles.set(primary!, { ...file, ...entry.view });
          }
          return {
            ...(openFiles ? { openFiles } : {}),
            tabs,
            activeTabId: reopened.id,
            activeFilePath: deriveActiveFilePath(tabs, reopened.id),
          };
        });
        return true;
      }
    },

    closeActiveTab: () => {
      const activeTabId = get().activeTabId;
      if (activeTabId) get().closeTabByUser(activeTabId);
    },

    closeTabByUser: (tabId: string) => {
      const tab = get().tabs.find((candidate) => candidate.id === tabId);
      if (!tab) return;
      if (isTabPinned(tab)) get().unpinTab(tabId);
      else get().closeTab(tabId);
    },

    closeOtherTabs: (keepTabId: string) => {
      const { tabs, activeTabId } = get();
      const ids = tabs
        .filter((tab) => tab.id !== keepTabId && !isTabPinned(tab))
        .map((tab) => tab.id);
      // Land on the tab the user asked to keep, not on whichever neighbour survives the closes.
      if (activeTabId !== null && ids.includes(activeTabId)) get().setActiveTab(keepTabId);
      for (const id of ids) get().closeTab(id);
    },

    closeAllTabs: () => {
      const ids = get()
        .tabs.filter((tab) => !isTabPinned(tab))
        .map((tab) => tab.id);
      for (const id of ids) get().closeTab(id);
    },

    pinTab: (tabId: string) => {
      set((state) => {
        const tab = state.tabs.find((candidate) => candidate.id === tabId);
        if (!tab || isTabPinned(tab) || !isTabPinnable(tab)) return state;
        const tabs = state.tabs.filter((candidate) => candidate.id !== tabId);
        tabs.splice(pinnedTabCount(tabs), 0, { ...tab, pinned: true });
        return { tabs };
      });
    },

    unpinTab: (tabId: string) => {
      set((state) => {
        const tab = state.tabs.find((candidate) => candidate.id === tabId);
        if (!tab || !isTabPinned(tab)) return state;
        const tabs = state.tabs.filter((candidate) => candidate.id !== tabId);
        tabs.splice(pinnedTabCount(tabs), 0, { ...tab, pinned: false });
        return { tabs };
      });
    },

    moveTab: (tabId: string, toIndex: number) => {
      set((state) => {
        const from = getTabIndex(state.tabs, tabId);
        if (from === -1) return state;
        const tab = state.tabs[from]!;
        const pinned = pinnedTabCount(state.tabs);
        const [min, max] = isTabPinned(tab) ? [0, pinned - 1] : [pinned, state.tabs.length - 1];
        const to = Math.min(Math.max(toIndex, min), max);
        if (to === from) return state;
        const tabs = [...state.tabs];
        tabs.splice(from, 1);
        tabs.splice(to, 0, tab);
        return { tabs };
      });
    },

    setActiveFile: (path: string) => {
      const tab = get().tabs.find((candidate) => locationPrimaryPath(candidate.location) === path);
      if (!tab) return;
      set({ activeTabId: tab.id, activeFilePath: path });
    },

    setActiveTab: (tabId: string) => {
      const tab = get().tabs.find((candidate) => candidate.id === tabId);
      if (!tab) return;
      set({ activeTabId: tabId, activeFilePath: deriveActiveFilePath(get().tabs, tabId) });
    },

    navigateToFile: async (path: string) => {
      const state = get();
      // A pinned tab already shows the path: focused, and the open reports it as existing so a
      // parked anchor (a heading link) is revealed in place instead of left behind.
      if (focusPinnedTabFor(state, path, set as EditorStateSetter)) return "existing";
      const activeTab = getActiveTab(state);
      if (!activeTab) {
        await state.openFile(path);
        return;
      }
      if (activeTab.location.kind === "launcher") {
        await state.replaceTabWithFile(activeTab.id, path);
        return;
      }
      // A plugin view holds a live leaf (e.g. a chat); navigating over it would destroy it, so the
      // link semantics open a tab next to it instead (dedupe included).
      if (activeTab.location.kind === "plugin-view") {
        return state.openFileFromLink(path);
      }
      // A pinned tab keeps its page: the link semantics open a tab next to it, like a browser's
      // pinned tab (dedupe included).
      if (activeTab.pinned) {
        return state.openFileFromLink(path);
      }
      if (locationPrimaryPath(activeTab.location) === path) return;

      const previousTab = cloneTab(activeTab);
      const nextTab = navigated(
        activeTab,
        locationForPath(path),
        [...activeTab.back, activeTab.location],
        [],
      );

      const version = startNavigation(activeTab.id);

      set((currentState) => {
        const index = getTabIndex(currentState.tabs, activeTab.id);
        if (index === -1) return currentState;
        const tabs = [...currentState.tabs];
        tabs[index] = nextTab;
        const openFiles = withLoadingEntry(currentState.openFiles, path);
        return {
          tabs,
          activeFilePath:
            currentState.activeTabId === activeTab.id ? path : currentState.activeFilePath,
          ...(openFiles ? { openFiles } : {}),
        };
      });

      try {
        await ensureFileLoaded(path, set as EditorStateSetter, get);
      } catch {
        if (!isNavigationCurrent(activeTab.id, version)) return;

        set((currentState) => {
          const index = getTabIndex(currentState.tabs, activeTab.id);
          if (index === -1) return currentState;
          const tabs = [...currentState.tabs];
          tabs[index] = navigationUndone(tabs[index]!, previousTab);
          const files = maybePruneFiles(currentState, tabs, [path]);
          return {
            tabs,
            activeFilePath:
              currentState.activeTabId === activeTab.id
                ? locationPrimaryPath(previousTab.location)
                : currentState.activeFilePath,
            ...(files ? { openFiles: files } : {}),
          };
        });
      }
    },

    replaceTabLocation: async (tabId: string, location: Location) => {
      const tab = get().tabs.find((candidate) => candidate.id === tabId);
      if (!tab) return;
      const path = locationPrimaryPath(location);
      const previousTab = cloneTab(tab);
      const nextTab = navigated(tab, location, [...tab.back, tab.location], []);
      const version = startNavigation(tabId);
      set((state) => {
        const index = getTabIndex(state.tabs, tabId);
        if (index === -1) return state;
        const tabs = [...state.tabs];
        tabs[index] = nextTab;
        const openFiles =
          path && location.kind === "file" ? withLoadingEntry(state.openFiles, path, true) : null;
        return {
          tabs,
          activeFilePath: state.activeTabId === tabId ? path : state.activeFilePath,
          ...(openFiles ? { openFiles } : {}),
        };
      });
      if (!path || location.kind !== "file") return;
      try {
        await ensureFileLoaded(path, set as EditorStateSetter, get);
      } catch {
        if (!isNavigationCurrent(tabId, version)) return;
        set((state) => {
          const index = getTabIndex(state.tabs, tabId);
          if (index === -1) return state;
          const tabs = [...state.tabs];
          tabs[index] = navigationUndone(tabs[index]!, previousTab);
          return {
            tabs,
            activeFilePath:
              state.activeTabId === tabId
                ? locationPrimaryPath(previousTab.location)
                : state.activeFilePath,
          };
        });
      }
    },

    navigateBack: async () => {
      const state = get();
      const activeTab = getActiveTab(state);
      if (!activeTab) return;
      // Back to the tab a link was clicked in (just now, or at the first page of a link-opened tab).
      // This tab stays open, and that tab remembers it for Navigate forward.
      const jump = backTabOf(state.tabs, activeTab);
      if (jump) {
        jumpToTab(set as EditorStateSetter, jump.id, { returnTo: activeTab.id });
        return;
      }
      if (activeTab.back.length === 0) return;

      const targetLocation = activeTab.back[activeTab.back.length - 1]!;
      const previousTab = cloneTab(activeTab);
      const nextTab = navigated(activeTab, targetLocation, activeTab.back.slice(0, -1), [
        activeTab.location,
        ...activeTab.forward,
      ]);
      const targetPath = locationPrimaryPath(targetLocation);
      const version = startNavigation(activeTab.id);

      set((currentState) => {
        const index = getTabIndex(currentState.tabs, activeTab.id);
        if (index === -1) return currentState;
        const tabs = [...currentState.tabs];
        tabs[index] = nextTab;
        return {
          tabs,
          activeFilePath:
            currentState.activeTabId === activeTab.id ? targetPath : currentState.activeFilePath,
        };
      });

      if (!targetPath) return;

      try {
        await ensureFileLoaded(targetPath, set as EditorStateSetter, get);
      } catch {
        if (!isNavigationCurrent(activeTab.id, version)) return;

        set((currentState) => {
          const index = getTabIndex(currentState.tabs, activeTab.id);
          if (index === -1) return currentState;
          const tabs = [...currentState.tabs];
          tabs[index] = navigationUndone(tabs[index]!, previousTab);
          const files = maybePruneFiles(currentState, tabs, [targetPath]);
          return {
            tabs,
            activeFilePath:
              currentState.activeTabId === activeTab.id
                ? locationPrimaryPath(previousTab.location)
                : currentState.activeFilePath,
            ...(files ? { openFiles: files } : {}),
          };
        });
      }
    },

    navigateForward: async () => {
      const state = get();
      const activeTab = getActiveTab(state);
      if (!activeTab) return;
      const returnTab = forwardTabOf(state.tabs, activeTab);
      if (returnTab) {
        // Undo the last Navigate back: switch back to the tab it came from, whose Navigate back
        // returns here again.
        jumpToTab(set as EditorStateSetter, returnTab.id, {
          cameFrom: activeTab.id,
          closeTo: activeTab.id,
        });
        return;
      }
      if (activeTab.forward.length === 0) return;

      const [targetLocation, ...remainingForward] = activeTab.forward;
      const previousTab = cloneTab(activeTab);
      const nextTab = navigated(
        activeTab,
        targetLocation!,
        [...activeTab.back, activeTab.location],
        remainingForward,
      );
      const targetPath = locationPrimaryPath(targetLocation!);
      const version = startNavigation(activeTab.id);

      set((currentState) => {
        const index = getTabIndex(currentState.tabs, activeTab.id);
        if (index === -1) return currentState;
        const tabs = [...currentState.tabs];
        tabs[index] = nextTab;
        return {
          tabs,
          activeFilePath:
            currentState.activeTabId === activeTab.id ? targetPath : currentState.activeFilePath,
        };
      });

      if (!targetPath) return;

      try {
        await ensureFileLoaded(targetPath, set as EditorStateSetter, get);
      } catch {
        if (!isNavigationCurrent(activeTab.id, version)) return;

        set((currentState) => {
          const index = getTabIndex(currentState.tabs, activeTab.id);
          if (index === -1) return currentState;
          const tabs = [...currentState.tabs];
          tabs[index] = navigationUndone(tabs[index]!, previousTab);
          const files = maybePruneFiles(currentState, tabs, [targetPath]);
          return {
            tabs,
            activeFilePath:
              currentState.activeTabId === activeTab.id
                ? locationPrimaryPath(previousTab.location)
                : currentState.activeFilePath,
            ...(files ? { openFiles: files } : {}),
          };
        });
      }
    },

    renameOpenFile: (oldPath: string, newPath: string) => {
      let shouldScheduleSave = false;

      set((state) => {
        const file = state.openFiles.get(oldPath);
        // A tab can reference a path with no loaded document (a `.base`): still re-point it.
        if (
          !file &&
          !state.tabs.some((tab) => tabPaths(tab).includes(oldPath)) &&
          !state.closedTabs.some((entry) => tabPaths(entry.tab).includes(oldPath))
        )
          return state;

        shouldScheduleSave = file?.isDirty ?? false;

        const files = new Map(state.openFiles);
        if (file) {
          files.delete(oldPath);
          files.set(newPath, { ...file, path: newPath });
        }

        const rewrite = (loc: Location) => rewriteLocation(loc, oldPath, newPath);
        const tabs = state.tabs.map((tab) => applyRewriteToTab(tab, rewrite) ?? tab);

        return {
          openFiles: files,
          tabs,
          closedTabs: rewriteClosedTabs(state.closedTabs, rewrite),
          activeFilePath: state.activeFilePath === oldPath ? newPath : state.activeFilePath,
        };
      });

      cancelSave(oldPath);
      if (shouldScheduleSave) scheduleSave(newPath);
    },

    // Drop every reference to `path` from editor state. Used after a delete so
    // tabs, history, openFiles, and pending saves are all cleaned up explicitly
    // instead of relying on the file watcher to fix things up later.
    removePathReferences: (path: string) => {
      set((state) => {
        const transform = (loc: Location) => removeFromLocation(loc, path);
        const tabs = state.tabs
          .map((tab) => applyRewriteToTab(tab, transform))
          .filter((tab): tab is Tab => tab !== null);

        let activeTabId = state.activeTabId;
        if (!tabs.some((tab) => tab.id === activeTabId)) {
          activeTabId = tabs[0]?.id ?? null;
        }

        const files = state.openFiles.has(path) ? new Map(state.openFiles) : null;
        files?.delete(path);

        return {
          tabs,
          closedTabs: rewriteClosedTabs(state.closedTabs, transform),
          activeTabId,
          activeFilePath: deriveActiveFilePath(tabs, activeTabId),
          ...(files ? { openFiles: files } : {}),
        };
      });

      cancelSave(path);

      if (get().tabs.length === 0) {
        get().ensureLauncherTab();
      }
    },

    // Drop every reference to paths starting with `prefix` from editor state.
    // Used after deleting a folder to clean up all contained files.
    removePathsWithPrefix: (prefix: string) => {
      const dirPrefix = prefix.endsWith("/") ? prefix : `${prefix}/`;
      const matches = (p: string) => p === prefix || p.startsWith(dirPrefix);

      const cancelledPaths: string[] = [];

      set((state) => {
        const transform = (loc: Location): Location | null => {
          for (const p of locationPaths(loc)) {
            if (matches(p)) {
              return removeFromLocation(loc, p);
            }
          }
          return loc;
        };
        const tabs = state.tabs
          .map((tab) => applyRewriteToTab(tab, transform))
          .filter((tab): tab is Tab => tab !== null);

        let activeTabId = state.activeTabId;
        if (!tabs.some((tab) => tab.id === activeTabId)) {
          activeTabId = tabs[0]?.id ?? null;
        }

        const files = new Map(state.openFiles);
        for (const path of files.keys()) {
          if (matches(path)) {
            cancelledPaths.push(path);
            files.delete(path);
          }
        }

        return {
          tabs,
          closedTabs: rewriteClosedTabs(state.closedTabs, transform),
          activeTabId,
          activeFilePath: deriveActiveFilePath(tabs, activeTabId),
          openFiles: files,
        };
      });

      for (const path of cancelledPaths) {
        cancelSave(path);
      }

      if (get().tabs.length === 0) {
        get().ensureLauncherTab();
      }
    },

    // Rewrite a path prefix across all tabs, histories, and openFiles.
    // Used after renaming a folder to update all contained file references.
    rewritePathPrefix: (oldPrefix: string, newPrefix: string) => {
      const dirPrefix = oldPrefix.endsWith("/") ? oldPrefix : `${oldPrefix}/`;
      const rewritePath = (p: string) => {
        if (p === oldPrefix) return newPrefix;
        if (p.startsWith(dirPrefix)) return newPrefix + p.slice(oldPrefix.length);
        return p;
      };

      const reschedulePaths: string[] = [];

      set((state) => {
        const transform = (loc: Location): Location | null => {
          let next: Location = loc;
          for (const p of locationPaths(loc)) {
            const rewritten = rewritePath(p);
            if (rewritten !== p) {
              const applied = rewriteLocation(next, p, rewritten);
              if (!applied) return null;
              next = applied;
            }
          }
          return next;
        };
        const tabs = state.tabs
          .map((tab) => applyRewriteToTab(tab, transform))
          .filter((tab): tab is Tab => tab !== null);

        const files = new Map<string, OpenFile>();
        for (const [path, file] of state.openFiles) {
          const newPath = rewritePath(path);
          if (newPath !== path) {
            files.set(newPath, { ...file, path: newPath });
            if (file.isDirty) reschedulePaths.push(newPath);
            cancelSave(path);
          } else {
            files.set(path, file);
          }
        }

        return {
          tabs,
          closedTabs: rewriteClosedTabs(state.closedTabs, transform),
          openFiles: files,
          activeFilePath: state.activeFilePath ? rewritePath(state.activeFilePath) : null,
        };
      });

      for (const path of reschedulePaths) {
        scheduleSave(path);
      }
    },

    restoreSession: async (
      tabs: SessionTab[],
      activeIndex: number | null,
      prefetchedActiveFile: FileContent | null = null,
    ) => {
      const restoredTabs: Tab[] = [];
      const sessionOrder: Tab[] = [];
      // The saved index of each restored tab's opener, resolved to the new ids once all exist.
      const bySavedIndex: (Tab | undefined)[] = [];
      const openers = new Map<Tab, number>();
      for (const sessionTab of tabs) {
        const location = deserializeLocation(sessionTab.location);
        bySavedIndex.push(undefined);
        if (!location) continue;
        const back = sessionTab.back
          .map((l) => deserializeLocation(l))
          .filter((l): l is Location => l !== null);
        const forward = sessionTab.forward
          .map((l) => deserializeLocation(l))
          .filter((l): l is Location => l !== null);
        const tab: Tab = { id: createTabId(), location, back, forward };
        if (sessionTab.pinned === true && isTabPinnable(tab)) tab.pinned = true;
        if (sessionTab.opener !== undefined) openers.set(tab, sessionTab.opener);
        bySavedIndex[bySavedIndex.length - 1] = tab;
        sessionOrder.push(tab);
      }
      for (const [tab, index] of openers) {
        const opener = bySavedIndex[index];
        if (opener && opener !== tab) tab.opener = opener.id;
      }
      // The active index points into the saved order; pinned tabs then move to the front (a stable
      // partition, so a file written by hand or by a future client still gets a contiguous group).
      const savedActiveTab = sessionOrder[activeIndex ?? 0] ?? sessionOrder[0] ?? null;
      restoredTabs.push(
        ...sessionOrder.filter((tab) => isTabPinned(tab)),
        ...sessionOrder.filter((tab) => !isTabPinned(tab)),
      );

      if (restoredTabs.length === 0) {
        set({
          openFiles: new Map(),
          tabs: [],
          activeTabId: null,
          activeFilePath: null,
        });
        get().ensureLauncherTab();
        return;
      }

      const uniquePaths = [
        ...new Set(
          restoredTabs.flatMap((tab) => [
            ...locationPaths(tab.location),
            ...tab.back.flatMap((l) => locationPaths(l)),
            ...tab.forward.flatMap((l) => locationPaths(l)),
          ]),
        ),
      ];
      const activeTab = savedActiveTab;
      const activePath = activeTab ? locationPrimaryPath(activeTab.location) : null;

      // If the bundled `restore_workspace` IPC pre-fetched the active file, seed
      // it directly so the editor can mount with content already in place — no
      // round-trip back to Rust for the most-visible tab.
      const seededActive =
        prefetchedActiveFile && activePath && prefetchedActiveFile.path === activePath
          ? (() => {
              const parsed = parseOpenedFile(activePath, prefetchedActiveFile.content);
              return withDerived({
                ...createLoadingFile(activePath),
                path: activePath,
                frontmatter: parsed.frontmatter,
                content: parsed.body ?? "",
                title: parsed.title,
                titleSource: parsed.titleSource,
                diskContent: prefetchedActiveFile.content,
                isLoading: false,
              });
            })()
          : null;

      set((state) => {
        const files = new Map(state.openFiles);
        for (const path of uniquePaths) {
          if (!files.has(path) && needsDocument(path, restoredTabs))
            files.set(path, createLoadingFile(path));
        }
        if (seededActive && activePath) {
          files.set(activePath, seededActive);
        }

        return {
          openFiles: files,
          tabs: restoredTabs,
          closedTabs: [],
          activeTabId: activeTab?.id ?? null,
          activeFilePath: activePath,
        };
      });

      // Skip the active path if we already seeded it from the prefetch — the
      // remaining background tabs still get loaded in parallel.
      const pathsToLoad = seededActive
        ? uniquePaths.filter((path) => path !== activePath)
        : uniquePaths;

      const results = await Promise.allSettled(
        pathsToLoad.map((path) => ensureFileLoaded(path, set as EditorStateSetter, get)),
      );
      const failedPaths = new Set(
        pathsToLoad.filter((_, index) => results[index]?.status === "rejected"),
      );

      if (failedPaths.size === 0) return;

      let shouldEnsureLauncher = false;
      set((state) => {
        const transform = (loc: Location): Location | null => {
          for (const p of locationPaths(loc)) {
            if (failedPaths.has(p)) return null;
          }
          return loc;
        };
        const nextTabs = state.tabs
          .map((tab) => applyRewriteToTab(tab, transform))
          .filter((tab): tab is Tab => tab !== null);
        const files = new Map(state.openFiles);
        for (const path of failedPaths) files.delete(path);

        const activeTabId = nextTabs.some((tab) => tab.id === state.activeTabId)
          ? state.activeTabId
          : (nextTabs[0]?.id ?? null);
        shouldEnsureLauncher = nextTabs.length === 0;

        return {
          openFiles: files,
          tabs: nextTabs,
          activeTabId,
          activeFilePath: deriveActiveFilePath(nextTabs, activeTabId),
        };
      });

      if (shouldEnsureLauncher) get().ensureLauncherTab();
    },

    updateContent: (path: string, content: string) => {
      const file = get().openFiles.get(path);
      if (!file) return;

      set((state) => {
        const existing = state.openFiles.get(path);
        if (!existing) return state;
        if (existing.content === content && existing.isDirty) return state;

        // The title comes from the frontmatter only, so a body edit never changes it.
        const files = new Map(state.openFiles);
        files.set(path, {
          ...existing,
          content,
          isDirty: true,
        });
        return { openFiles: files };
      });

      noteTyping(path);
      scheduleStatsRefresh(path, set as EditorStateSetter);
      scheduleSave(path);
    },

    updateFrontmatter: (path: string, frontmatter: string | null) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file || file.frontmatter === frontmatter) return state;

        const { title, titleSource } = inferTitle(frontmatter);
        const files = new Map(state.openFiles);
        files.set(
          path,
          withDerivedDate({
            ...file,
            frontmatter,
            title,
            titleSource,
            isDirty: true,
          }),
        );
        return { openFiles: files };
      });

      noteTyping(path);
      scheduleSave(path);
    },

    markSaved: (path: string, diskContent: string, hasNewerChanges = false, stamped = false) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;

        // What reached the disk carries the two values Writer stamped (`WriteResult.written`): the
        // buffer takes them in place, without becoming dirty and outside undo (the front matter
        // is the store's, not the editor's document).
        const frontmatter = stamped ? adoptStamp(file.frontmatter, diskContent) : file.frontmatter;
        const files = new Map(state.openFiles);
        files.set(path, {
          ...(frontmatter === file.frontmatter ? file : withDerivedDate({ ...file, frontmatter })),
          diskContent,
          isDirty: hasNewerChanges,
          saveError: null,
        });
        return { openFiles: files };
      });
    },

    setSaveError: (path: string, error: string | null) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file || file.saveError === error) return state;

        const files = new Map(state.openFiles);
        files.set(path, { ...file, saveError: error });
        return { openFiles: files };
      });
    },

    setBaseTabView: (tabId: string, view: string | undefined) => {
      set((state) => {
        const index = getTabIndex(state.tabs, tabId);
        const tab = state.tabs[index];
        if (!tab || tab.location.kind !== "base" || tab.location.view === view) return state;
        const location: Location = { kind: "base", path: tab.location.path };
        if (view !== undefined) location.view = view;
        const tabs = [...state.tabs];
        tabs[index] = { ...tab, location };
        return { tabs };
      });
    },

    setGraphTabState: (tabId: string, state) => {
      set((current) => {
        const index = getTabIndex(current.tabs, tabId);
        const tab = current.tabs[index];
        if (!tab || tab.location.kind !== "graph") return current;
        const location = withGraphState(tab.location, state);
        if (JSON.stringify(location) === JSON.stringify(tab.location)) return current;
        const tabs = [...current.tabs];
        tabs[index] = { ...tab, location };
        return { tabs };
      });
    },

    reloadFromDisk: (path: string, rawContent: string) => {
      cancelSave(path);
      const parsed = parseOpenedFile(path, rawContent);
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;

        const files = new Map(state.openFiles);
        files.set(
          path,
          withDerived({
            ...file,
            frontmatter: parsed.frontmatter,
            content: parsed.body ?? "",
            title: parsed.title,
            titleSource: parsed.titleSource,
            diskContent: rawContent,
            isDirty: false,
            reloadVersion: file.reloadVersion + 1,
          }),
        );
        return { openFiles: files };
      });
    },

    updateScrollPos: (path: string, pos: number) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file || file.scrollPos === pos) return state;

        const files = new Map(state.openFiles);
        files.set(path, { ...file, scrollPos: pos });
        return { openFiles: files };
      });
    },

    updateCursorPos: (path: string, pos: number) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file || file.cursorPos === pos) return state;

        const files = new Map(state.openFiles);
        files.set(path, { ...file, cursorPos: pos });
        return { openFiles: files };
      });
    },

    updateSelections: (path, selections) => {
      set((state) => {
        const file = state.openFiles.get(path);
        if (!file) return state;
        const same =
          file.selections === selections ||
          (file.selections.length === selections.length &&
            file.selections.every(
              (r, i) => r.from === selections[i]!.from && r.to === selections[i]!.to,
            ));
        if (same) return state;

        const files = new Map(state.openFiles);
        files.set(path, {
          ...file,
          selections: selections.length === 0 ? NO_SELECTION : selections,
        });
        return { openFiles: files };
      });
    },
  };
});

// Wire the save engine to this store. The save module lives in `lib/` and must
// not import `stores/`, so it reads/writes the store through this injected
// accessor instead (see `registerSaveStore`).
registerSaveStore({
  getOpenFile: (path) => useEditorStore.getState().openFiles.get(path),
  markSaved: (path, diskContent, hasNewerChanges, stamped) =>
    useEditorStore.getState().markSaved(path, diskContent, hasNewerChanges, stamped),
  setSaveError: (path, error) => useEditorStore.getState().setSaveError(path, error),
});

/** Writes every dirty open file through the normal save (throttle skipped, features'
 *  before-save work included, a save in flight awaited). Every file is tried; the first failure
 *  is thrown after the others finished. A flusher of the window's close and of "Close
 *  workspace" (`lib/features/before-window-close.ts`). */
export async function flushDirtyFiles(): Promise<void> {
  const dirty = [...useEditorStore.getState().openFiles.entries()]
    .filter(([, file]) => file.isDirty)
    .map(([path]) => path);
  const results = await Promise.allSettled(dirty.map((path) => flushSave(path)));
  const failed = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
  if (failed) throw failed.reason;
}

registerBeforeWindowClose("core.dirty-files", flushDirtyFiles);

export function getEditorSessionSnapshot(state: Pick<EditorState, "tabs" | "activeTabId">) {
  const tabs: SessionTab[] = [];
  let activeIndex: number | null = null;
  // Openers are saved as indexes into the saved list (ids do not survive a restart).
  const savedIndex = new Map<string, number>();
  const openers: [SessionTab, string][] = [];
  state.tabs.forEach((tab) => {
    const location = serializeLocation(tab.location);
    if (!location) return;
    const back = tab.back
      .map((l) => serializeLocation(l))
      .filter((l): l is SerializedLocation => l !== null);
    const forward = tab.forward
      .map((l) => serializeLocation(l))
      .filter((l): l is SerializedLocation => l !== null);
    const index = tabs.length;
    const saved: SessionTab = {
      location,
      back,
      forward,
      ...(isTabPinned(tab) ? { pinned: true } : {}),
    };
    tabs.push(saved);
    savedIndex.set(tab.id, index);
    if (tab.opener !== undefined) openers.push([saved, tab.opener]);
    if (state.activeTabId && tab.id === state.activeTabId) {
      activeIndex = index;
    }
  });
  for (const [saved, openerId] of openers) {
    const index = savedIndex.get(openerId);
    if (index !== undefined) saved.opener = index;
  }
  return { tabs, activeIndex };
}

/** `displayDate` is formatted with `appearance.date-format`: keep every open note's header date in
 *  step with the setting instead of freezing the format the file was loaded with (ADR 2026-12-19
 *  §5). */
useSettingsStore.subscribe((state, previous) => {
  if (
    state.settings["appearance.date-format"] === previous.settings["appearance.date-format"] &&
    state.settings["appearance.date-format-custom"] ===
      previous.settings["appearance.date-format-custom"]
  ) {
    return;
  }
  const format = dateFormatOptions(state.settings);
  useEditorStore.setState((editor) => {
    let changed = false;
    const files = new Map(editor.openFiles);
    for (const [path, file] of files) {
      if (file.isLoading) continue;
      const displayDate = getFrontmatterDisplayDate(file.frontmatter, format);
      if (displayDate !== file.displayDate) {
        files.set(path, { ...file, displayDate });
        changed = true;
      }
    }
    return changed ? { openFiles: files } : editor;
  });
});
