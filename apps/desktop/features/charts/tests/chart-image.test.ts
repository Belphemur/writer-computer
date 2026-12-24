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
import { handleRender, IMAGE_SIZE } from "../web/render";
import { series, table } from "./helpers/tables";

const render = (format: string, scale?: number) =>
  handleRender({ path: "/v/Sales.chart", format, scale });
const parse = (svg: string) => new DOMParser().parseFromString(svg, "image/svg+xml");
const texts = (svg: string) => [...parse(svg).querySelectorAll("text")].map((t) => t.textContent);

// the slow parts, more so on a busy machine: the chunk's first load and the canvas' first font
beforeAll(async () => {
  (await echartsLibrary.load()).textSize("0", "12px serif");
}, 30_000);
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

  it("a font name with markup in it is that font in an SVG that parses, and in a PNG", async () => {
    document.body.style.fontFamily = '"A & <B>", serif';
    const option = vi.spyOn(await echartsLibrary.load(), "chartImage");
    const svg = (await render("svg")).data;
    expect(parse(svg).querySelector("parsererror")).toBeNull();
    expect(parse(svg).querySelector("text")!.getAttribute("style")).toContain("'A & <B>', serif");
    await render("png");
    const drawn = option.mock.calls.at(-1)![0] as { textStyle: { fontFamily: string } };
    expect(drawn.textStyle.fontFamily).toBe('"A & <B>", serif');
    option.mockRestore();
    document.body.style.fontFamily = "";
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

/** The boxes of the legend: ECharts draws a clear one over each entry. */
function legendBoxes(svg: string) {
  return [...parse(svg).querySelectorAll("path[ecmeta_ssr_type=legend][fill=none]")].map((p) => {
    const at = /translate\(([-\d.]+)[ ,]([-\d.]+)\)/.exec(p.getAttribute("transform") ?? "")!;
    const n = p
      .getAttribute("d")!
      .match(/-?[\d.]+/g)!
      .map(Number);
    const [x, y] = [Number(at[1]) + n[0]!, Number(at[2]) + n[1]!];
    return { x, y, right: x + n[2]!, bottom: y + n[3]! };
  });
}

describe("the legend of an image", () => {
  const many = (n: number, name: (i: number) => string) =>
    Array.from({ length: n }, (_, i) => name(i));
  const short = (i: number) => `Region ${i}`;
  const long = (i: number) => `${i} ${"a name of many words ".repeat(5)}`;
  const chartOf = (type: ChartType, names: string[], legend = true) =>
    type === "pie"
      ? table(
          { type, title: "T", legend },
          "text",
          [series("v", type)],
          names.map((n) => [n, 1]),
        )
      : table(
          { type, title: "T", legend },
          "text",
          names.map((n) => series(n, type)),
          [
            ["Jan", ...names.map(() => 1)],
            ["Feb", ...names.map(() => 2)],
          ],
        );

  /** Every name has its entry, whose text begins with `start`: inside the image, over no other, and
   *  under the plot. */
  async function expectWholeLegend(
    type: ChartType,
    names: string[],
    start: (i: number) => string,
  ): Promise<void> {
    env.answer = chartOf(type, names);
    const { data } = await render("svg");
    expect(texts(data).filter((t) => /^\d+\/\d+$/.test(t ?? ""))).toEqual([]);
    const boxes = legendBoxes(data);
    expect(boxes).toHaveLength(names.length);
    for (const [i, b] of boxes.entries()) {
      expect(b.x).toBeGreaterThanOrEqual(12);
      expect(b.right).toBeLessThanOrEqual(IMAGE_SIZE.width - 12);
      expect(b.bottom).toBeLessThanOrEqual(IMAGE_SIZE.height - 8);
      const next = boxes[i + 1];
      if (next) expect(next.x >= b.right || next.y >= b.bottom).toBe(true);
    }
    for (let i = 0; i < names.length; i++)
      expect(texts(data).some((t) => t?.startsWith(start(i)))).toBe(true);
    if (type === "bar") {
      // the names of the x axis are the lowest thing of the plot
      const axis = [...parse(data).querySelectorAll("text")].find((t) => t.textContent === "Jan")!;
      const y = Number(/[ ,]([-\d.]+)\)/.exec(axis.getAttribute("transform")!)![1]);
      expect(y + 12).toBeLessThanOrEqual(Math.min(...boxes.map((b) => b.y)));
    }
  }

  for (const type of ["bar", "pie"] as ChartType[])
    for (const n of [1, 10, 20, 50])
      for (const [length, name] of Object.entries({ short, long }))
        it(`${type}: ${n} ${length} names are all there, inside the image and apart`, () =>
          expectWholeLegend(
            type,
            many(n, name),
            length === "short" ? short : (i) => `${i} a name`,
          ));

  // what a machine measures depends on its fonts: one with no CJK glyph gives a line (the width of
  // `国`, by the renderer's rule) lower than the icon, and a wide font fewer names to a row
  for (const [font, factor] of [
    ["low", { line: 0.6, text: 1 }],
    ["wide", { line: 1, text: 1.5 }],
  ] as const)
    for (const type of ["bar", "pie"] as ChartType[])
      for (const name of [short, long])
        it(`${type}: 50 names like "${name(1).slice(0, 8)}" in a ${font} font are too`, async () => {
          const context = Object.getPrototypeOf(document.createElement("canvas").getContext("2d"));
          const real = context.measureText as (text: string) => TextMetrics;
          const measure = vi.spyOn(context, "measureText").mockImplementation(function (
            this: unknown,
            text: unknown,
          ) {
            const { width } = real.call(this, text as string);
            return { width: width * (text === "国" ? factor.line : factor.text) };
          });
          // a name of its own: the renderer keeps what it measured of a font
          document.body.style.fontFamily = `"${font} ${type} ${name.name}"`;
          try {
            await expectWholeLegend(type, many(50, name), name === short ? short : (i) => `${i} a`);
            expect(measure).toHaveBeenCalled();
          } finally {
            measure.mockRestore();
            document.body.style.fontFamily = "";
          }
        });

  it("a pie with more slices than there is room for says how many are left out", async () => {
    env.answer = chartOf("pie", many(400, short));
    const { data } = await render("svg");
    const listed = legendBoxes(data).length;
    expect(listed).toBeGreaterThan(50);
    expect(texts(data)).toContain(`and ${400 - listed} more`);
  });

  it("switched off, it takes no room", async () => {
    env.answer = chartOf("bar", many(20, short), false);
    expect(legendBoxes((await render("svg")).data)).toEqual([]);
  });
});

describe("New chart", () => {
  beforeEach(() => useWorkspaceStore.setState({ root: "/v" } as never));

  /** "New Chart" in the sidebar's menu of `folder`. */
  const inFolder = async (folder: string) => {
    const [item] = charts.contributes!.menus!["sidebar-create"]![0]!.items(folder);
    (item as { action: () => void }).action();
    await vi.waitFor(() => expect(env.opened).toHaveLength(1));
  };

  it("asks Rust for a chart in the folder and opens it", async () => {
    env.answer = "Notes/Chart 2.chart";
    await inFolder("/v/Notes");
    expect(env.calls).toEqual([["plugin:charts|chart_new", { folder: "Notes/" }]]);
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
});
