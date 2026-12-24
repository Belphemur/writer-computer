// The translation from a chart's table to an ECharts option, and that ECharts itself (its SVG
// server mode, no DOM) reads it as meant: repeated names stay two places, dates keep their wall
// clock, and data merged over a zoomed chart leaves the zoom and the hidden series alone.
import { init, use } from "echarts/core";
import { SVGRenderer } from "echarts/renderers";
import { afterEach, describe, expect, it } from "vite-plus/test";
import "../web/lib/echarts-lib"; // registers the charts Writer draws
import type { ChartReady } from "../web/ipc";
import {
  chartLabel,
  chartOption,
  fitOption,
  formWarnings,
  isEmptyChart,
  marksInView,
  plotOf,
  structureKey,
  wallClock,
  type OptionContext,
} from "../web/lib/chart-option";
import { seriesColor, seriesPalette } from "../web/lib/theme";
import { series, table, THEME } from "./helpers/tables";

use([SVGRenderer]);

const context: OptionContext = {
  theme: THEME,
  interactive: true,
  formatDate: (iso) => `on ${iso}`,
  size: { width: 640, height: 400 },
};
/** The option as plain data, for the parts a test reads. */
// eslint-disable-next-line typescript/no-explicit-any
const option = (t: ChartReady, c: Partial<OptionContext> = {}): any =>
  chartOption(t, { ...context, ...c });
