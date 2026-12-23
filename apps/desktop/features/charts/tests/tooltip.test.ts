// @vitest-environment jsdom
// The tooltip is elements with text: what the vault holds is never markup.
import { expect, it } from "vite-plus/test";
import { chartTooltip } from "../web/lib/tooltip";
import { series, table } from "./helpers/tables";

const date = (iso: string) => `on ${iso}`;
const at = (dataIndex: number, count = 1) =>
  Array.from({ length: count }, (_, seriesIndex) => ({ seriesIndex, dataIndex, color: "#ff0000" }));

it("shows names and values as text, never HTML", () => {
  const evil = "<img src=x onerror=alert(1)>";
  const t = table({ type: "bar" }, "text", [series(evil)], [[evil, 0.1 + 0.2]]);
  const box = chartTooltip(t, date)(at(0));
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
  expect(chartTooltip(t, date)(at(0, 2)).textContent).toBe("on 2026-01-01a1");
});

it("a slice shows its share; many series show the largest and how many more", () => {
  const pie = table({ type: "pie" }, "text", [series("v", "pie")], [["Rent", 1200]]);
  expect(
    chartTooltip(
      pie,
      date,
    )({ seriesIndex: 0, dataIndex: 0, name: "Rent", value: 1200, percent: 40 }).textContent,
  ).toBe("Rent1,200 (40%)");
  const many = Array.from({ length: 20 }, (_, i) => series(`s${i}`));
  const box = chartTooltip(
    table({ type: "bar" }, "text", many, [["x", ...many.map((_, i) => i)]]),
    date,
  )(at(0, 20));
  expect(box.children).toHaveLength(14); // the heading, 12 series, the rest
  expect(box.children[1]!.textContent).toBe("s1919");
  expect(box.lastElementChild!.textContent).toBe("8 more");
});
