// The Charts feature as a built-in: registers and unregisters cleanly, the manifest matches the
// code and the shared schema, `.chart` routes to the chart page kind on and off, and ECharts stays
// out of the startup graph and of every file but one.
// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string) =>
    cmd === "features_status"
      ? { safeMode: false, crashDisabled: [], failures: [], started: ["charts"] }
      : undefined,
  ),
  convertFileSrc: (p: string) => p,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

import "@/lib/features/builtin";
import {
  DESKTOP,
  boundaryOf,
  importsOf,
  resolveSpec,
  sourceFiles,
  staticGraph,
} from "@tests/helpers/import-graph";
import {
  deserializeLocation,
  locationForPath,
  opensAsDocument,
  pageKind,
  serializeLocation,
} from "@/components/editor-area/page-kinds";
import { pageKindView } from "@/components/editor-area/page-kinds/views";
import { FileIcon } from "@/components/sidebar/file-tree-icons";
import { isFeatureActive } from "@/lib/features/active";
import { editorExtensionContributions } from "@/lib/features/editor-extensions";
import { ipcRequestHandlers } from "@/lib/features/ipc-requests";
import { menuContributions } from "@/lib/features/menus";
import { featurePaletteCommands } from "@/lib/features/palette";
import { slotContributions } from "@/lib/features/slots";
import { useFeatureHealth } from "@/stores/feature-health-store";
import { useSettingsStore } from "@/stores/settings-store";
import schema from "@shared/settings.schema.json";
import manifest from "../feature.json";
import charts from "../web";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const mine = (xs: readonly { owner: string }[]) =>
  xs.filter((x) => x.owner === "builtin:charts").length;
const counts = () =>
  [
    slotContributions,
    editorExtensionContributions,
    ipcRequestHandlers,
    featurePaletteCommands,
    menuContributions,
  ].map((registry) => mine(registry.list()));
const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(async () => {
  useSettingsStore.setState({ settings: {} });
  await settle();
  useFeatureHealth.setState({ sessionOff: {}, safeMode: false });
});
afterEach(() => useSettingsStore.setState({ settings: {} }));

describe("registration", () => {
  it("the kill switch removes the tab, the embeds, the image and New chart, and turning it on restores them", async () => {
    await vi.waitFor(() => expect(counts()).toEqual([1, 1, 1, 1, 1]));
    useSettingsStore.setState({ settings: { "features.charts.enabled": false } });
    await vi.waitFor(() => expect(counts()).toEqual([0, 0, 0, 0, 0]));
    useSettingsStore.setState({ settings: {} });
    await vi.waitFor(() => expect(counts()).toEqual([1, 1, 1, 1, 1]));
  });

  it("the manifest lists the ids the definition registers", () => {
    const c = charts.contributes!;
    expect(charts.id).toBe(manifest.id);
    expect(manifest.contributes.slots).toEqual(c.slots!.map((x) => x.id));
    expect(manifest.contributes.editorExtensions).toEqual(c.editorExtensions!.map((x) => x.id));
    expect(manifest.contributes.ipcRequests).toEqual(c.ipcRequests!.map((x) => x.id));
    expect(c.ipcRequests![0]!.topic).toBe("charts:render");
    const words = ({
      id,
      label,
      description,
    }: {
      id: string;
      label: string;
      description?: string;
    }) => ({
      id,
      label,
      description,
    });
    expect(manifest.contributes.commands.map(words)).toEqual(c.commands!.map(words));
    expect(manifest.contributes.menus).toEqual({
      "sidebar-create": c.menus!["sidebar-create"]!.map((x) => x.id),
    });
    expect(schema.settings.find((e) => e.key === "features.charts.enabled")).toMatchObject({
      type: "boolean",
      default: true,
    });
  });
});

