// The tooltip of a chart, built as elements with text nodes: a name or a value from the vault is
// never markup, whatever it holds.
import type { ChartReady } from "../ipc";
import { plotOf, xLabel } from "./chart-option";

/** At most this many series are listed; the largest values win. */
const MAX_LINES = 12;

// No float noise (0.1 + 0.2), no digit lost.
const NUMBER = new Intl.NumberFormat("en", { maximumSignificantDigits: 15 });

/** What is read of ECharts' formatter parameters: one per series under the pointer. */
interface Hovered {
  seriesIndex: number;
  dataIndex: number;
  name?: string;
  value?: unknown;
  percent?: number;
  color?: unknown;
}

function el(tag: "div" | "span", style: Partial<CSSStyleDeclaration>, text = ""): HTMLElement {
  const node = document.createElement(tag);
  Object.assign(node.style, style);
  node.textContent = text;
  return node;
}

function line(name: string, value: string, color: unknown): HTMLElement {
  const row = el("div", { display: "flex", alignItems: "center", gap: "6px" });
  row.append(
    el("span", {
      width: "8px",
      height: "8px",
      borderRadius: "2px",
      flexShrink: "0",
      backgroundColor: typeof color === "string" ? color : "transparent",
    }),
    el(
      "span",
      { maxWidth: "240px", overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" },
      name,
    ),
    el(
      "span",
      { marginLeft: "auto", paddingLeft: "12px", fontVariantNumeric: "tabular-nums" },
      value,
    ),
  );
  return row;
}

export function chartTooltip(table: ChartReady, formatDate: (iso: string) => string) {
  const plot = plotOf(table);
  const isDate = table.x.type === "date";
  return (params: unknown): HTMLElement => {
    const hovered = (Array.isArray(params) ? params : [params]) as Hovered[];
    const box = el("div", { display: "grid", gap: "2px" });
    const [first] = hovered;
    if (!first) return box;
    if (table.look.type === "pie") {
      const share = first.percent === undefined ? "" : ` (${first.percent}%)`;
      box.append(
        line(first.name ?? "", `${NUMBER.format(Number(first.value))}${share}`, first.color),
      );
      return box;
    }
    const x = plot.rows[first.dataIndex]?.x ?? null;
    box.append(
      el(
        "div",
        { fontWeight: "600" },
        typeof x === "number" && plot.axis === "value"
          ? NUMBER.format(x)
          : xLabel(x, isDate, formatDate),
      ),
    );
    const points = hovered.flatMap((h) => {
      const value = plot.rows[h.dataIndex]?.values[h.seriesIndex];
      return value == null ? [] : [{ ...h, value }];
    });
    const shown =
      points.length > MAX_LINES
        ? [...points].sort((a, b) => Math.abs(b.value) - Math.abs(a.value)).slice(0, MAX_LINES)
        : points;
    for (const p of shown) {
      box.append(line(plot.series[p.seriesIndex]?.name ?? "", NUMBER.format(p.value), p.color));
    }
    if (points.length > shown.length) {
      box.append(el("div", { opacity: "0.6" }, `${points.length - shown.length} more`));
    }
    return box;
  };
}
