// The searchable text of a result's rows, built once per result (never per keystroke, never while
// the search box is empty). Folded with the app's one normalizer (`prepare` in `@/lib/search-rank`:
// case, accents, `_` and `-`), not a second one.
import { prepare } from "@/lib/search-rank";
import { getFileName } from "@/lib/paths";
import type { BaseQueryResult } from "./types";

const fold = (text: string): string => prepare(text).chars.join("");

/**
 * One folded string per row: the displayed text of the view's own columns (`shown`) and the file
 * name. A space joins them, so a word (which has none) never matches across two cells.
 */
export function indexRows(result: BaseQueryResult, shown: number): string[] {
  return result.rows.map((row) =>
    fold([getFileName(row.path), ...row.cells.slice(0, shown).map((c) => c.display)].join(" ")),
  );
}
