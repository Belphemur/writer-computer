import {
  NO_SELECTION,
  canNavigateBack,
  canNavigateForward,
  isTabPinnable,
  isTabPinned,
  useEditorStore,
} from "@/stores/editor-store";
import { openSettings } from "./editor-api";
import type { DocumentStats } from "@/lib/document-stats";

export type { OpenFile, Tab, Location, FileLocation, SessionTab } from "@/stores/editor-store";
export type { ActiveSelection } from "./editor-api";

export { isTabPinned, isTabPinnable, pinnedTabCount } from "@/stores/editor-store";

const EMPTY_STATS: DocumentStats = { words: 0, characters: 0, paragraphs: 0 };

export function useOpenTabs() {
  return useEditorStore((s) => s.tabs);
}

export function useOpenFiles() {
  return useEditorStore((s) => s.openFiles);
}

export function useActiveTabId() {
  return useEditorStore((s) => s.activeTabId);
}

/** The tab a background link open (the Obsidian plugin API's `active: false`) last revealed or
 *  added (`openFileFromLink`); the strip scrolls it into view. */
export function useRevealedTab() {
  return useEditorStore((s) => s.revealedTab);
}

export function useActiveTab() {
  return useEditorStore((s) => s.tabs.find((tab) => tab.id === s.activeTabId) ?? null);
}

export function useActiveFilePath() {
  return useEditorStore((s) => s.activeFilePath);
}

/** The active file's live selection ranges (the store's mirror, empty when collapsed or
 *  swapped away). The list changes identity only when the selection does, not on every keystroke,
 *  so a chip row can subscribe to it; lines and text are read on render through
 *  `getActiveSelections`. */
export function useActiveSelectionRanges() {
  return useEditorStore((s) =>
    s.activeFilePath
      ? (s.openFiles.get(s.activeFilePath)?.selections ?? NO_SELECTION)
      : NO_SELECTION,
  );
}

export function useResolvedDocumentTitle(path: string | null) {
  return useEditorStore((s) => (path ? s.openFiles.get(path)?.title : undefined) ?? "");
}

export function useFileContent(path: string | null) {
  return useEditorStore((s) => (path ? s.openFiles.get(path)?.content : undefined) ?? "");
}

export function useFileStats(path: string | null) {
  return useEditorStore((s) => (path ? s.openFiles.get(path)?.stats : undefined) ?? EMPTY_STATS);
}

export function useOpenFile() {
  return useEditorStore((s) => s.openFile);
}

export function useOpenNewTab() {
  return useEditorStore((s) => s.openNewTab);
}

export function useCloseTab() {
  return useEditorStore((s) => s.closeTab);
}

/** A user close gesture (middle click): unpins a pinned tab, closes an unpinned one. */
export function useCloseTabByUser() {
  return useEditorStore((s) => s.closeTabByUser);
}

export function useCloseOtherTabs() {
  return useEditorStore((s) => s.closeOtherTabs);
}

export function useCloseAllTabs() {
  return useEditorStore((s) => s.closeAllTabs);
}

export function usePinTab() {
  return useEditorStore((s) => s.pinTab);
}

export function useUnpinTab() {
  return useEditorStore((s) => s.unpinTab);
}

export function useMoveTab() {
  return useEditorStore((s) => s.moveTab);
}

/** The active tab's pin state; `null` when there is nothing to pin (no tab, or the new-tab page). */
export function useActiveTabPinState(): "pinned" | "unpinned" | null {
  return useEditorStore((s) => {
    const tab = s.tabs.find((candidate) => candidate.id === s.activeTabId);
    if (!tab || !isTabPinnable(tab)) return null;
    return isTabPinned(tab) ? "pinned" : "unpinned";
  });
}

/** Tabs that Close all would close (everything not pinned). */
export function useUnpinnedTabCount() {
  return useEditorStore((s) => s.tabs.filter((tab) => !isTabPinned(tab)).length);
}

export function useCloseActiveTab() {
  return useEditorStore((s) => s.closeActiveTab);
}

export function useHasClosedTabs() {
  return useEditorStore((s) => s.closedTabs.length > 0);
}

export function useReopenClosedTab() {
  return useEditorStore((s) => s.reopenClosedTab);
}

export function useSetActiveTab() {
  return useEditorStore((s) => s.setActiveTab);
}

export function useNavigateBack() {
  return useEditorStore((s) => s.navigateBack);
}

export function useNavigateForward() {
  return useEditorStore((s) => s.navigateForward);
}

/** Navigate back can act: own back history, or an opener still open (`canNavigateBack`). */
export function useCanNavigateBack() {
  return useEditorStore((s) =>
    canNavigateBack(s.tabs, s.tabs.find((tab) => tab.id === s.activeTabId) ?? null),
  );
}

export function useCanNavigateForward() {
  return useEditorStore((s) =>
    canNavigateForward(s.tabs, s.tabs.find((tab) => tab.id === s.activeTabId) ?? null),
  );
}

export function useIsFileLoading(path: string) {
  return useEditorStore((s) => s.openFiles.get(path)?.isLoading ?? false);
}

export function useFileSaveError(path: string | null) {
  return useEditorStore((s) => (path ? s.openFiles.get(path)?.saveError : null) ?? null);
}

export function useIsActive(path: string) {
  return useEditorStore((s) => s.activeFilePath === path);
}

export function useReloadVersion(path: string | null) {
  return useEditorStore((s) => (path ? (s.openFiles.get(path)?.reloadVersion ?? 0) : 0));
}

/** Opens (or focuses) the Settings tab, optionally at a section id. */
export function useOpenSettingsTab() {
  return openSettings;
}
