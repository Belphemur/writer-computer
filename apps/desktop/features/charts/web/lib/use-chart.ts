import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useIndexChanged } from "@/hooks/use-index-changed";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { isIndexBuildingError, type IndexChangedPayload } from "@/lib/content-search";
import { debounce } from "@/lib/debounce";
import { errorMessage } from "@/lib/error-message";
import { jsonEqual } from "@/lib/json-equal";
import { describeError, logger } from "@/lib/logger";
import { relativeInVault } from "@/lib/paths";
import { chartTable, type ChartTable } from "../ipc";

/** The quiet period of a burst of index batches, the one of the Bases embeds. */
export const REDRAW_DEBOUNCE_MS = 200;

export type ChartState =
  | { status: "loading" }
  /** The index is still being built: asked again when it reports a change. */
  | { status: "building" }
  | { status: "error"; message: string }
  | { status: "ready"; table: ChartTable };

/** Can this index batch change what the chart draws? A base's rows may come from any file, and a
 *  chart that is not drawn yet may be waiting for any; a note's table changes with the note. */
export function batchTouches(
  batch: Pick<IndexChangedPayload, "full" | "paths">,
  chart: string | null,
  state: ChartState,
): boolean {
  if (batch.full || state.status !== "ready" || state.table.state !== "ready") return true;
  const { source } = state.table;
  if (source.kind !== "table") return true;
  return batch.paths.some((p) => p === chart || p === source.path);
}

/**
 * What the chart at `path` (absolute) draws, kept current: asked again when the chart, its note or
 * anything its base may read reached the index. One request at a time: a change during a request
 * asks once more after it, so an older answer never lands over a newer one and a slow source under
 * steady changes still shows. An inactive tab only remembers that it is stale.
 */
export function useChart(
  path: string,
  isActive: boolean,
): { state: ChartState; retry: () => void } {
  const [held, setHeld] = useState<{ path: string; state: ChartState } | null>(null);
  const state = useMemo<ChartState>(
    () => (held?.path === path ? held.state : { status: "loading" }),
    [held, path],
  );
  const request = useRef({ path, busy: false, again: false });
  const stale = useRef(false);

  const ask = useCallback(() => {
    const mine = request.current;
    if (mine.busy) {
      mine.again = true;
      return;
    }
    mine.busy = true;
    const land = (next: ChartState) => {
      if (request.current !== mine) return; // another path, or unmounted
      mine.busy = false;
      const answer = { path: mine.path, state: next };
      // most batches of a base change none of its rows: an equal answer keeps the one on screen
      setHeld((last) => (jsonEqual(last, answer) ? last : answer));
      if (mine.again) {
        mine.again = false;
        ask();
      }
    };
    const root = getWorkspaceRoot();
    const rel = root === null ? null : relativeInVault(mine.path, root);
    if (rel === null) return land({ status: "error", message: "The chart is not in this vault" });
    chartTable(rel).then(
      (table) => land({ status: "ready", table }),
      (e: unknown) => {
        if (isIndexBuildingError(e)) return land({ status: "building" });
        // The message can hold a path of the vault: it is shown, never logged.
        logger.warn("charts", "a chart's data could not be read");
        land({ status: "error", message: errorMessage(e) });
      },
    );
  }, []);

  useEffect(() => {
    request.current = { path, busy: false, again: false };
    stale.current = false;
    ask();
    return () => {
      request.current = { path, busy: false, again: false };
    };
  }, [path, ask]);

  const redraw = useMemo(() => debounce(ask, REDRAW_DEBOUNCE_MS), [ask]);
  useEffect(() => () => redraw.cancel(), [redraw, path]);

  useIndexChanged((batch) => {
    const root = getWorkspaceRoot();
    // during a request the source on screen may be the one the chart is leaving
    const matters =
      request.current.busy ||
      batchTouches(batch, root === null ? null : relativeInVault(path, root), state);
    if (!matters) return;
    if (isActive) redraw();
    else stale.current = true;
  });

  useEffect(() => {
    if (!isActive || !stale.current) return;
    stale.current = false;
    ask();
  }, [isActive, ask]);

  // Shown as loading at once, unlike a redraw.
  const retry = useCallback(() => {
    setHeld(null);
    ask();
  }, [ask]);

  return { state, retry };
}

/** The log names the class of a renderer failure, never the data it was given. */
export function reportDrawFailure(e: unknown): void {
  logger.error(
    "charts",
    `a chart was not drawn (${e instanceof Error ? e.name : describeError(typeof e).message})`,
  );
}
