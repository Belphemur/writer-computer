import { useMemo } from "react";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { toAbsolutePath } from "../lib/paths";
import { activateLink, openPath, wikiLinkTarget, type WikiLinkReport } from "@/lib/link-activation";
import type { CellActions } from "./cell-view";
import { errorMessage } from "@/lib/error-message";

/** Cells never replace the Bases view: every gesture, a plain click included, opens a new tab. */
const CELL_INTENT = "new-tab-active";

/**
 * What clicking a link or file cell does: open the target in a new main tab through the link
 * activation module. Failures (no workspace, a link that resolves to nothing) are reported with
 * `notify`, never ignored.
 */
export function useCellActions(notify: (kind: "error", message: string) => void): CellActions {
  return useMemo<CellActions>(() => {
    const openAbsolute = (absolute: string) =>
      openPath(absolute, CELL_INTENT).catch((e) =>
        notify("error", `Could not open ${absolute}: ${errorMessage(e)}`),
      );
    return {
      openFile: (relativePath) => {
        const root = getWorkspaceRoot();
        if (!root) return notify("error", "No workspace is open");
        void openAbsolute(toAbsolutePath(root, relativePath));
      },
      openLink: ({ target, resolved }) => {
        const root = getWorkspaceRoot();
        if (!root) return notify("error", "No workspace is open");
        if (resolved) {
          void openAbsolute(toAbsolutePath(root, resolved));
          return;
        }
        const report: WikiLinkReport = (problem, raw, error) => {
          if (problem === "unresolved") notify("error", `"${raw}" was not found in the vault`);
          else if (problem === "open-failed")
            notify("error", `Could not open "${raw}": ${errorMessage(error)}`);
          else notify("error", `Could not resolve "${raw}": ${errorMessage(error)}`);
        };
        activateLink(
          wikiLinkTarget(target, () => null, undefined, report),
          CELL_INTENT,
        );
      },
    };
  }, [notify]);
}
