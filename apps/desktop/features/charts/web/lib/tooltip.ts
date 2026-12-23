// The tooltip of a chart, built as elements with text nodes: a name or a value from the vault is
// never markup, whatever it holds.
import type { ChartReady } from "../ipc";
import { pieSlices, plotOf, xLabel } from "./chart-option";
import { seriesColor } from "./theme";

/** At most this many series are listed; the largest values win. */
const MAX_LINES = 12;

// No float noise (0.1 + 0.2), no digit lost.
const NUMBER = new Intl.NumberFormat("en", { maximumSignificantDigits: 15 });

/** What is read of ECharts' formatter parameters. */
interface Hovered {
  seriesIndex: number;
  /** The place of the point in its series' data. */
  dataIndex: number;
  /** The share of a slice among those the legend leaves on. */
  percent?: number;
}

/** One line of text, however long the name. */
const CLIPPED: Partial<CSSStyleDeclaration> = {
  maxWidth: "240px",
  overflow: "hidden",
  textOverflow: "ellipsis",
  whiteSpace: "nowrap",
};

function el(tag: "div" | "span", style: Partial<CSSStyleDeclaration>, text = ""): HTMLElement {
  const node = document.createElement(tag);
  Object.assign(node.style, style);
  node.textContent = text;
  return node;
}

function line(name: string, value: string, color: string): HTMLElement {
  const row = el("div", { display: "flex", alignItems: "center", gap: "6px" });
  row.append(
    el("span", {
      width: "8px",
      height: "8px",
      borderRadius: "2px",
      flexShrink: "0",
      backgroundColor: color,
    }),
    el("span", CLIPPED, name),
    el(
      "span",
      { marginLeft: "auto", paddingLeft: "12px", fontVariantNumeric: "tabular-nums" },
      value,
    ),
  );
  return row;
}

export interface TooltipContext {
  formatDate: (iso: string) => string;
  /** The colours the series are drawn with, in order. */
  palette: readonly string[];
  /** Did the legend switch the series of this name off? */
  isOff: (name: string) => boolean;
}

/**
 * The tooltip of a hovered point. ECharts says which row is under the pointer and nothing more: of
 * dense lines it names only the series that kept this very point (each is thinned on its own), so
 * the values are read from the table, for every series the legend leaves on.
 */
export function chartTooltip(
  table: ChartReady,
  { formatDate, palette, isOff }: TooltipContext,
): (params: unknown) => HTMLElement {
  const plot = plotOf(table);
  const isDate = table.x.type === "date";
  const { type } = table.look;
  const slices = type === "pie" ? pieSlices(table, formatDate) : [];
  return (params) => {
    const first = (Array.isArray(params) ? params[0] : params) as Hovered | undefined;
    const box = el("div", { display: "grid", gap: "2px" });
    if (!first) return box;
    if (type === "pie") {
      const slice = slices[first.dataIndex];
      if (!slice) return box;
      const share = first.percent === undefined ? "" : ` (${first.percent}%)`;
      box.append(
        line(slice.label, `${NUMBER.format(slice.value)}${share}`, seriesColor(palette, slice.row)),
      );
      return box;
    }
    const row = plot.rows[first.dataIndex];
    if (!row) return box;
    box.append(
      el(
        "div",
        { ...CLIPPED, fontWeight: "600" },
        typeof row.x === "number" && plot.axis === "value"
          ? NUMBER.format(row.x)
          : xLabel(row.x, isDate, formatDate),
      ),
    );
    const points = plot.series.flatMap(({ name }, i) => {
      const value = row.values[i];
      const asked = type === "scatter" ? i === first.seriesIndex : !isOff(name);
      return asked && value != null ? [{ name, value, color: seriesColor(palette, i) }] : [];
    });
    const shown =
      points.length > MAX_LINES
        ? [...points].sort((a, b) => Math.abs(b.value) - Math.abs(a.value)).slice(0, MAX_LINES)
        : points;
    for (const p of shown) box.append(line(p.name, NUMBER.format(p.value), p.color));
    if (points.length > shown.length) {
      box.append(el("div", { opacity: "0.6" }, `${points.length - shown.length} more`));
    }
    return box;
  };
}
