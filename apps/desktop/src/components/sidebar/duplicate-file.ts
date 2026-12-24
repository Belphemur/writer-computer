import * as tauri from "@/lib/tauri";
import { getOpenFile } from "@/hooks/editor-api";
import { serializeDocument } from "@/lib/frontmatter";

/**
 * Write a copy of the source file beside it. Rust picks the name (`note copy.md`,
 * `note copy 2.md`, ...) and never writes over another file (`duplicate_file`).
 *
 * If the source file is currently open and dirty, the in-memory editor state
 * (frontmatter + body + title) is used so the duplicate matches what the user
 * actually sees, rather than the older disk content. Clean / unopened files
 * are duplicated straight from disk.
 *
 * Returns the new file path on success.
 */
export async function duplicateFile(sourcePath: string): Promise<string> {
  const openFile = getOpenFile(sourcePath);
  const content =
    openFile && openFile.isDirty && !openFile.isLoading
      ? serializeDocument(openFile.frontmatter, openFile.content)
      : (await tauri.readFile(sourcePath)).content;
  return tauri.duplicateFile(sourcePath, content);
}
