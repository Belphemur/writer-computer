// Answers of `chart_table`, as the view gets them.
import type {
  ChartLook,
  ChartReady,
  ChartType,
  ColumnType,
  DatumWire,
  DrawnSeries,
} from "../../web/ipc";
import type { ChartTheme } from "../../web/lib/theme";

export const series = (
  name: string,
  type: ChartType = "bar",
  axis: DrawnSeries["axis"] = "left",
): DrawnSeries => ({ name, field: name, group: null, aggregate: null, type, axis });

export function table(
  look: Partial<ChartLook> & { type: ChartType },
  xType: ColumnType,
  drawn: DrawnSeries[],
  rows: [DatumWire, ...(number | null)[]][],
  rest: Partial<ChartReady> = {},
): ChartReady & { state: "ready" } {
  return {
    state: "ready",
    look: { stack: false, title: null, xLabel: null, yLabel: null, legend: true, ...look },
    source: { link: "[[Budget#^sales]]", kind: "table", path: "Notes/Budget.md" },
    columns: [],
    x: { name: "x", type: xType },
    series: drawn,
    rows: rows.map(([x, ...values]) => ({ x, values })),
    warnings: [],
    ...rest,
  };
}

export const THEME: ChartTheme = {
  text: "rgb(1, 1, 1)",
  muted: "rgb(2, 2, 2)",
  faint: "rgb(3, 3, 3)",
  line: "rgb(4, 4, 4)",
  background: "rgb(255, 255, 255)",
  font: "sans-serif",
  palette: ["#ff0000", "#00ff00", "#0000ff"],
};
