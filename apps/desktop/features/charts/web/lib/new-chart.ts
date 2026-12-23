// "New chart": an empty chart next to the open note (palette) or in the folder that was right-clicked
// (sidebar), opened in its tab, which lists what the file still has to say. Rust picks the name and
// writes the file, never over another.
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { logger } from "@/lib/logger";
import { showNewFile } from "@/lib/new-file";
import { absoluteInVault, relativeInVault } from "@/lib/paths";
import { chartNew } from "../ipc";

/** `folder` is absolute. */
export async function createChart(folder: string): Promise<void> {
  const root = getWorkspaceRoot();
  // with its slash, so the vault itself is the empty path
  const inVault = root === null ? null : relativeInVault(`${folder}/`, root);
  try {
    if (root === null || inVault === null) throw new Error("the folder is not in this vault");
    const path = absoluteInVault(await chartNew(inVault), root);
    await showNewFile(path, folder);
  } catch {
    // the message can hold a path of the vault
    logger.warn("charts", "a new chart could not be created");
    showEditorNotice("The chart could not be created");
  }
}
