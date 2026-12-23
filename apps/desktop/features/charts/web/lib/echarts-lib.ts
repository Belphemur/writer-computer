// The one file that imports `echarts` (ADR 2026-12-21, point 7): only the charts and components
// Writer draws, from the tree-shakable entry points (half of the full build). It is a lazy chunk,
// reached through `echarts-loader.ts` alone; a test holds both rules.
//
// Canvas, not SVG: a scatter or a bar chart at the bounds is hundreds of thousands of marks, which
// SVG would keep as DOM nodes (the numbers are in the ADR, "Amended 2026-12-23, phase 3b").
import { BarChart, LineChart, PieChart, ScatterChart } from "echarts/charts";
import type {
  BarSeriesOption,
  LineSeriesOption,
  PieSeriesOption,
  ScatterSeriesOption,
} from "echarts/charts";
import {
  DataZoomInsideComponent,
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
} from "echarts/components";
import type {
  DataZoomComponentOption,
  GridComponentOption,
  LegendComponentOption,
  TitleComponentOption,
  TooltipComponentOption,
} from "echarts/components";
import { init, use } from "echarts/core";
import type { ComposeOption, ECharts } from "echarts/core";
import { CanvasRenderer } from "echarts/renderers";

use([
  BarChart,
  LineChart,
  PieChart,
  ScatterChart,
  DataZoomInsideComponent,
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
  CanvasRenderer,
]);

export type SeriesOption =
  | BarSeriesOption
  | LineSeriesOption
  | PieSeriesOption
  | ScatterSeriesOption;

export type ChartOption = ComposeOption<
  | SeriesOption
  | DataZoomComponentOption
  | GridComponentOption
  | LegendComponentOption
  | TitleComponentOption
  | TooltipComponentOption
>;

export type ChartInstance = ECharts;

/** A chart drawn in `el`, at `devicePixelRatio` (fixed for its life: a new ratio is a new chart). */
export function createChart(el: HTMLElement, devicePixelRatio: number): ChartInstance {
  return init(el, null, { renderer: "canvas", devicePixelRatio });
}