describe("page kind", () => {
  it("claims .chart, case-blind, never as text, with the chart glyph", () => {
    expect(locationForPath("/v/Sales.CHART")).toEqual({ kind: "chart", path: "/v/Sales.CHART" });
    expect(opensAsDocument("/v/Sales.chart")).toBe(false);
    expect(locationForPath("/v/Sales.chart.md").kind).toBe("file");
    const icon = (name: string) => renderToStaticMarkup(<FileIcon name={name} />);
    expect(icon("Sales.chart")).not.toBe(icon("Sales.txt"));
  });

  it("round-trips a session, follows renames and closes on delete", () => {
    const l = { kind: "chart" as const, path: "/v/Sales.chart" };
    expect(deserializeLocation(serializeLocation(l))).toEqual(l);
    expect(deserializeLocation({ kind: "chart", path: 3 })).toBeNull();
    const k = pageKind(l);
    expect(k.title(l)).toBe("Sales");
    expect(k.rewritePath(l, "/v/Sales.chart", "/v/B.chart")).toEqual({
      kind: "chart",
      path: "/v/B.chart",
    });
    expect(k.removePath(l, "/v/Sales.chart")).toBeNull();
  });

  it("off: the tab stays and says so, with Turn on and Open as text", async () => {
    useSettingsStore.setState({ settings: { "features.charts.enabled": false } });
    expect(isFeatureActive("charts")).toBe(false);
    const location = locationForPath("/v/Sales.chart");
    expect(location.kind).toBe("chart");
    const { Component } = pageKindView(location);
    const el = document.createElement("div");
    const root = createRoot(el);
    await act(async () =>
      root.render(<Component location={location as never} isActive tabId="t" />),
    );
    expect(el.querySelector("[data-feature-off=charts]")?.textContent).toContain(
      "Charts is turned off",
    );
    expect([...el.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "Turn on",
      "Open as text",
    ]);
    await act(async () => root.unmount());
  });
});

describe("the library", () => {
  const LIB = /^(echarts|zrender)(\/|$)/;
  const rel = (f: string) => f.replace(/.*\/apps\/desktop\//, "");
  const staticSpecs = (entry: string) =>
    [...staticGraph(resolve(DESKTOP, entry))].flatMap((f) =>
      importsOf(f)
        .filter((i) => !i.dynamic && !i.typeOnly)
        .map((i) => i.spec),
    );

  it("the feature's index is light: none of its own modules", () => {
    const own = [...staticGraph(resolve(DESKTOP, "features/charts/web/index.ts"))]
      .map(rel)
      .filter((f) => f.startsWith("features/charts/"));
    expect(own).toEqual(["features/charts/web/index.ts"]);
  });

  for (const entry of [
    "src/main.tsx",
    "src/components/editor-area/page-kinds/views.tsx",
    "features/charts/web/index.ts",
    // loaded with every note, and with every chart tab before its data: still no ECharts
    "features/charts/web/embed-decorations.ts",
    "features/charts/web/components/chart-view.tsx",
    "features/charts/web/render.ts",
  ]) {
    it(`${entry} reaches no ECharts`, () => {
      expect(staticSpecs(entry).filter((s) => LIB.test(s))).toEqual([]);
    });
  }

  it("only echarts-lib.ts imports the package, and only the loader imports echarts-lib.ts, lazily", () => {
    const files = ["src", "features"]
      .flatMap((r) => sourceFiles(resolve(DESKTOP, r)))
      .filter((f) => !rel(f).startsWith("features/charts/tests/"))
      .map((f) => ({ name: rel(f), imports: importsOf(f) }));
    const importers = (test: (spec: string) => boolean, kinds: "all" | "values" = "all") =>
      files
        .filter((f) => f.imports.some((i) => test(i.spec) && (kinds === "all" || !i.typeOnly)))
        .map((f) => f.name);
    expect(importers((s) => LIB.test(s))).toEqual(["features/charts/web/lib/echarts-lib.ts"]);
    const lib = (s: string) => /(^|\/)echarts-lib$/.test(s);
    expect(importers(lib, "values")).toEqual(["features/charts/web/lib/echarts-loader.ts"]);
    expect(
      importsOf(resolve(DESKTOP, "features/charts/web/lib/echarts-loader.ts")).filter((i) =>
        lib(i.spec),
      ),
    ).toEqual([{ spec: "./echarts-lib", dynamic: true, typeOnly: false }]);
  }, 20_000);

  it("nothing outside the feature imports it", () => {
    const offenders = sourceFiles(resolve(DESKTOP, "src")).filter((f) =>
      importsOf(f).some((i) => {
        const target = resolveSpec(f, i.spec);
        return target !== null && boundaryOf(target) === "features/charts";
      }),
    );
    expect(offenders.map(rel)).toEqual([]);
  }, 20_000);

  it("is pinned exactly in the workspace catalog", () => {
    const text = readFileSync(resolve(DESKTOP, "../../pnpm-workspace.yaml"), "utf8");
    expect(text).toMatch(/["']?echarts["']?: 6\.1\.0\s*$/m);
  });
});
