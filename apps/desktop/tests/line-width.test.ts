// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "vite-plus/test";
import {
  MAX_WIDTH_VAR,
  LINE_CHARS_VAR,
  LINE_WIDTH_PRESETS,
  lineWidthChars,
} from "../src/lib/line-width";
import { SETTINGS_SCHEMA, isShown } from "../src/lib/settings-schema";
import { applyCssVarBindings } from "../src/lib/theme";

const def = (key: string) => SETTINGS_SCHEMA.find((d) => d.key === key)!;

describe("line width settings", () => {
  test("the schema: a readable default and a bounded custom count shown only for custom", () => {
    expect(def("editor.line-width")).toMatchObject({
      category: "Editor",
      type: "enum",
      options: ["readable", "wide", "full", "custom"],
      default: "readable",
    });
    expect(def("editor.line-width-custom")).toMatchObject({
      type: "number",
      min: 40,
      max: 240,
      default: 80,
      showWhen: { key: "editor.line-width", equals: "custom" },
    });
    expect(def("editor.content-width")).toBeUndefined();
    expect(def("editor.line-width-custom").default).toBe(LINE_WIDTH_PRESETS.readable);
  });

  test("the row shows only while its condition holds", () => {
    const custom = def("editor.line-width-custom");
    expect(isShown(custom, { "editor.line-width": "wide" })).toBe(false);
    expect(isShown(custom, { "editor.line-width": "custom" })).toBe(true);
    expect(isShown(def("editor.line-width"), {})).toBe(true);
  });
});

describe("lineWidthChars", () => {
  test("named widths, full and custom with clamping", () => {
    expect(lineWidthChars({})).toBe(80);
    expect(lineWidthChars({ "editor.line-width": "readable" })).toBe(80);
    expect(lineWidthChars({ "editor.line-width": "wide" })).toBe(120);
    expect(lineWidthChars({ "editor.line-width": "full" })).toBeNull();
    const custom = (n: unknown) =>
      lineWidthChars({ "editor.line-width": "custom", "editor.line-width-custom": n });
    expect(custom(100)).toBe(100);
    expect(custom(5)).toBe(40);
    expect(custom(9999)).toBe(240);
    expect(custom(99.6)).toBe(100);
    expect(custom("x")).toBe(80);
    expect(lineWidthChars({ "editor.line-width": "bogus" })).toBe(80);
  });
});

describe("the CSS variable", () => {
  afterEach(() => {
    document.documentElement.style.removeProperty(LINE_CHARS_VAR);
    document.documentElement.style.removeProperty(MAX_WIDTH_VAR);
  });

  test("applyCssVarBindings writes the character count on :root", () => {
    applyCssVarBindings({ "editor.line-width": "wide" });
    expect(document.documentElement.style.getPropertyValue(LINE_CHARS_VAR)).toBe("120");
    applyCssVarBindings({ "editor.line-width": "custom", "editor.line-width-custom": 60 });
    expect(document.documentElement.style.getPropertyValue(LINE_CHARS_VAR)).toBe("60");
  });

  test("full sets the width to the pane and any other mode hands it back to the characters", () => {
    const style = document.documentElement.style;
    applyCssVarBindings({ "editor.line-width": "full" });
    expect(style.getPropertyValue(MAX_WIDTH_VAR)).toBe("100%");
    applyCssVarBindings({ "editor.line-width": "wide" });
    expect(style.getPropertyValue(MAX_WIDTH_VAR)).toBe("");
  });

  test("App.css and the Rust migration use the same character width", () => {
    const css = readFileSync(join(__dirname, "..", "src/App.css"), "utf8");
    const rust = readFileSync(join(__dirname, "..", "src-tauri/src/config.rs"), "utf8");
    expect(css).toContain("* 0.57 * var(--writer-editor-font-size)");
    expect(rust).toContain("const CHAR_EM: f64 = 0.57;");
  });

  test("every consumer reads the one width: no pixel literal, no second variable", () => {
    const read = (path: string) => readFileSync(join(__dirname, "..", path), "utf8");
    const css = read("src/App.css");
    expect(css).toContain("--writer-editor-max-width: calc(");
    expect(css).not.toMatch(/^\s*--writer-editor-max-width:\s*\d/m);
    const theme = read("src/components/editor-area/prosemark-theme.css");
    const pane = read("src/components/editor-area/editor-pane.tsx");
    for (const source of [theme, pane]) {
      expect(source).not.toContain("734");
      expect(source).not.toContain("editor-max-width");
    }
    expect(theme.match(/--writer-editor-outer-width/g)).toHaveLength(2);
    expect(pane).toContain("var(--writer-editor-outer-width)");
  });
});
