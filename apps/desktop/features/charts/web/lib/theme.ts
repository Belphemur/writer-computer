// The colours a chart is drawn with, from the app's theme (`lib/canvas-colors.ts`: opaque, because a
// canvas cannot read the translucent tokens). Series take the accent first, then the app's named
// colours (`shared/project-colors.json`, which has a light and a dark value of each) in an order
// where neighbours stay apart for a colour-blind reader (SPECs/charts-spec.md, "Phase 3b as built").
import projectColors from "@shared/project-colors.json";
import { readCanvasColors, rgbChannels } from "@/lib/canvas-colors";

const ORDER = ["blue", "green", "purple", "red", "teal", "yellow", "pink", "orange"] as const;
type Hue = (typeof ORDER)[number];
type Role = "text" | "muted" | "faint" | "line" | "background" | "accent";

export interface ChartTheme {
  /** Titles and tooltips. */
  text: string;
  /** Axis labels and the legend. */
  muted: string;
  /** A series switched off in the legend. */
  faint: string;
  /** Axes and grid lines. */
  line: string;
  background: string;
  font: string;
  /** The series' colours, in order; they repeat past the last. */
  palette: string[];
}

const hues = (mode: "light" | "dark") =>
  Object.fromEntries(projectColors.colors.map((c) => [c.name, c[mode]])) as Record<Hue, string>;

const COLORS = {
  vars: {
    text: "--text-primary",
    muted: "--text-muted",
    faint: "--text-icon-muted",
    line: "--line-subtle",
    background: "--bg-base",
    accent: "--accent",
    ...(Object.fromEntries(ORDER.map((h) => [h, `--project-color-${h}`])) as Record<Hue, string>),
  },
  light: {
    text: "#1f1f26",
    muted: "#6f6f78",
    faint: "#a3a3a8",
    line: "#dcdce0",
    background: "#ffffff",
    accent: "#ff6a00",
    ...hues("light"),
  },
  dark: {
    text: "#fcfcfc",
    muted: "#8e8e94",
    faint: "#6f6f75",
    line: "#2c2c30",
    background: "#111111",
    accent: "#ff6a00",
    ...hues("dark"),
  },
  baseVar: "--bg-base",
} satisfies Parameters<typeof readCanvasColors<Role | Hue>>[1];

/** The accent, then the named colours without the one closest to it. */
export function seriesPalette(accent: string, named: readonly string[]): string[] {
  const a = rgbChannels(accent);
  const distance = (color: string) => {
    const c = rgbChannels(color);
    return a && c ? Math.hypot(a[0] - c[0], a[1] - c[1], a[2] - c[2]) : Infinity;
  };
  const closest = named.reduce(
    (best, c, i) => (distance(c) < distance(named[best]!) ? i : best),
    0,
  );
  return [accent, ...named.filter((_, i) => i !== closest)];
}

/** The colour of the series, or the slice, at `index`: drawn and named with the same one. */
export function seriesColor(palette: readonly string[], index: number): string {
  return palette[index % palette.length]!;
}

export function readChartTheme(el: HTMLElement): ChartTheme {
  const c = readCanvasColors<Role | Hue>(el, COLORS);
  return {
    text: c.text,
    muted: c.muted,
    faint: c.faint,
    line: c.line,
    background: c.background,
    font: getComputedStyle(el).fontFamily || "sans-serif",
    palette: seriesPalette(
      c.accent,
      ORDER.map((h) => c[h]),
    ),
  };
}
