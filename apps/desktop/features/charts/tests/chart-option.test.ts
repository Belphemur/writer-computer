// The translation from a chart's table to an ECharts option, and that ECharts itself (its SVG
// server mode, no DOM) reads it as meant: repeated names stay two places, dates keep their wall
// clock, and data merged over a zoomed chart leaves the zoom and the hidden series alone.
import { init, use } from "echarts/core";
import { SVGRenderer } from "echarts/renderers";
import { describe, expect, it } from "vite-plus/test";
import "../web/lib/echarts-lib"; // registers the charts Writer draws
import type { ChartReady } from "../web/ipc";
import {
  chartOption,
  formWarnings,
  isEmptyChart,
  plotOf,
  structureKey,
  wallClock,
  type OptionContext,
} from "../web/lib/chart-option";
import { seriesPalette } from "../web/lib/theme";
import { series, table, THEME } from "./helpers/tables";

use([SVGRenderer]);

const context: OptionContext = { theme: THEME, interactive: true, formatDate: (iso) => `<${iso}>` };
/** The option as plain data, for the parts a test reads. */
// eslint-disable-next-line typescript/no-explicit-any
const option = (t: ChartReady, c: Partial<OptionContext> = {}): any =>
  chartOption(t, { ...context, ...c });
const draw = (t: ChartReady) => {
  const chart = init(null, null, { renderer: "svg", ssr: true, width: 640, height: 400 });
  chart.setOption(chartOption(t, context));
  return chart;
};
const texts = (svg: string) => [...svg.matchAll(/<text[^>]*>([^<]*)<\/text>/g)].map((m) => m[1]);

describe("series", () => {
  it("each type of series, on the axis it names", () => {
    const o = option(
      table(
        { type: "bar" },
        "text",
        [series("a"), series("b", "line", "right"), series("c", "area")],
        [["Jan", 1, 2, 3]],
      ),
    );
    expect(
      o.series.map((s: { type: string; name: string; yAxisIndex: number }) => [
        s.type,
        s.name,
        s.yAxisIndex,
      ]),
    ).toEqual([
      ["bar", "a", 0],
      ["line", "b", 1],
      ["line", "c", 0],
    ]);
    expect(o.series[1].areaStyle).toBeUndefined();
    expect(o.series[2].areaStyle).toBeDefined();
    expect(o.yAxis.map((y: { position: string }) => y.position)).toEqual(["left", "right"]);
  });

  it("a chart on the right axis only has one axis, there", () => {
    const o = option(
      table({ type: "line", yLabel: "EUR" }, "text", [series("a", "line", "right")], [["x", 1]]),
    );
    expect(o.yAxis).toHaveLength(1);
    expect(o.yAxis[0]).toMatchObject({ position: "right", name: "EUR" });
    expect(o.series[0].yAxisIndex).toBe(0);
  });

  it("stack piles bars with bars and areas with areas, on their own axis; never lines", () => {
    const drawn = [
      series("a"),
      series("b"),
      series("c", "bar", "right"),
      series("d", "area"),
      series("e", "line"),
    ];
    const stacks = (stack: boolean) =>
      option(table({ type: "bar", stack }, "text", drawn, [["x", 1, 2, 3, 4, 5]])).series.map(
        (s: { stack: string }) => s.stack,
      );
    expect(stacks(true)).toEqual(["bar-left", "bar-left", "bar-right", "area-left", ""]);
    expect(stacks(false)).toEqual(["", "", "", "", ""]);
  });

  it("a group's series keep their names and the palette's colours in order", () => {
    const o = option(
      table({ type: "bar" }, "text", [series("north"), series("(none)")], [["x", 1, 2]]),
    );
    expect(o.series.map((s: { name: string }) => s.name)).toEqual(["north", "(none)"]);
    expect(o.color).toEqual(THEME.palette);
  });

  it("a point alone between gaps keeps its marker when the others lose theirs", () => {
    const rows = Array.from({ length: 100 }, (_, i): [string, number | null] => [
      `p${i}`,
      i === 49 || i === 51 ? null : i,
    ]);
    const { symbol, data } = option(table({ type: "line" }, "text", [series("a", "line")], rows))
      .series[0];
    expect(symbol).toBe("none");
    expect(data[50]).toEqual({ value: 50, symbol: "circle" });
    expect(data[48]).toBe(48);
  });
});

