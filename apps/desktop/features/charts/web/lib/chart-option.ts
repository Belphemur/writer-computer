// From what Rust answers (`ChartTable`, state `ready`) to an ECharts option: the one translation,
// pure, for the tab, the embed, the full screen and (phase 4) the image. Every key that depends on
// the chart is always written, so a new option merged over the last one leaves nothing behind.
import type { ChartReady, ChartType, DatumWire, DrawnRow, DrawnSeries } from "../ipc";
import type { ChartOption, SeriesOption } from "./echarts-lib";
import type { ChartTheme } from "./theme";

/** Up to here every point shows its marker and every bar its edge. */
const SPARSE_ROWS = 60;
/** From here ECharts draws a series' bars or points as one shape. */
const LARGE_ROWS = 2000;
const DAY = 86_400_000;

/** The x axis of a chart. `category`: one place per row, whatever its name, so two rows with the
 *  same `x` stay two. */
export type XAxis = "category" | "time" | "value";

export interface Plot {
  axis: XAxis;
  /** The rows in the order they are drawn: by time on a time axis, else as given. */
  rows: DrawnRow[];
  series: DrawnSeries[];
}

/** A date of the wire (local wall clock, `2026-01-31` or `2026-01-31T10:00:00`) as the UTC instant
 *  with the same clock, or null. The chart runs on UTC (`useUTC`), so the axis shows the wall clock
 *  as written and no day has 23 hours. */
export function wallClock(x: DatumWire): number | null {
  if (typeof x !== "string") return null;
  const t = Date.parse(x.includes("T") ? `${x}Z` : `${x}T00:00:00Z`);
  return Number.isNaN(t) ? null : t;
}

/** What a chart draws and against which x axis. */
export function plotOf(table: ChartReady): Plot {
  const { look, x, rows } = table;
  // A pie draws its first series.
  const series = look.type === "pie" ? table.series.slice(0, 1) : table.series;
  const scatter = look.type === "scatter";
  if (scatter && x.type === "number") return { axis: "value", rows, series };
  if (look.type !== "pie" && x.type === "date") {
    const times = rows.map((r) => wallClock(r.x));
    // Bars and stacks of one moment would cover each other on a time axis: those rows are categories.
    const apart = scatter || new Set(times).size === times.length;
    if (apart && !times.includes(null)) {
      const order = rows.map((_, i) => i).sort((a, b) => times[a]! - times[b]! || a - b);
      return { axis: "time", rows: order.map((i) => rows[i]!), series };
    }
  }
  return { axis: "category", rows, series };
}

/** Nothing to draw: the source has no rows, or no drawn series has a value. */
export function isEmptyChart(table: ChartReady): boolean {
  const { rows, series } = plotOf(table);
  return !rows.some((r) => series.some((_, i) => r.values[i] != null));
}

/** What this chart leaves out by its form, beside the warnings of the data. */
export function formWarnings(table: ChartReady): string[] {
  if (table.look.type !== "pie") return [];
  const below = table.rows.filter((r) => (r.values[0] ?? 0) < 0).length;
  if (below === 0) return [];
  return [`${below} ${below === 1 ? "value" : "values"} below zero left out of the pie`];
}

/** Two tables with the same key differ in their data only: the new option is merged over the old
 *  one and the zoom and the hidden series stay. */
export function structureKey(table: ChartReady): string {
  const { axis, series } = plotOf(table);
  return JSON.stringify([
    table.look.type,
    axis,
    series.map((s) => [s.name, s.type, s.axis]),
    table.look.stack,
  ]);
}

/** `x` as a category or a slice is named. */
export function xLabel(x: DatumWire, isDate: boolean, formatDate: (iso: string) => string): string {
  return isDate && typeof x === "string" ? formatDate(x) : String(x ?? "");
}

export interface OptionContext {
  theme: ChartTheme;
  /** Zoom, pan and tooltips; without them it is a picture. */
  interactive: boolean;
  formatDate: (iso: string) => string;
  /** The tooltip of a hovered point: an element, never markup (`lib/tooltip.ts`). */
  tooltip?: (params: unknown) => HTMLElement;
}

