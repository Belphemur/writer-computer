// From what Rust answers (`ChartTable`, state `ready`) to an ECharts option: the one translation,
// pure, for the tab, the embed, the full screen and the image. Every key that depends on
// the chart is always written, so a new option merged over the last one leaves nothing behind.
import type { ChartReady, ChartType, DatumWire, DrawnRow, DrawnSeries } from "../ipc";
import type { ChartOption, SeriesOption } from "./echarts-lib";
import { seriesColor, type ChartTheme } from "./theme";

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

/** Nothing to draw: the source has no rows, or no drawn series has a value (for a pie, a value
 *  above zero: the others have no slice, or one with no angle). */
export function isEmptyChart(table: ChartReady): boolean {
  const { rows, series } = plotOf(table);
  const drawn = (v: number | null | undefined) => v != null && (table.look.type !== "pie" || v > 0);
  return !rows.some((r) => series.some((_, i) => drawn(r.values[i])));
}

/** What a screen reader says of the canvas: the name, the form and the size. */
export function chartLabel(name: string, table: ChartReady): string {
  const { rows, series } = plotOf(table);
  const size = `${series.length} series, ${rows.length} ${rows.length === 1 ? "row" : "rows"}`;
  return `Chart ${name}, ${table.look.type}, ${size}`;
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

/** Ends the name of a slice whose label an earlier slice has: ECharts knows a slice by its name
 *  alone, in the legend too. Never shown (`sliceLabel`). */
const REPEAT = "\0";

export interface Slice {
  /** Its row in the table: a pie leaves some out. */
  row: number;
  /** Unique in the pie. Only a repeated label gets a suffix, so a slice the legend switched off
   *  stays off when the rows change. */
  name: string;
  label: string;
  value: number;
}

/** The slices of a pie, one per row with a value that is not below zero. */
export function pieSlices(table: ChartReady, formatDate: (iso: string) => string): Slice[] {
  const seen = new Map<string, number>();
  return table.rows.flatMap((r, row) => {
    const value = r.values[0] ?? null;
    if (value === null || value < 0) return [];
    const label = xLabel(r.x, table.x.type === "date", formatDate);
    const before = seen.get(label) ?? 0;
    seen.set(label, before + 1);
    return [{ row, name: before === 0 ? label : `${label}${REPEAT}${before}`, label, value }];
  });
}

/** The label in a slice's name; any other name as it is. */
const sliceLabel = (name: string) => name.split(REPEAT, 1)[0]!;

/** The chart's box, in CSS pixels. */
export interface Size {
  width: number;
  height: number;
}

/** The room the texts of the file and the source get in a box of `size`: ECharts cuts none of these
 *  by itself. The one part of an option that depends on the size, so a resize merges only this. */
export function fitOption(table: ChartReady, { width, height }: Size) {
  const cut = (px: number) => ({ width: Math.max(0, px), overflow: "truncate" as const });
  const name = (px: number) => ({ nameTruncate: { maxWidth: Math.max(0, px) } });
  return {
    title: { id: "title", textStyle: cut(width - 24) },
    // half the row, so the legend always has room for one whole entry and its pager
    legend: { id: "legend", textStyle: cut(Math.min(200, width / 2 - 12)) },
    ...(table.look.type === "pie"
      ? {}
      : {
          xAxis: { id: "x", ...name(width * 0.75) },
          yAxis: sidesOf(plotOf(table)).map((side) => ({ id: `y-${side}`, ...name(height * 0.6) })),
        }),
  };
}

/** How large `text` is drawn in `font`: the renderer's own measure (`echarts-lib.ts`). */
export type TextSize = (text: string, font: string) => Size;

export interface OptionContext {
  theme: ChartTheme;
  size: Size;
  /** Zoom, pan and tooltips; without them it is a picture. */
  interactive: boolean;
  /** A file rather than a place in the window: on the theme's background, with no page behind it, and
   *  every name of the legend in it, for a reader who cannot turn its pages. */
  image?: { textSize: TextSize };
  formatDate: (iso: string) => string;
  /** The tooltip of a hovered point: an element, never markup (`lib/tooltip.ts`). */
  tooltip?: (params: unknown) => HTMLElement;
}

/** The legend's sizes, in pixels. Written out though some are ECharts' own: an image counts its rows
 *  with them. */
const LEGEND = {
  font: 12,
  icon: 10,
  /** What the outline of an icon adds to its size, half on each side: ECharts draws one of 2 when
   *  the series has a border, and counts it in the entry's box. */
  outline: 2,
  gap: 10,
  padding: 5,
  side: 12,
  bottom: 8,
};
/** The part of an image its legend may take. 50 series, the most a chart draws, need less. */
const LEGEND_SHARE = 0.6;

/** The legend of an image: rows that wrap, none cut, and the height they take. Names past the room
 *  for them (a pie has no bound of slices) are counted under it, never dropped unsaid. */
function wrappedLegend(
  names: string[],
  { width, height }: Size,
  textWidth: number,
  { theme, image }: OptionContext & { image: { textSize: TextSize } },
) {
  const { gap, padding } = LEGEND;
  const size = (name: string) => image.textSize(sliceLabel(name), `${LEGEND.font}px ${theme.font}`);
  const across = width - 2 * (LEGEND.side + padding);
  const line = Math.ceil(size("0").height) + gap;
  const room = height * LEGEND_SHARE - line;
  // ECharts reads these two as a new row, not as a name
  const shown = names.filter((name) => name !== "" && name !== "\n");
  let x = 0;
  let row = 0;
  let above = 0;
  let rows = 0;
  let fits = 0;
  for (const name of shown) {
    const text = size(name);
    // the icon with the left half of its outline, its distance to the text (5), and the text
    const entry = LEGEND.outline / 2 + LEGEND.icon + 5 + Math.min(textWidth, Math.ceil(text.width));
    if (x > 0 && x + entry > across) {
      above = rows + gap;
      x = row = 0;
    }
    row = Math.max(row, Math.ceil(text.height), LEGEND.icon + LEGEND.outline);
    if (above + row > room) break;
    rows = above + row;
    x += entry + gap;
    fits++;
  }
  const more = shown.length - fits;
  const under = more > 0 ? line : 0;
  return {
    option: {
      type: "plain" as const,
      data: shown.slice(0, fits),
      itemGap: gap,
      padding,
      bottom: LEGEND.bottom + under,
    },
    height: rows + 2 * padding + under,
    more,
  };
}

export function chartOption(table: ChartReady, context: OptionContext): ChartOption {
  const { look } = table;
  const { theme, interactive } = context;
  const plot = plotOf(table);
  const pie = look.type === "pie";
  const fit = fitOption(table, context.size);
  const slices = pie ? pieSlices(table, context.formatDate) : [];
  const { image } = context;
  const wrapped =
    image && look.legend
      ? wrappedLegend(
          pie ? slices.map((s) => s.name) : plot.series.map((s) => s.name),
          context.size,
          fit.legend.textStyle.width,
          { ...context, image },
        )
      : null;
  // what the legend takes of the box, from its bottom
  const below = look.legend ? LEGEND.bottom + (wrapped?.height ?? 24) : 0;
  const title = {
    ...fit.title,
    show: !!look.title,
    text: look.title ?? "",
    left: 12,
    top: 8,
    textStyle: { ...fit.title.textStyle, color: theme.text, fontSize: 14, fontWeight: 600 },
  };
  return {
    animation: false,
    useUTC: true,
    backgroundColor: image ? theme.background : "transparent",
    color: theme.palette,
    textStyle: { fontFamily: theme.font, color: theme.text },
    title: wrapped?.more
      ? [
          title,
          {
            id: "legend-more",
            text: `and ${wrapped.more} more`,
            left: LEGEND.side,
            bottom: LEGEND.bottom,
            padding: LEGEND.padding,
            textStyle: { color: theme.muted, fontSize: LEGEND.font, fontWeight: "normal" },
          },
        ]
      : title,
    legend: {
      ...fit.legend,
      show: look.legend,
      type: "scroll",
      bottom: LEGEND.bottom,
      left: LEGEND.side,
      right: LEGEND.side,
      icon: "roundRect",
      itemWidth: LEGEND.icon,
      itemHeight: LEGEND.icon,
      textStyle: { ...fit.legend.textStyle, color: theme.muted, fontSize: LEGEND.font },
      formatter: sliceLabel,
      inactiveColor: theme.faint,
      inactiveBorderColor: theme.faint,
      pageTextStyle: { color: theme.muted },
      pageIconColor: theme.muted,
      pageIconInactiveColor: theme.line,
      ...wrapped?.option,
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
      ? { series: [pieSeries(table, slices, below, theme)] }
      : {
          grid: {
            id: "grid",
            left: 12,
            right: 20,
            top: look.title ? 44 : 20,
            bottom: look.legend ? below + 8 : 12,
            // the labels and the axis names stay inside these margins
            outerBoundsMode: "same",
            outerBoundsContain: "all",
          },
          ...axes(table, plot, context, fit),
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

/** The dates marked on a time axis: these, or (null) the ones ECharts chooses. Null is written, so a
 *  merge leaves nothing of the last ones. */
function marked(dates: number[] | null) {
  const customValues = dates ?? (null as unknown as undefined);
  return { axisLabel: { customValues }, axisTick: { customValues } };
}

/** The rows' own dates when a time axis is marked with them: few rows. ECharts would mark the first
 *  of each month or year, right beside a bar of the day before, which then reads as the next
 *  period. With many rows it chooses. */
function ownMarks({ axis, rows }: Plot): number[] | null {
  return axis === "time" && rows.length <= SPARSE_ROWS
    ? [...new Set(rows.map((r) => wallClock(r.x)!))]
    : null;
}

/** Do the dates of a time axis have a time of day? */
const isTimed = (rows: DrawnRow[]) => rows.some((r) => String(r.x).includes("T"));

/** The part of an ECharts option that says where the zoom is and what is marked. */
interface Shown {
  dataZoom?: { startValue?: unknown; endValue?: unknown }[];
  xAxis?: { axisLabel?: { customValues?: unknown } }[];
}

/**
 * The option to merge after a draw or a zoom so that a time axis marked with its rows' own dates
 * never shows none: zoomed in between two of them ECharts chooses, and the rows' dates are back once
 * one is in view. Null when nothing changes.
 */
export function marksInView(table: ChartReady, chart: { getOption: () => unknown }) {
  const own = ownMarks(plotOf(table));
  if (!own) return null; // before `getOption`, which copies every row
  const { dataZoom, xAxis } = chart.getOption() as Shown;
  const { startValue: from, endValue: to } = dataZoom?.[0] ?? {};
  if (typeof from !== "number" || typeof to !== "number") return null;
  const inView = own.some((t) => t >= from && t <= to);
  if (inView === (xAxis?.[0]?.axisLabel?.customValues != null)) return null;
  return { xAxis: { id: "x", ...marked(inView ? own : null) } };
}

function axes(
  table: ChartReady,
  plot: Plot,
  { theme, formatDate }: OptionContext,
  fit: ReturnType<typeof fitOption>,
) {
  const { look, x } = table;
  const label = { color: theme.muted, hideOverlap: true };
  const line = { lineStyle: { color: theme.line } };
  const name = { nameTextStyle: { color: theme.muted }, nameLocation: "middle" as const };
  const tick = { ...line, show: plot.axis !== "category" };
  const own = ownMarks(plot);
  const marks = marked(own);
  const timed = isTimed(plot.rows);
  // a row's date as it is written, a mark between two rows as a whole date: a day alone would not
  // say its month
  const written = new Map(own ? plot.rows.map((r) => [wallClock(r.x), String(r.x)]) : []);
  const dateAt = (t: number) =>
    written.get(t) ?? new Date(t).toISOString().slice(0, timed ? 19 : 10);
  const kind = {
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
      minInterval: timed ? 0 : DAY,
      axisLabel: {
        ...label,
        ...marks.axisLabel,
        formatter: own ? (t: number) => formatDate(dateAt(t)) : (null as unknown as undefined),
      },
      axisTick: { ...tick, ...marks.axisTick },
    },
    value: { type: "value" as const, scale: true, axisLabel: label },
  }[plot.axis];
  return {
    xAxis: {
      ...fit.xAxis,
      name: look.xLabel ?? "",
      nameGap: 28,
      ...name,
      axisLine: line,
      axisTick: tick,
      splitLine: { ...line, show: plot.axis === "value" },
      ...kind,
    },
    yAxis: sidesOf(plot).map((side, i) => ({
      ...fit.yAxis?.[i],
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

function pieSeries(
  table: ChartReady,
  slices: Slice[],
  bottom: number,
  theme: ChartTheme,
): SeriesOption {
  const [series] = table.series;
  return {
    id: "series-0",
    type: "pie",
    name: series?.name ?? "",
    top: table.look.title ? 32 : 0,
    bottom,
    radius: "68%",
    // the legend can leave only slices of zero: ECharts would draw them as equal parts
    stillShowZeroSum: false,
    label: {
      color: theme.muted,
      overflow: "truncate",
      formatter: (p: { name: string }) => sliceLabel(p.name),
    },
    labelLine: { lineStyle: { color: theme.line } },
    itemStyle: { borderColor: theme.background, borderWidth: 1 },
    data: slices.map(({ row, name, value }) => ({
      name,
      value,
      itemStyle: { color: seriesColor(theme.palette, row) },
    })),
  };
}
