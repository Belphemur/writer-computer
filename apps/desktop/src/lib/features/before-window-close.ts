// What owes the disk something when the window closes, in one registry (the window's web half of
// the one close path, `SPECs/linux-support-spec.md` "Closing"): the session, the editor's dirty
// files, a feature's pending debounce (Excalidraw's drawings, the agent's chat notes). The close
// flow (`stores/window-close.ts`) awaits `runBeforeWindowClose()` under its one bound, and the
// page's `beforeunload` calls the same function, so nothing is saved by one path and forgotten
// by the other. A flusher must settle (write what is pending) and may throw: the failure is
// counted, never keeps the others from running or the window open.
import { logger } from "@/lib/logger";
import { OwnedRegistry } from "@/lib/owned-registry";

export type OwnedFlusher = { owner: string; run: () => void | Promise<void> };

export const beforeWindowCloseFlushers = new OwnedRegistry<OwnedFlusher>();

/** Adds a flusher; returns the function that removes it. Core registers with the owner `core`;
 *  a feature registers on activation (`ctx.onDispose(...)`) with its `builtin:<id>` owner. */
export function registerBeforeWindowClose(
  id: string,
  run: OwnedFlusher["run"],
  owner = "core",
): () => void {
  return beforeWindowCloseFlushers.add(id, { owner, run });
}

/** Runs every flusher at once and resolves when all settled. Failures are logged as a count
 *  (never a path). */
export async function runBeforeWindowClose(): Promise<void> {
  const all = beforeWindowCloseFlushers.list();
  const results = await Promise.allSettled(all.map(async (f) => f.run()));
  const failed = results.filter((r) => r.status === "rejected").length;
  if (failed > 0) logger.warn("window", `close: ${failed} of ${results.length} flushers failed`);
}