export function chartOption(table: ChartReady, context: OptionContext): ChartOption {
  const { look } = table;
  const { theme, interactive } = context;
  const plot = plotOf(table);
  const pie = look.type === "pie";
  return {
    animation: false,
    useUTC: true,
    backgroundColor: "transparent",
    color: theme.palette,
    textStyle: { fontFamily: theme.font, color: theme.text },
    title: {
      id: "title",
      show: !!look.title,
      text: look.title ?? "",
      left: 12,
      top: 8,
      textStyle: { color: theme.text, fontSize: 14, fontWeight: 600 },
    },
    legend: {
      id: "legend",
      show: look.legend,
      type: "scroll",
      bottom: 8,
      left: 12,
      right: 12,
      icon: "roundRect",
      itemWidth: 10,
      itemHeight: 10,
      textStyle: { color: theme.muted },
      inactiveColor: theme.faint,
      inactiveBorderColor: theme.faint,
      pageTextStyle: { color: theme.muted },
      pageIconColor: theme.muted,
      pageIconInactiveColor: theme.line,
    },
    tooltip: {
      id: "tooltip",
      show: interactive,
      trigger: pie || look.type === "scatter" ? "item" : "axis",
      confine: true,
      transitionDuration: 0,
      backgroundColor: theme.background,
      borderColor: theme.line,
      textStyle: { color: theme.text, fontSize: 12 },
      ...(context.tooltip ? { formatter: context.tooltip } : {}),
    },
    ...(pie
      ? { series: [pieSeries(table, context)] }
      : {
          grid: {
            id: "grid",
            left: 12,
            right: 20,
            top: look.title ? 44 : 20,
            bottom: look.legend ? 40 : 12,
            // the labels and the axis names stay inside these margins
            outerBoundsMode: "same",
            outerBoundsContain: "all",
          },
          ...axes(table, plot, context),
          dataZoom: interactive
            ? [
                { id: "zoom-x", type: "inside", xAxisIndex: 0, filterMode: "none" },
                ...(look.type === "scatter"
                  ? [
                      {
                        id: "zoom-y",
                        type: "inside" as const,
                        yAxisIndex: sidesOf(plot).map((_, i) => i),
                        filterMode: "none" as const,
                      },
                    ]
                  : []),
              ]
            : [],
          series: plot.series.map((s, i) => axisSeries(s, i, table, plot, theme)),
        }),
  };
}

/** The value axes in use, the left one first. */
function sidesOf(plot: Plot): DrawnSeries["axis"][] {
  return (["left", "right"] as const).filter((side) => plot.series.some((s) => s.axis === side));
}

function axes(table: ChartReady, plot: Plot, { theme, formatDate }: OptionContext) {
  const { look, x } = table;
  const label = { color: theme.muted, hideOverlap: true };
  const line = { lineStyle: { color: theme.line } };
  const name = { nameTextStyle: { color: theme.muted }, nameLocation: "middle" as const };
  const own = {
    category: {
      type: "category" as const,
      // by place: a repeated name is a second category
      data: plot.rows.map((r) => xLabel(r.x, x.type === "date", formatDate)),
      boundaryGap: plot.series.some((s) => s.type === "bar") || plot.rows.length === 1,
      axisLabel: { ...label, width: 140, overflow: "truncate" as const },
    },
    time: {
      type: "time" as const,
      // dates without a time never get hours between them
      minInterval: plot.rows.some((r) => String(r.x).includes("T")) ? 0 : DAY,
      axisLabel: label,
    },
    value: { type: "value" as const, scale: true, axisLabel: label },
  }[plot.axis];
  return {
    xAxis: {
      id: "x",
      name: look.xLabel ?? "",
      nameGap: 28,
      ...name,
      axisLine: line,
      axisTick: { ...line, show: plot.axis !== "category" },
      splitLine: { ...line, show: plot.axis === "value" },
      ...own,
    },
    yAxis: sidesOf(plot).map((side, i) => ({
      id: `y-${side}`,
      type: "value" as const,
      position: side,
      scale: look.type === "scatter",
      name: i === 0 ? (look.yLabel ?? "") : "",
      nameGap: 40,
      ...name,
      axisLabel: label,
      axisLine: { show: false },
      // one set of grid lines, the first axis'
      splitLine: { ...line, show: i === 0 },
    })),
  };
}

