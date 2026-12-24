// What a chart embedded in a note is: `![[Sales.chart]]` alone on a line (an alias after `|` is
// ignored).
import { isChartPath } from "@/lib/paths";
import { embedLineInner, parseWikiLink } from "@/lib/wiki-links";

/** The height of an embedded chart, in pixels, whatever it shows. */
export const CHART_EMBED_HEIGHT = 320;

/** The link path of the chart a whole line embeds, as written, or null. */
export function parseChartEmbedLine(text: string): string | null {
  const inner = embedLineInner(text);
  const path = inner === null ? "" : parseWikiLink(inner).path;
  return isChartPath(path) ? path : null;
}
