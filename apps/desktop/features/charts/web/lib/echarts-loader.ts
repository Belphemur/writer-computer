// The lazy door to ECharts: the chunk loads when the first chart is shown, never with a note that
// has none.
import { lazyLibrary } from "@/lib/lazy-library";

export const echartsLibrary = lazyLibrary("echarts", () => import("./echarts-lib"));
