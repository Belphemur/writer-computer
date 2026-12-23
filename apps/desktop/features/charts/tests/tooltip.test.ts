// @vitest-environment jsdom
// The tooltip is elements with text: what the vault holds is never markup.
import { expect, it } from "vite-plus/test";
import type { ChartReady } from "../web/ipc";
import { chartTooltip } from "../web/lib/tooltip";
import { series, table, THEME } from "./helpers/tables";

const tooltip = (t: ChartReady, isOff: (name: string) => boolean = () => false) =>
  chartTooltip(t, { formatDate: (iso) => `on ${iso}`, palette: THEME.palette, isOff });
/** What ECharts says of one hovered point. */
const at = (dataIndex: number, seriesIndex = 0) => ({ seriesIndex, dataIndex, color: "#123456" });

it("shows names and values as text, never HTML", () => {
  const evil = "<img src=x onerror=alert(1)>";
  const t = table({ type: "bar" }, "text", [series(evil)], [[evil, 0.1 + 0.2]]);
  const box = tooltip(t)([at(0)]);
  expect(box.querySelector("img")).toBeNull();
  expect(box.textContent).toBe(`${evil}${evil}0.3`);
});

it("reads the row under the pointer in the order it is drawn, without blank values", () => {
  const t = table(
    { type: "line" },
    "date",
    [series("a", "line"), series("b", "line")],
    [
      ["2026-02-01", 2, 20],
      ["2026-01-01", 1, null],
    ],
  );
  expect(tooltip(t)([at(0)]).textContent).toBe("on 2026-01-01a1");
});

it("lists every series of the row, whichever ones ECharts found under the pointer", () => {
  // each dense line keeps its own points, so ECharts names only those that kept this one
  const three = ["a", "b", "c"].map((n) => series(n, "line"));
  const t = table({ type: "line" }, "text", three, [["x", 1, 2, 3]]);
  const box = tooltip(t)([at(0, 1)]);
  expect(box.textContent).toBe("xa1b2c3");
  expect(
    [...box.children].slice(1).map((l) => (l.firstChild as HTMLElement).style.backgroundColor),
  ).toEqual(["rgb(255, 0, 0)", "rgb(0, 255, 0)", "rgb(0, 0, 255)"]);
  expect(tooltip(t, (name) => name === "a")([at(0, 1)]).textContent).toBe("xb2c3");
});

it("a point of a scatter is itself only", () => {
  const t = table(
    { type: "scatter" },
    "number",
    [series("a", "scatter"), series("b", "scatter")],
    [[1500, 1, 2]],
  );
  expect(tooltip(t)(at(0, 1)).textContent).toBe("1,500b2");
});

it("a slice is named by its row and shows its share, past the rows a pie leaves out", () => {
  const t = table(
    { type: "pie" },
    "text",
    [series("v", "pie")],
    [
      ["Debt", -5],
      ["Rent", 800],
      ["Rent", 1200],
    ],
  );
  const slice = { ...at(1), name: "an internal name", percent: 60 };
  expect(tooltip(t)(slice).textContent).toBe("Rent1,200 (60%)");
});

it("many series show the largest and how many more", () => {
  const many = Array.from({ length: 20 }, (_, i) => series(`s${i}`));
  const box = tooltip(table({ type: "bar" }, "text", many, [["x", ...many.map((_, i) => i)]]))([
    at(0),
  ]);
  expect(box.children).toHaveLength(14); // the heading, 12 series, the rest
  expect(box.children[1]!.textContent).toBe("s1919");
  expect(box.lastElementChild!.textContent).toBe("8 more");
});
