// The one file that imports `echarts` (ADR 2026-12-21, point 7): only the charts and components
// Writer draws, from the tree-shakable entry points (half of the full build). It is a lazy chunk,
// reached through `echarts-loader.ts` alone; a test holds both rules.
//
// Canvas, not SVG: a scatter or a bar chart at the bounds is hundreds of thousands of marks, which
// SVG would keep as DOM nodes (the numbers are in the ADR, "Amended 2026-12-23, phase 3b"). The SVG
// renderer is here for the SVG image alone, which it writes as text, without a DOM.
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
import { format as texts, init, use } from "echarts/core";
import type { ComposeOption, ECharts } from "echarts/core";
import { CanvasRenderer, SVGRenderer } from "echarts/renderers";
import type { ImageFormat } from "@/lib/image-request";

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
  SVGRenderer,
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

/** How large `content` is drawn in the CSS font `font`, as the charts measure it. */
export function textSize(content: string, font: string): { width: number; height: number } {
  return texts.getTextRect(content, font);
}

/** What XML cannot hold, escaped or not (a cell of a note may have one), after a whole surrogate
 *  pair, which stays. No lookbehind: a webview that does not know it would refuse the whole chunk. */
const NOT_XML =
  // eslint-disable-next-line no-control-regex
  /[\ud800-\udbff][\udc00-\udfff]|[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffe\uffff\ud800-\udfff]/g;
const keepPairs = (match: string) => (match.length === 2 ? match : "");

/** `option` drawn off-screen at `size`, as an image: the markup of an SVG, or a PNG in base64 with
 *  `scale` pixels per CSS pixel. */
export function chartImage(
  option: ChartOption,
  size: { width: number; height: number },
  format: ImageFormat,
  scale: number,
): string {
  const chart =
    format === "svg"
      ? init(null, null, { renderer: "svg", ssr: true, ...size })
      : init(document.createElement("div"), null, {
          renderer: "canvas",
          devicePixelRatio: scale,
          ...size,
        });
  try {
    chart.setOption(option);
    if (format === "svg") return chart.renderToSVGString().replace(NOT_XML, keepPairs);
    const url = chart.getDataURL({ type: "png" });
    return url.slice(url.indexOf(",") + 1);
  } finally {
    chart.dispose();
  }
}
