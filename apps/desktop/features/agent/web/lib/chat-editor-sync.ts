/**
 * Chat notes live in hidden folders the file watcher never sees, so after the pane writes one it
 * reloads the note itself when it is open in an editor tab (spec section 9, "Autosave").
 */
import { followFileMove, getOpenFile, reloadFromDisk } from "@/hooks/editor-api";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { logger } from "@/lib/logger";
import { readFile } from "@/lib/tauri";

const absolute = (root: string, relativePath: string) =>
  `${root.replace(/\/+$/, "")}/${relativePath}`;

export async function reloadChatNoteIfOpen(relativePath: string): Promise<boolean> {
  const root = getWorkspaceRoot();
  if (!root) return false;
  const abs = absolute(root, relativePath);
  if (!getOpenFile(abs)) return false;
  const file = await readFile(abs);
  reloadFromDisk(abs, file.content);
  return true;
}

/**
 * A chat note was renamed (its file name follows its title, in Rust), and nothing watches the
 * hidden folder, so everything here that holds the note by path follows it, as after a rename in
 * the sidebar: the editor tab (and with it the saved tab session, the closed-tab list and the
 * device tab list) and a pinned file. The tab's text is read again: the rename comes with a new
 * title in the note, and a tab left on the old text would write it back. Safe to call twice and
 * when nothing shows the note.
 */
export function followChatNoteRename(from: string, to: string): void {
  const root = getWorkspaceRoot();
  if (!root || from === to) return;
  const [oldAbs, newAbs] = [absolute(root, from), absolute(root, to)];
  followFileMove(oldAbs, newAbs);
  reloadChatNoteIfOpen(to).catch((e: unknown) =>
    logger.warn("agent", `could not reload the renamed chat note: ${String(e)}`),
  );
}
