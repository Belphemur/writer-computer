import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { useSettingsStore } from "@/stores/settings-store";
import { emitFileChanged, type FileChangeKind } from "@/lib/features/workspace-events";
import * as editorApi from "./editor-api";
import * as tauri from "@/lib/tauri";
import { claimsExternalChange } from "@/lib/external-changes";
import { cancelSave, holdSaves, isSaveInFlight } from "@/lib/save";
import { isStampOnlyChange } from "@/lib/note-timestamps";
import { isWorkspaceEventCurrent, type WorkspaceIdentity } from "@/lib/workspace-events";
import { getWorkspaceEventIdentity } from "./workspace-api";
import type { WriteResult } from "@/types/fs";

interface FileChangePayload {
  path: string;
  kind: "modified" | "created" | "deleted" | "renamed";
  workspace: WorkspaceIdentity | null;
}

interface IndexCompletePayload {
  workspace: WorkspaceIdentity;
  fileCount: number;
}

const WATCHER_DEBUG = import.meta.env.DEV;

/** Watcher kinds mapped to what features see. A rename reports the new path: `create` also
 *  drops a node whose file is gone, so both halves of a rename are covered. */
function featureEventKind(kind: FileChangePayload["kind"] | undefined): FileChangeKind {
  if (kind === "deleted") return "delete";
  if (kind === "modified") return "modify";
  return "create";
}

/** Paths whose file is being read for an outside change: `true` when another event came meanwhile
 *  (read once more afterwards, so two reads never settle out of order). */
const reading = new Map<string, boolean>();

/**
 * Reads `path` after a change by another program and brings the buffer to it. Saves of the path
 * are held for the read, so a throttled save cannot overwrite the outside edit before it is
 * classified: a stamp-only change (Writer's stamper) is taken in place and the pending save stands
 * (no reload, no lost typing); anything else cancels the pending save and reloads. `diskAtEvent`
 * is what the buffer believed the disk held when the event came: a save that landed meanwhile
 * changes it, and this read is then of the file before that save.
 */
function readOutsideChange(path: string, diskAtEvent: string) {
  if (reading.has(path)) {
    reading.set(path, true);
    return;
  }
  reading.set(path, false);
  const release = holdSaves(path);
  void tauri
    .readFile(path)
    .then((content) => {
      const latest = editorApi.getOpenFiles().get(path);
      if (!latest || content.content === latest.diskContent) return;
      if (isSaveInFlight(path) || latest.diskContent !== diskAtEvent) return;
      if (isStampOnlyChange(latest.diskContent, content.content)) {
        editorApi.markSaved(path, content.content, latest.isDirty, true);
        return;
      }
      cancelSave(path);
      if (WATCHER_DEBUG) console.debug("[watcher] reload-from-disk", path);
      editorApi.reloadFromDisk(path, content.content);
    })
    .catch(() => {})
    .finally(() => {
      release();
      const again = reading.get(path);
      reading.delete(path);
      if (again) {
        const file = editorApi.getOpenFiles().get(path);
        if (file && !isSaveInFlight(path)) readOutsideChange(path, file.diskContent);
      }
    });
}

export function useFileWatcher() {
  useEffect(() => {
    const unlistenFile = listen<FileChangePayload>("fs:file-changed", (event) => {
      const { path, kind, workspace } = event.payload;
      if (!isWorkspaceEventCurrent(workspace, getWorkspaceEventIdentity())) return;
      if (WATCHER_DEBUG) console.debug("[watcher] fs:file-changed", kind, path);
      useWorkspaceStore.getState().bumpSidebarMetadataVersion();
      void emitFileChanged(featureEventKind(kind), path);
      const openFiles = editorApi.getOpenFiles();
      const file = openFiles.get(path);

      if (!file) return;
      if (kind === "deleted") return;
      // a feature that wrote the file itself (git's sync) hands the change to the editor its own
      // way; asked before the in-flight check, so its change is never dropped behind a save
      if (claimsExternalChange(path, kind)) return;
      if (isSaveInFlight(path)) return;

      readOutsideChange(path, file.diskContent);
    });

    const unlistenIndexComplete = listen<IndexCompletePayload>("index:complete", (event) => {
      if (isWorkspaceEventCurrent(event.payload.workspace, getWorkspaceEventIdentity())) {
        useWorkspaceStore.setState((state) => ({
          fileCount: event.payload.fileCount,
          isIndexing: false,
          indexFailed: false,
          sidebarMetadataVersion: state.sidebarMetadataVersion + 1,
        }));
      }
    });

    // The scan or the name mirror failed: "indexing" ends, the index is marked unavailable.
    const unlistenIndexFailed = listen<{ workspace: WorkspaceIdentity }>(
      "index:failed",
      (event) => {
        if (isWorkspaceEventCurrent(event.payload.workspace, getWorkspaceEventIdentity())) {
          useWorkspaceStore.setState({ isIndexing: false, indexFailed: true });
        }
      },
    );

    const unlistenSidebarMetadata = listen<WriteResult>("sidebar:metadata-changed", (event) => {
      const { bumpSidebarMetadataVersion, updateEntryModifiedAt } = useWorkspaceStore.getState();
      bumpSidebarMetadataVersion();
      updateEntryModifiedAt(event.payload.path, event.payload.modified_at);
    });

    const unlistenSettings = listen<WorkspaceIdentity>("settings:changed", (event) => {
      if (!isWorkspaceEventCurrent(event.payload, getWorkspaceEventIdentity())) return;
      void useSettingsStore.getState().loadSettings();
    });

    // The watcher could not start (on Linux, usually the inotify limit): the message says how to fix it.
    const unlistenWatchFailed = listen<{ message: string; workspace: WorkspaceIdentity }>(
      "fs:watch-failed",
      (event) => {
        if (!isWorkspaceEventCurrent(event.payload.workspace, getWorkspaceEventIdentity())) return;
        showEditorNotice(event.payload.message, { sticky: true });
      },
    );

    const unlistenDir = listen<FileChangePayload>("fs:directory-changed", (event) => {
      const { path, kind, workspace } = event.payload;
      if (!isWorkspaceEventCurrent(workspace, getWorkspaceEventIdentity())) return;
      if (WATCHER_DEBUG) console.debug("[watcher] fs:directory-changed", path);
      void emitFileChanged(featureEventKind(kind), path);
      const { root, expandedDirs, invalidatePath, refreshDirectory, bumpSidebarMetadataVersion } =
        useWorkspaceStore.getState();
      bumpSidebarMetadataVersion();

      // For visible directories (expanded or root), refresh in-place so the
      // old entries stay visible until new data arrives.  Calling
      // invalidatePath first would delete the cache, causing the tree to
      // flash empty while the async refresh is in flight.
      if (expandedDirs.has(path) || path === root) {
        void refreshDirectory(path);
      } else {
        invalidatePath(path);
      }

      const parent = path.substring(0, path.lastIndexOf("/"));
      if (parent) {
        if (expandedDirs.has(parent) || parent === root) {
          void refreshDirectory(parent);
        } else {
          invalidatePath(parent);
        }
      }
    });

    return () => {
      void unlistenFile.then((fn) => fn());
      void unlistenIndexComplete.then((fn) => fn());
      void unlistenIndexFailed.then((fn) => fn());
      void unlistenSidebarMetadata.then((fn) => fn());
      void unlistenSettings.then((fn) => fn());
      void unlistenWatchFailed.then((fn) => fn());
      void unlistenDir.then((fn) => fn());
    };
  }, []);
}
