import { useWorkspaceStore } from "@/stores/workspace-store";

/** Whether the vault index can answer a search: `building` until the first scan commits
 *  (`index:complete` flips the workspace store, no polling), `failed` when the scan could not
 *  finish (`index:failed`). A failure wins over a build still marked running. */
export type IndexReadiness = "ready" | "building" | "failed";

export function useIndexReadiness(): IndexReadiness {
  const failed = useWorkspaceStore((s) => s.indexFailed);
  const indexing = useWorkspaceStore((s) => s.isIndexing);
  if (failed) return "failed";
  return indexing ? "building" : "ready";
}
