// The Charts feature (ADR 2026-12-21 "chart data in `.chart` files, rendered with ECharts, fed by a
// base view or a note's table", spec `SPECs/charts-spec.md`): the chart tab, charts embedded in
// notes, "New chart" and the image an agent looks at. This file is loaded at startup, so it imports
// only `defineFeature`, the manifest, tiny core modules and `import()` thunks; ECharts is a chunk of its own that loads with the first chart shown (tests pin
// both).
//
// Core keeps the `chart` page kind (`Location` is a closed union and session restore needs it at
// startup) and `isChartPath`. The file, its sources and what a chart draws are the Rust half
// (`../rust/`), asked through `ipc.ts`.
//
// Switched off: a chart's tab shows "Charts is turned off" with Turn on and Open as text, embeds
// are plain wiki links, "New chart" is gone, and the `writer chart:*` commands say so.
import { defineFeature } from "@/lib/features/registry";
import type { CommandContribution } from "@/lib/features/types";
import { createNewFile, newFileFolder } from "@/lib/new-file";
import manifest from "../feature.json";

const createChart = async (folder: string) =>
  createNewFile(folder, "chart", (await import("./ipc")).chartNew);

const commands: CommandContribution[] = [
  {
    id: "charts.new-chart",
    label: "New chart",
    description: "Create a chart next to the open note",
    when: (ctx) => ctx.hasWorkspace && !ctx.isCompactFileMode,
    run: async () => {
      const folder = newFileFolder();
      if (folder) await createChart(folder);
    },
  },
];

export default defineFeature({
  id: manifest.id,
  contributes: {
    commands,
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
    menus: {
      "sidebar-create": [
        {
          id: "charts.new-chart",
          items: (folder) => [
            {
              kind: "item",
              id: "charts-new-chart",
              text: "New Chart",
              action: () => void createChart(folder),
            },
          ],
        },
      ],
    },
    ipcRequests: [
      {
        id: "charts.render",
        topic: "charts:render",
        handle: (payload) => import("./render").then((m) => m.handleRender(payload)),
      },
    ],
  },
});
