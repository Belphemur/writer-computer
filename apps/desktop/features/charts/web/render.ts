// The window's answer to `writer chart:preview` and `chart:export` (the socket commands in
// `rust/ipc.rs`, topic `charts:render`): the chart as its tab draws it now, from the same table,
// option and theme, off-screen and at one size, as an SVG or a PNG (`lib/image-request.ts`). A chart
// with nothing to draw is an error the CLI prints, never an empty image. Lazy: this and ECharts load
// on the first request.
import { currentDateFormat } from "@/hooks/use-date-format";
import { readImageRequest, type ImageAnswer } from "@/lib/image-request";
import { formatWallDate } from "@/lib/stored-date";
import { chartTable, type ChartReady } from "./ipc";
import { chartOption, isEmptyChart, type Size } from "./lib/chart-option";
import { echartsLibrary } from "./lib/echarts-loader";
import { readChartTheme } from "./lib/theme";
import { reportDrawFailure } from "./lib/use-chart";

/** Every image, in CSS pixels: a PNG has `scale` times as many. */
export const IMAGE_SIZE: Size = { width: 960, height: 540 };

async function drawnTable(path: string): Promise<ChartReady> {
  const table = await chartTable(path);
  if (table.state === "problems") {
    throw new Error(table.problems.map((p) => `${p.key}: ${p.message}`).join("\n"));
  }
  if (isEmptyChart(table)) throw new Error("the chart has no data to draw");
  return table;
}

export async function handleRender(payload: unknown): Promise<ImageAnswer> {
  const { path, format, scale } = readImageRequest(payload, "chart");
  const table = await drawnTable(path);
  const { lib, error } = await echartsLibrary.loadOrError();
  if (!lib) throw new Error(error);
  const dates = currentDateFormat();
  const theme = readChartTheme(document.body);
  const option = chartOption(table, {
    // the font goes into an attribute of the SVG as it is
    theme: { ...theme, font: theme.font.replace(/"/g, "'") },
    size: IMAGE_SIZE,
    interactive: false,
    opaque: true,
    formatDate: (iso) => formatWallDate(iso, dates),
  });
  try {
    return { format, data: lib.chartImage(option, IMAGE_SIZE, format, scale) };
  } catch (e) {
    reportDrawFailure(e);
    throw new Error("the chart could not be drawn");
  }
}
