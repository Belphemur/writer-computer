import { getFileStem, isChartPath } from "@/lib/paths";
import { definePageKind } from "./types";

/**
 * A chart (`.chart`, YAML that names its data) drawn from that data. The path is not a text
 * document (`loadsDocument: false`): only Rust reads the file, and the view asks for the table to
 * draw. The view is the `charts` feature's (`page-view:chart`); while the feature is off the kind
 * keeps claiming its files (`claimsWhenOff`) and the tab shows the "turned off" page with Open as
 * text.
 */
export type ChartLocation = { kind: "chart"; path: string };

export const chartKind = definePageKind<"chart", ChartLocation>({
  kind: "chart",
  title: (l) => getFileStem(l.path),
  description: "Chart",
  keepAlive: true,
  supportsFileContextMenu: true,
  loadsDocument: false,
  feature: "charts",
  claimsWhenOff: true,
  forPath: (path) => (isChartPath(path) ? { kind: "chart", path } : null),
  fromPayload: (data) =>
    typeof data.path === "string" ? { kind: "chart", path: data.path } : null,
  paths: (l) => [l.path],
  primaryPath: (l) => l.path,
  rewritePath: (l, from, to) => (l.path === from ? { ...l, path: to } : l),
  removePath: (l, path) => (l.path === path ? null : l),
  serialize: (l) => ({ path: l.path }),
});
