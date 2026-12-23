// The Charts feature (ADR 2026-12-21 "chart data in `.chart` files, rendered with ECharts, fed by a
// base view or a note's table", spec `SPECs/charts-spec.md`): the chart tab and charts embedded in
// notes. This file is loaded at startup, so it imports only `defineFeature`, the manifest and
// `import()` thunks; ECharts is a chunk of its own that loads with the first chart shown (tests pin
// both).
//
// Core keeps the `chart` page kind (`Location` is a closed union and session restore needs it at
// startup) and `isChartPath`. The file, its sources and what a chart draws are the Rust half
// (`../rust/`), asked through `ipc.ts`.
//
// Switched off: a chart's tab shows "Charts is turned off" with Turn on and Open as text, embeds
// are plain wiki links, and the `writer chart:*` commands say so.
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";

export default defineFeature({
  id: manifest.id,
  contributes: {
    editorExtensions: [
      {
        id: "charts.embeds",
        load: () => import("./embed-decorations").then((m) => m.chartEmbedDecorations()),
      },
    ],
    slots: [
      {
        id: "charts.chart-tab",
        slot: "page-view:chart",
        load: () => import("./components/chart-view").then((m) => m.ChartView),
      },
    ],
  },
});
