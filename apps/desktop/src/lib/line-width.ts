import { SETTINGS_SCHEMA } from "./settings-schema";

/** The text column's width, in characters. One CSS variable carries it for every consumer
 *  (`--writer-editor-line-chars`); `App.css` multiplies it by the width of one character, which
 *  follows the editor font size and zoom, so a column grows with both. */
export const LINE_CHARS_VAR = "--writer-editor-line-chars";

/** Characters of the named widths. `readable` is about 730px at 16px. */
export const LINE_WIDTH_PRESETS = { readable: 80, wide: 120 } as const;

/** The column's width variable, which `App.css` derives from the characters. `full` overrides it
 *  with `100%` (the pane); nothing else branches. */
export const MAX_WIDTH_VAR = "--writer-editor-max-width";

const customDef = SETTINGS_SCHEMA.find((def) => def.key === "editor.line-width-custom");
if (typeof customDef?.min !== "number" || typeof customDef.max !== "number") {
  throw new Error("settings schema is missing the bounds of editor.line-width-custom");
}
const CUSTOM_MIN: number = customDef.min;
const CUSTOM_MAX: number = customDef.max;
const CUSTOM_DEFAULT = customDef.default as number;

/** Characters per line for the stored settings (`null` for full: the pane); anything unknown reads
 *  as `readable`. */
export function lineWidthChars(settings: Record<string, unknown>): number | null {
  const mode = settings["editor.line-width"];
  if (mode === "wide") return LINE_WIDTH_PRESETS.wide;
  if (mode === "full") return null;
  if (mode === "custom") {
    const raw = settings["editor.line-width-custom"];
    const chars = typeof raw === "number" && Number.isFinite(raw) ? raw : CUSTOM_DEFAULT;
    return Math.min(CUSTOM_MAX, Math.max(CUSTOM_MIN, Math.round(chars)));
  }
  return LINE_WIDTH_PRESETS.readable;
}

/** Push the width onto :root: the character count, or `100%` for full. */
export function applyLineWidth(root: HTMLElement, settings: Record<string, unknown>) {
  const chars = lineWidthChars(settings);
  if (chars === null) {
    root.style.setProperty(MAX_WIDTH_VAR, "100%");
    return;
  }
  root.style.removeProperty(MAX_WIDTH_VAR);
  root.style.setProperty(LINE_CHARS_VAR, String(chars));
}