const drawn: { dispose: () => void }[] = [];
afterEach(() => drawn.splice(0).forEach((chart) => chart.dispose()));
const draw = (t: ChartReady, size = context.size) => {
  const chart = init(null, null, { renderer: "svg", ssr: true, ...size });
  drawn.push(chart);
  chart.setOption(chartOption(t, { ...context, size }));
  return chart;
};
const texts = (svg: string) => [...svg.matchAll(/<text[^>]*>([^<]*)<\/text>/g)].map((m) => m[1]!);
/** What the picture says of dates: a row's own (`on ...`) or a tick of ECharts' own choosing. */
const dateTexts = (chart: { renderToSVGString: () => string }) =>
  texts(chart.renderToSVGString()).filter((x) => /^on |^[A-Z][a-z]{2}$|^20\d\d$/.test(x));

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
  });

  it("dates that repeat are categories for bars, lines and areas, and stay times for points", () => {
    const rows: [string, number][] = [
      ["2026-01-01", 1],
      ["2026-01-01", 2],
    ];
    const bars = table({ type: "bar" }, "date", [series("a")], rows);
    expect(plotOf(bars).axis).toBe("category");
    expect(option(bars).xAxis.data).toEqual(["on 2026-01-01", "on 2026-01-01"]);
    expect(plotOf(table({ type: "scatter" }, "date", [series("a", "scatter")], rows)).axis).toBe(
      "time",
    );
  });

  const MONTH_ENDS = ["2026-01-31", "2026-02-28", "2026-03-31", "2026-04-30"];
  const bars = (days: string[]) =>
    table(
      { type: "bar" },
      "date",
      [series("a")],
      days.map((d, i): [string, number] => [d, i + 1]),
    );

  it("a few dates are the ticks themselves: a month's or a year's last day never reads as the next", () => {
    expect(dateTexts(draw(bars(MONTH_ENDS)))).toEqual(MONTH_ENDS.map((d) => `on ${d}`));
    const years = ["2021-12-31", "2022-12-31", "2023-12-31"];
    expect(dateTexts(draw(bars(years)))).toEqual(years.map((d) => `on ${d}`));
    // each tick stands under its own bar
    const { axisTick, axisLabel } = option(bars(MONTH_ENDS)).xAxis;
    expect(axisTick.customValues).toEqual(MONTH_ENDS.map((d) => wallClock(d)));
    expect(axisLabel.customValues).toEqual(axisTick.customValues);
  });

  it("zoomed in between two of a few dates the axis still names dates, also after new data", () => {
    const chart = draw(bars(MONTH_ENDS));
    let shown = bars(MONTH_ENDS);
    // as the canvas does: merged from inside ECharts' own event
    chart.on("datazoom", () => {
      const marks = marksInView(shown, chart);
      if (marks) chart.setOption(marks);
    });
    const zoom = (start: number, end: number) => {
      chart.dispatchAction({ type: "dataZoom", start, end });
      return dateTexts(chart);
    };
    // 2026-02-07 to 2026-02-20: no row's date is in it
    const between = zoom(8, 22);
    expect(between.length).toBeGreaterThan(1);
    expect(between.every((x) => /^on 2026-02-\d\d$/.test(x))).toBe(true);
    // down to a part of one day
    for (let end = 21; end > 10; end--) expect(zoom(10, end), `${end}`).not.toEqual([]);
    for (const start of [10, 10.2, 10.4, 10.6, 10.8])
      expect(zoom(start, start + 0.1), `${start}`).not.toEqual([]);
    zoom(8, 22);
    // a redraw writes the rows' own marks and keeps the zoom
    const next = bars([...MONTH_ENDS.slice(0, 3), "2026-04-29"]);
    shown = next;
    chart.setOption(chartOption(next, context));
    expect(dateTexts(chart)).toEqual([]);
    chart.setOption(marksInView(next, chart)!);
    expect(dateTexts(chart)).not.toEqual([]);
    expect(marksInView(next, chart)).toBeNull();
    // one of them in view: they are the marks again, and only they
    expect(zoom(0, 50)).toEqual(["on 2026-01-31", "on 2026-02-28"]);
    expect(zoom(0, 100)).toEqual([
      "on 2026-01-31",
      "on 2026-02-28",
      "on 2026-03-31",
      "on 2026-04-29",
    ]);
  });

  it("many dates have ECharts' ticks, and nothing of the few stays when they are merged over them", () => {
    const many = Array.from({ length: 90 }, (_, i) =>
      new Date(Date.UTC(2026, 0, 1 + i)).toISOString().slice(0, 10),
    );
    const chart = draw(bars(MONTH_ENDS));
    chart.setOption(chartOption(bars(many), context));
    const shown = dateTexts(chart);
    expect(shown.filter((x) => x.startsWith("on "))).toEqual([]);
    expect(shown).toContain("Mar");
    chart.setOption(chartOption(bars(MONTH_ENDS), context));
    expect(dateTexts(chart)).toEqual(MONTH_ENDS.map((d) => `on ${d}`));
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
    expect(pie.data.map((d: { value: number }) => d.value)).toEqual([3, 2]);
    expect(pie.data[0].itemStyle.color).not.toBe(pie.data[1].itemStyle.color);
    expect(option(t).xAxis).toBeUndefined();
  });

  it("two slices of one name are two entries of the legend, each with its own switch", () => {
    const chart = draw(t);
    const food = () => texts(chart.renderToSVGString()).filter((x) => x === "Food").length;
    expect(food()).toBe(4); // two labels, two entries
    const second = option(t).series[0].data[1].name;
    chart.dispatchAction({ type: "legendUnSelect", name: second });
    expect(food()).toBe(3); // the first slice keeps its label
    expect(option(t).series[0].data[0].name).toBe("Food"); // only a repeat is renamed
  });

  it("nothing above zero is no data, and zeroes are never drawn as equal parts", () => {
    const pie = (...values: number[]) =>
      table(
        { type: "pie" },
        "text",
        [series("v", "pie")],
        values.map((v, i): [string, number] => [`s${i}`, v]),
      );
    expect(isEmptyChart(pie(0, 0, 0))).toBe(true);
    expect(isEmptyChart(pie(-1, -2))).toBe(true);
    expect(isEmptyChart(pie(0, 1))).toBe(false);
    // the legend can switch off every slice above zero
    const chart = draw(pie(0, 0, 5));
    chart.dispatchAction({ type: "legendUnSelect", name: "s2" });
    // eslint-disable-next-line typescript/no-explicit-any
    const data = (chart as any).getModel().getSeriesByIndex(0).getData();
    const angles = [0, 1].map((i) => data.getItemLayout(i));
    expect(angles.map((l) => l.endAngle - l.startAngle)).toEqual([0, 0]);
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

  it("a long title, series, slice or axis name is cut to the chart's width", () => {
    const long = "N".repeat(200);
    const size = { width: 320, height: 320 };
    const look = { title: long, xLabel: long, yLabel: long };
    for (const t of [
      table({ type: "bar", ...look }, "text", [series(long), series("b")], [["x", 1, 2]]),
      table({ type: "pie", title: long }, "text", [series("v", "pie")], [[long, 1]]),
    ]) {
      const names = (chart: ReturnType<typeof draw>) =>
        texts(chart.renderToSVGString()).filter((x) => x.startsWith("NN"));
      const chart = draw(t, size);
      const narrow = names(chart);
      expect(narrow).toHaveLength(t.look.type === "pie" ? 3 : 4);
      for (const name of narrow) expect(name.length).toBeLessThan(45);
      // the same rule after a resize, without the data
      chart.setOption(fitOption(t, { width: 900, height: 600 }), { lazyUpdate: true });
      chart.resize({ width: 900, height: 600 });
      expect(names(chart)[0]!.length).toBeGreaterThan(narrow[0]!.length);
    }
  });

  it("is named by its form and size", () => {
    const rows: [string, number, number][] = [
      ["x", 1, 2],
      ["y", 1, 2],
    ];
    const two = [series("a"), series("b")];
    expect(chartLabel("Sales", table({ type: "bar" }, "text", two, rows))).toBe(
      "Chart Sales, bar, 2 series, 2 rows",
    );
    expect(chartLabel("Sales", table({ type: "pie" }, "text", two, rows.slice(1)))).toBe(
      "Chart Sales, pie, 1 series, 1 row",
    );
  });

  it("the drawn colour of a series is the one the tooltip names", () => {
    const four = ["a", "b", "c", "d"].map((n) => series(n));
    const chart = draw(table({ type: "bar" }, "text", four, [["x", 1, 2, 3, 4]]));
    expect(four.map((_, seriesIndex) => chart.getVisual({ seriesIndex }, "color"))).toEqual(
      four.map((_, i) => seriesColor(THEME.palette, i)),
    );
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
