// The "New …" commands of the features whose files have a tab of their own (a drawing, a chart): next
// to the open note (palette) or in the folder that was right-clicked (sidebar), opened in its tab.
// Rust picks the name and writes the file, never over another (`vault_edit::create_new_file`).
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { openPath } from "@/lib/link-activation";
import { logger } from "@/lib/logger";
import { absoluteInVault, getParentDir, relativeInVault } from "@/lib/paths";
import { useEditorStore } from "@/stores/editor-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

/** The folder of the open note, else the workspace root. */
export function newFileFolder(): string | null {
  const active = useEditorStore.getState().activeFilePath;
  if (active) return getParentDir(active);
  return useWorkspaceStore.getState().root;
}

/** Makes a new file in `folder` (absolute) with the feature's command `create`, which takes a folder
 *  and answers a path (both vault-relative), lists it in the sidebar and opens it. `noun` is what the
 *  user is told could not be created, or, when the file is there, opened. */
export async function createNewFile(
  folder: string,
  noun: string,
  create: (folder: string) => Promise<string>,
): Promise<void> {
  // an error's message can hold a path of the vault: it is not logged
  const failed = (what: string) => {
    logger.warn("new-file", `a new ${noun} could not be ${what}`);
    showEditorNotice(`The ${noun} could not be ${what}`);
  };
  let path: string;
  try {
    const root = getWorkspaceRoot();
    // with its slash, so the vault itself is the empty path
    const inVault = root === null ? null : relativeInVault(`${folder}/`, root);
    if (root === null || inVault === null) throw new Error("the folder is not in this vault");
    path = absoluteInVault(await create(inVault), root);
  } catch {
    return failed("created");
  }
  try {
    await useWorkspaceStore.getState().refreshDirectory(folder);
    await openPath(path, "current");
  } catch {
    failed("opened");
  }
}
