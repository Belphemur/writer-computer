// The image of `writer chart:preview` and `chart:export`: the real ECharts draws it, as the SVG text
// and on jsdom's canvas, from the option of the view. And "New chart", which shares its fake of Rust.
// @vitest-environment jsdom
import { beforeAll, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const env = vi.hoisted(() => ({
  answer: null as unknown,
  calls: [] as [string, unknown][],
  opened: [] as string[],
  notices: [] as string[],
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: unknown) => {
    env.calls.push([cmd, args]);
    if (typeof env.answer === "string" && env.answer.startsWith("!")) throw env.answer.slice(1);
    return env.answer;
  }),
  convertFileSrc: (p: string) => p,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@/lib/link-activation", () => ({
  openPath: vi.fn(async (path: string) => void env.opened.push(path)),
}));
vi.mock("@/components/editor-area/editor-notice-store", () => ({
  showEditorNotice: (message: string) => void env.notices.push(message),
}));

import { useEditorStore } from "@/stores/editor-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import charts from "../web";
import type { ChartType } from "../web/ipc";
import { echartsLibrary } from "../web/lib/echarts-loader";
import { createChart } from "../web/lib/new-chart";
import { handleRender, IMAGE_SIZE } from "../web/render";
import { series, table } from "./helpers/tables";

const render = (format: string, scale?: number) =>
  handleRender({ path: "/v/Sales.chart", format, scale });
const parse = (svg: string) => new DOMParser().parseFromString(svg, "image/svg+xml");
const texts = (svg: string) => [...parse(svg).querySelectorAll("text")].map((t) => t.textContent);

// the chunk's first load is the slow part, more so on a busy machine
beforeAll(() => echartsLibrary.load(), 30_000);
beforeEach(() => {
  env.calls.length = env.opened.length = env.notices.length = 0;
  env.answer = table({ type: "bar", title: "Sales" }, "text", [series("a")], [["Jan", 1]]);
  useSettingsStore.setState({ settings: {} });
});

describe("the image", () => {
  it("an SVG is a whole document at the one size, on an opaque background", async () => {
    const { format, data } = await render("svg");
    expect(format).toBe("svg");
    expect(env.calls).toEqual([["plugin:charts|chart_table", { path: "/v/Sales.chart" }]]);
    const root = parse(data).documentElement;
    expect(root.tagName).toBe("svg");
    expect([root.getAttribute("width"), root.getAttribute("height")]).toEqual([
      String(IMAGE_SIZE.width),
      String(IMAGE_SIZE.height),
    ]);
    expect(root.querySelector("rect")!.getAttribute("fill")).toMatch(/^(#|rgb\()/);
    expect(texts(data)).toEqual(expect.arrayContaining(["Sales", "Jan", "a"]));
  });

  for (const type of ["bar", "line", "area", "pie", "scatter"] as ChartType[]) {
    it(`${type}: an SVG that parses, whatever the data and the font hold`, async () => {
      const odd = `<b a="1">&\u0001\ud800 \ud83d\ude00`;
      document.body.style.fontFamily = '"Some Font", serif';
      const x = type === "scatter" ? "number" : "text";
      env.answer = table(
        { type, title: odd },
        x,
        [series(odd, type)],
        [
          [type === "scatter" ? 1 : odd, 1],
          [type === "scatter" ? 2 : odd, 2],
        ],
      );
      const { data } = await render("svg");
      const doc = parse(data);
      expect(doc.querySelector("parsererror")).toBeNull();
      expect(doc.querySelector("b")).toBeNull();
      expect(texts(data)).toContain(`<b a="1">& \ud83d\ude00`);
      document.body.style.fontFamily = "";
    });
  }

  it("a PNG has `scale` pixels per pixel", async () => {
    const size = async (scale?: number) => {
      const { format, data } = await render("png", scale);
      expect(format).toBe("png");
      const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
      expect(String.fromCharCode(...bytes.subarray(1, 4))).toBe("PNG");
      const header = new DataView(bytes.buffer);
      return [header.getUint32(16), header.getUint32(20)];
    };
    expect(await size()).toEqual([960, 540]);
    expect(await size(2)).toEqual([1920, 1080]);
    expect(await size(0.5)).toEqual([480, 270]);
  });

  it("dates read as in the app", async () => {
    useSettingsStore.setState({ settings: { "appearance.date-format": "iso" } });
    env.answer = table({ type: "bar" }, "date", [series("a")], [["2023-01-31", 1]]);
    expect(texts((await render("svg")).data)).toContain("2023-01-31");
  });

  it("a chart with nothing to draw, a bad one and a failed read are errors", async () => {
    env.answer = table({ type: "bar" }, "text", [series("a")], []);
    await expect(render("png")).rejects.toThrow("no data");
    env.answer = {
      state: "problems",
      problems: [
        { key: "x", message: "missing" },
        { key: "y", message: "missing" },
      ],
    };
    await expect(render("svg")).rejects.toThrow("x: missing\ny: missing");
    env.answer = "!the vault index is still being built";
    await expect(render("svg")).rejects.toBe("the vault index is still being built");
  });

  it("a request without a path or a known format is refused before anything is read", async () => {
    await expect(handleRender({ format: "svg" })).rejects.toThrow("no chart path");
    await expect(render("gif")).rejects.toThrow("format");
    expect(env.calls).toEqual([]);
  });
});

describe("New chart", () => {
  const refreshed: string[] = [];
  beforeEach(() => {
    refreshed.length = 0;
    useWorkspaceStore.setState({
      root: "/v",
      refreshDirectory: async (dir: string) => void refreshed.push(dir),
    } as never);
  });

  it("asks Rust for a chart in the folder, lists it and opens it", async () => {
    env.answer = "Notes/Chart 2.chart";
    await createChart("/v/Notes");
    expect(env.calls).toEqual([["plugin:charts|chart_new", { folder: "Notes/" }]]);
    expect(refreshed).toEqual(["/v/Notes"]);
    expect(env.opened).toEqual(["/v/Notes/Chart 2.chart"]);
  });

  it("the palette's goes next to the open note, else in the vault itself", async () => {
    const run = charts.contributes!.commands![0]!.run as () => Promise<void>;
    env.answer = "Chart.chart";
    useEditorStore.setState({ activeFilePath: "/v/Notes/Budget.md" });
    await run();
    useEditorStore.setState({ activeFilePath: null });
    await run();
    expect(env.calls.map(([, args]) => args)).toEqual([{ folder: "Notes/" }, { folder: "" }]);
  });

  it("a failure is told and opens nothing", async () => {
    env.answer = "!IO error: no";
    await createChart("/v");
    await createChart("/elsewhere");
    expect(env.notices).toEqual(Array(2).fill("The chart could not be created"));
    expect(env.opened).toEqual([]);
    expect(env.calls).toHaveLength(1);
  });
});