describe("the x axis", () => {
  it("a repeated (x, group) pair is two categories, by place, never merged by name", () => {
    const t = table(
      { type: "bar", stack: true },
      "text",
      [series("n"), series("s")],
      [
        ["Jan", 1, 10],
        ["Jan", 2, 20],
        ["Feb", 3, 30],
      ],
    );
    const chart = draw(t);
    expect(texts(chart.renderToSVGString()).filter((x) => x === "Jan")).toHaveLength(2);
    // eslint-disable-next-line typescript/no-explicit-any
    const model = (chart as any).getModel();
    const top = model.getSeriesByIndex(1).getData();
    const stacked = top.getCalculationInfo("stackResultDimension");
    expect([0, 1, 2].map((i) => top.get(stacked, i))).toEqual([11, 22, 33]);
    expect(model.getComponent("xAxis").axis.scale.count()).toBe(3);
    chart.dispose();
  });

  it("dates make a time axis in time order, on the wall clock as written", () => {
    const t = table(
      { type: "line" },
      "date",
      [series("a", "line")],
      [
        ["2026-02-01", 2],
        ["2026-01-31T10:00:00", 1],
      ],
    );
    expect(wallClock("2026-01-31T10:00:00")).toBe(Date.UTC(2026, 0, 31, 10));
    const o = option(t);
    expect(o.useUTC).toBe(true);
    expect(o.xAxis.type).toBe("time");
    expect(o.series[0].data).toEqual([
      [Date.UTC(2026, 0, 31, 10), 1],
      [Date.UTC(2026, 1, 1), 2],
    ]);
    const chart = draw(t);
    expect(chart.convertToPixel({ xAxisIndex: 0 }, Date.UTC(2026, 1, 1)) as number).toBeGreaterThan(
      0,
    );
    chart.dispose();
  });

  it("dates that repeat are categories for bars, lines and areas, and stay times for points", () => {
    const rows: [string, number][] = [
      ["2026-01-01", 1],
      ["2026-01-01", 2],
    ];
    const bars = table({ type: "bar" }, "date", [series("a")], rows);
    expect(plotOf(bars).axis).toBe("category");
    expect(option(bars).xAxis.data).toEqual(["<2026-01-01>", "<2026-01-01>"]);
    expect(plotOf(table({ type: "scatter" }, "date", [series("a", "scatter")], rows)).axis).toBe(
      "time",
    );
  });

  it("a scatter's numbers are a value axis; elsewhere a number is a name", () => {
    const rows: [number, number][] = [
      [2026, 1],
      [2027, 2],
    ];
    const points = option(table({ type: "scatter" }, "number", [series("a", "scatter")], rows));
    expect(points.xAxis.type).toBe("value");
    expect(points.series[0].data).toEqual(rows);
    expect(points.dataZoom.map((z: { id: string }) => z.id)).toEqual(["zoom-x", "zoom-y"]);
    expect(option(table({ type: "bar" }, "number", [series("a")], rows)).xAxis.data).toEqual([
      "2026",
      "2027",
    ]);
  });
});

describe("a pie", () => {
  const t = table(
    { type: "pie" },
    "text",
    [series("v", "pie"), series("w", "pie")],
    [
      ["Food", 3, 100],
      ["Food", 2, 100],
      ["Debt", -1, 100],
      ["Gap", null, 100],
    ],
  );

  it("draws its first series, a slice per row, two of one name told apart", () => {
    const [pie, ...more] = option(t).series;
    expect(more).toEqual([]);
    expect(pie.data.map((d: { name: string; value: number }) => [d.name, d.value])).toEqual([
      ["Food", 3],
      ["Food", 2],
    ]);
    expect(pie.data[0].itemStyle.color).not.toBe(pie.data[1].itemStyle.color);
    expect(option(t).xAxis).toBeUndefined();
  });

  it("says what it leaves out, and is empty when its first series is", () => {
    expect(formWarnings(t)).toEqual(["1 value below zero left out of the pie"]);
    expect(formWarnings({ ...t, look: { ...t.look, type: "bar" } })).toEqual([]);
    expect(
      isEmptyChart(
        table({ type: "pie" }, "text", [series("v", "pie"), series("w", "pie")], [["a", null, 1]]),
      ),
    ).toBe(true);
  });
});

