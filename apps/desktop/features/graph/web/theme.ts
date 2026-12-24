// The colors the canvas draws with. Sigma parses plain color strings (hex, rgb), not CSS variables
// or `color-mix()`, so the app's theme variables are resolved to `rgb()` once per theme change
// (`lib/canvas-colors.ts`). The palettes are fixed: group colors
// and property-label colors are picked by index so the same value always gets the same color.
import { readCanvasColors } from "@/lib/canvas-colors";

export interface GraphTheme {
  /** Notes with no rule or group. */
  accent: string;
  /** Link edges and quiet chrome. */
  edge: string;
  edgeStrong: string;
  label: string;
  /** Text that must read (matched and hovered labels, edge lines): the primary text colour. */
  text: string;
  /** The plate behind such a label. */
  labelBackground: string;
  /** Tags, missing notes and other secondary things. */
  muted: string;
  background: string;
}

export const FALLBACK_THEME: GraphTheme = {
  accent: "#7c6af7",
  edge: "#9a9aa4",
  edgeStrong: "#5f5f6b",
  label: "#4a4a55",
  text: "#1f1f26",
  labelBackground: "#ffffff",
  muted: "#a0a0aa",
  background: "#ffffff",
};

export const DARK_FALLBACK_THEME: GraphTheme = {
  accent: "#8b7cf8",
  edge: "#6b6b76",
  edgeStrong: "#a0a0aa",
  label: "#b8b8c2",
  text: "#ececf1",
  labelBackground: "#1e1e22",
  muted: "#7a7a85",
  background: "#1e1e22",
};

/** Mid-lightness hues that read on light and dark backgrounds: the one palette of group rules and
 *  property labels. */
export const PALETTE = [
  "#5b8def",
  "#e5734f",
  "#4fb286",
  "#c065d9",
  "#e0a93b",
  "#46b1c9",
  "#d9577e",
  "#8a9a3f",
] as const;

const VARS: Record<keyof GraphTheme, string> = {
  accent: "--accent",
  edge: "--line-subtle",
  edgeStrong: "--text-muted",
  label: "--text-secondary",
  text: "--text-primary",
  labelBackground: "--surface-primary",
  muted: "--text-icon-muted",
  background: "--surface-primary",
};

/** The theme variables on `el` as concrete, opaque colors (`lib/canvas-colors.ts`); the label plate
 *  is the opaque background so plates never draw white on a dark canvas. */
export function readTheme(el: HTMLElement): GraphTheme {
  const theme: GraphTheme = readCanvasColors(el, {
    vars: VARS,
    light: { ...FALLBACK_THEME },
    dark: { ...DARK_FALLBACK_THEME },
  });
  return { ...theme, labelBackground: theme.background };
}

/** A stable color for a property label: the label's rank in `labels` (sorted), wrapping. */
export function labelColor(label: string, labels: readonly string[]): string {
  const i = labels.indexOf(label);
  return PALETTE[(i === -1 ? hashString(label) : i) % PALETTE.length]!;
}

/** A stable color for a group key: its rank among `keys` (sorted), wrapping. */
export function groupColor(key: string, keys: readonly string[]): string {
  const i = keys.indexOf(key);
  return PALETTE[(i === -1 ? hashString(key) : i) % PALETTE.length]!;
}

function hashString(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0;
  return h;
}
