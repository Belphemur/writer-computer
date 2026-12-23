import { useEffect, useRef } from "react";
import { getWorkspaceEventIdentity } from "@/hooks/workspace-api";
import { onIndexChanged, type IndexChangedPayload } from "@/lib/content-search";
import { describeError, logger } from "@/lib/logger";
import { isWorkspaceEventCurrent } from "@/lib/workspace-events";

/**
 * Runs `handler` on every `index://changed` batch of the open workspace while `enabled`. It covers
 * outside changes and Writer's own saves alike, and comes after the index holds them (the watcher's
 * `fs:file-changed` leaves the app's own saves out). The latest `handler` is called; the listener is
 * registered once.
 */
export function useIndexChanged(
  handler: (batch: IndexChangedPayload) => void,
  enabled = true,
): void {
  const latest = useRef(handler);
  useEffect(() => {
    latest.current = handler;
  });
  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    onIndexChanged((batch) => {
      if (disposed || !isWorkspaceEventCurrent(batch, getWorkspaceEventIdentity())) return;
      latest.current(batch);
    }).then(
      (fn) => {
        if (disposed) fn();
        else unlisten = fn;
      },
      (e: unknown) =>
        logger.warn("app", `index changes are not followed: ${describeError(e).message}`),
    );
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [enabled]);
}
