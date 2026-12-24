// The typed client of the feature's one Tauri command. The generated `bindings.ts` owns the route, the
// argument names and the types; this is its only importer.
import { commands } from "./bindings";

/** Creates an empty drawing in `folder` (vault-relative, empty for the vault itself) under the first
 *  free name, never over a file. Answers its vault-relative path. */
export function drawingNew(folder: string): Promise<string> {
  return commands.drawingNew(folder);
}