/** Bars and areas pile up with their own kind on their own axis; lines and points never. */
function stackOf(s: DrawnSeries, stacked: boolean): string {
  return stacked && (s.type === "bar" || s.type === "area") ? `${s.type}-${s.axis}` : "";
}

function axisSeries(
  s: DrawnSeries,
  index: number,
  table: ChartReady,
  plot: Plot,
  theme: ChartTheme,
): SeriesOption {
  const { rows } = plot;
  const sparse = rows.length <= SPARSE_ROWS;
  const values = rows.map((r) => r.values[index] ?? null);
  const at = (i: number, v: number | null) =>
    plot.axis === "category"
      ? v
      : [plot.axis === "time" ? wallClock(rows[i]!.x)! : (rows[i]!.x as number), v];
  const stack = stackOf(s, table.look.stack);
  const common = {
    id: `series-${index}`,
    name: s.name,
    yAxisIndex: sidesOf(plot).indexOf(s.axis),
    // at once, never over many frames: at the bounds that takes minutes
    progressive: 0,
  };
  const kind: ChartType = s.type;
  if (kind === "bar") {
    return {
      ...common,
      type: "bar",
      stack,
      data: values.map((v, i) => at(i, v)) as (number | null)[],
      barMaxWidth: 48,
      large: rows.length > LARGE_ROWS,
      largeThreshold: LARGE_ROWS,
      itemStyle: { borderColor: theme.background, borderWidth: sparse ? 1 : 0 },
    };
  }
  if (kind === "scatter") {
    return {
      ...common,
      type: "scatter",
      data: values.map((v, i) => at(i, v)) as (number | null)[],
      symbolSize: sparse ? 9 : 6,
      large: rows.length > LARGE_ROWS,
      largeThreshold: LARGE_ROWS,
    };
  }
  // A point with no neighbour makes no line: without its marker it would not be drawn at all.
  const alone = (i: number) =>
    values[i] !== null && (values[i - 1] ?? null) === null && (values[i + 1] ?? null) === null;
  return {
    ...common,
    type: "line",
    stack,
    data: values.map((v, i) =>
      !sparse && alone(i) ? { value: at(i, v), symbol: "circle" } : at(i, v),
    ) as (number | null)[],
    showSymbol: true,
    symbol: sparse ? "circle" : "none",
    symbolSize: 6,
    connectNulls: false,
    // one point per pixel, the extremes kept
    sampling: "minmax",
    lineStyle: { width: 2 },
    ...(kind === "area" ? { areaStyle: { opacity: stack ? 0.55 : 0.2 } } : {}),
  };
}

function pieSeries(table: ChartReady, { theme, formatDate }: OptionContext): SeriesOption {
  const [series] = table.series;
  return {
    id: "series-0",
    type: "pie",
    name: series?.name ?? "",
    top: table.look.title ? 32 : 0,
    bottom: table.look.legend ? 32 : 0,
    radius: "68%",
    label: { color: theme.muted, overflow: "truncate" },
    labelLine: { lineStyle: { color: theme.line } },
    itemStyle: { borderColor: theme.background, borderWidth: 1 },
    data: table.rows.flatMap((r, i) => {
      const value = r.values[0] ?? null;
      if (value === null || value < 0) return [];
      return [
        {
          name: xLabel(r.x, table.x.type === "date", formatDate),
          value,
          // by place, so two slices with one name are told apart
          itemStyle: { color: theme.palette[i % theme.palette.length] },
        },
      ];
    }),
  };
}
