// What the "New …" commands of the features whose files have a tab of their own share (a drawing, a
// chart): where the file goes, and showing it.
import { openPath } from "@/lib/link-activation";
import { getParentDir } from "@/lib/paths";
import { useEditorStore } from "@/stores/editor-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

/** The folder of the open note, else the workspace root. */
export function newFileFolder(): string | null {
  const active = useEditorStore.getState().activeFilePath;
  if (active) return getParentDir(active);
  return useWorkspaceStore.getState().root;
}

/** Lists the file just created in `folder` in the sidebar and opens it. */
export async function showNewFile(path: string, folder: string): Promise<void> {
  await useWorkspaceStore.getState().refreshDirectory(folder);
  await openPath(path, "current");
}