describe("the look", () => {
  it("title, labels and legend come from the file", () => {
    const rows: [string, number][] = [["x", 1]];
    const o = option(
      table(
        { type: "bar", title: "T", xLabel: "X", yLabel: "Y", legend: false },
        "text",
        [series("a")],
        rows,
      ),
    );
    expect(o.title).toMatchObject({ show: true, text: "T" });
    expect([o.xAxis.name, o.yAxis[0].name, o.legend.show]).toEqual(["X", "Y", false]);
    const bare = option(table({ type: "bar" }, "text", [series("a")], rows));
    expect(bare.title).toMatchObject({ show: false, text: "" });
    expect([bare.xAxis.name, bare.yAxis[0].name, bare.legend.show]).toEqual(["", "", true]);
  });

  it("a picture has no zoom and no tooltip", () => {
    const o = option(table({ type: "line" }, "text", [series("a", "line")], [["x", 1]]), {
      interactive: false,
    });
    expect(o.dataZoom).toEqual([]);
    expect(o.tooltip.show).toBe(false);
  });

  it("an empty table, or only blank values, is an empty chart", () => {
    expect(isEmptyChart(table({ type: "bar" }, "text", [series("a")], []))).toBe(true);
    expect(isEmptyChart(table({ type: "bar" }, "text", [series("a")], [["x", null]]))).toBe(true);
    expect(isEmptyChart(table({ type: "bar" }, "text", [series("a")], [["x", 0]]))).toBe(false);
  });
});

describe("new data and new colours over a drawn chart", () => {
  const t = table(
    { type: "bar", title: "T" },
    "text",
    [series("a"), series("b")],
    [
      ["x", 1, 2],
      ["y", 3, 4],
      ["z", 5, 6],
    ],
  );

  it("keep the zoom and the hidden series, and leave nothing of the old look", () => {
    const chart = draw(t);
    chart.dispatchAction({ type: "dataZoom", start: 20, end: 60 });
    chart.dispatchAction({ type: "legendUnSelect", name: "a" });
    const next = {
      ...t,
      look: { ...t.look, title: null },
      rows: [
        { x: "x", values: [9, 9] },
        { x: "w", values: [8, 8] },
      ],
    };
    expect(structureKey(next)).toBe(structureKey(t));
    chart.setOption(
      chartOption(next, {
        ...context,
        theme: { ...THEME, palette: ["#111111", "#222222", "#333333"] },
      }),
    );
    // eslint-disable-next-line typescript/no-explicit-any
    const o = chart.getOption() as any;
    expect(o.dataZoom[0]).toMatchObject({ start: 20, end: 60 });
    expect(o.legend[0].selected).toMatchObject({ a: false });
    expect(o.series).toHaveLength(2);
    expect(o.series[0].data).toEqual([9, 8]);
    expect(o.xAxis[0].data).toEqual(["x", "w"]);
    expect(o.title[0].show).toBe(false);
    expect(o.color).toEqual(["#111111", "#222222", "#333333"]);
    chart.dispose();
  });

  it("another type, axis or set of series is another structure", () => {
    const key = structureKey(t);
    expect(structureKey({ ...t, look: { ...t.look, type: "line" } })).not.toBe(key);
    expect(structureKey({ ...t, series: t.series.slice(0, 1) })).not.toBe(key);
    expect(structureKey({ ...t, series: [series("a"), series("c")] })).not.toBe(key);
  });
});

it("the palette starts with the accent and drops the named colour closest to it", () => {
  expect(seriesPalette("rgb(250, 100, 0)", ["#0000ff", "#ff6600", "#00ff00"])).toEqual([
    "rgb(250, 100, 0)",
    "#0000ff",
    "#00ff00",
  ]);
});
