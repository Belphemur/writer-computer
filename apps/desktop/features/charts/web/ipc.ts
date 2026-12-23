// The typed client of the charts Rust half: `chart_table`, what a chart draws or its problems
// (SPECs/charts-spec.md, "Phase 3a as built"). The generated `bindings.ts` owns the route, the
// argument names and the types; this is its only importer, and the rest of the web half calls the
// wrapper below.
import { commands } from "./bindings";
import type { ChartTable } from "./bindings";

// The generated wire types, named once for the rest of the web half.
export type {
  Aggregate,
  Axis,
  ChartLook,
  ChartReady,
  ChartSource,
  ChartTable,
  ChartType,
  Column,
  ColumnType,
  DatumWire,
  DrawnRow,
  DrawnSeries,
  Problem,
} from "./bindings";

/** What the chart at `path` (vault-relative) draws: never the file itself, which only Rust reads.
 *  Rejects when the call is wrong (no vault, no such chart); a chart that cannot be drawn answers
 *  `problems`. */
export function chartTable(path: string): Promise<ChartTable> {
  return commands.chartTable(path);
}
