// Inventory guard (`writer-dialogs` skill, rule 1): a native dialog is opened through the keyed
// wrappers of `src/lib/tauri.ts` only (`confirmAction`, `pickPath`, `pickSavePath`), so a repeated
// trigger can never stack a second one. No other file imports the dialog plugin's functions.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, matchesGlob, relative } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { TEST_INCLUDE } from "../test-include";
import { DESKTOP, sourceFiles } from "./helpers/import-graph";

const WRAPPER = "src/lib/tauri.ts";
// any way of reaching the plugin: a static or dynamic import, a require, a `plugin:dialog|…` call
const IMPORT = /["']@tauri-apps\/plugin-dialog["']|plugin:dialog/;

describe("native dialog inventory", () => {
  const files = [...sourceFiles(join(DESKTOP, "src")), ...sourceFiles(join(DESKTOP, "features"))];

  it("scans the source folders", () => {
    expect(files.length).toBeGreaterThan(300);
  });

  it("no file imports the dialog plugin outside the keyed wrappers", () => {
    const offenders = files
      .map((f) => relative(DESKTOP, f))
      .filter((rel) => rel !== WRAPPER && !/\.test\.tsx?$/.test(rel) && !rel.includes("/tests/"))
      .filter((rel) => IMPORT.test(readFileSync(join(DESKTOP, rel), "utf8")));
    expect(offenders).toEqual([]);
  });

  it("the wrapper still imports it", () => {
    expect(IMPORT.test(readFileSync(join(DESKTOP, WRAPPER), "utf8"))).toBe(true);
  });
});

// A test file outside the folders the runner includes (`vite.config.ts` `test.include`) never runs.
describe("test file inventory", () => {
  const included = (rel: string) => TEST_INCLUDE.some((glob) => matchesGlob(rel, glob));
  const SKIP = new Set(["node_modules", "dist", "src-tauri", "target", ".git"]);

  function testFiles(dir: string, out: string[] = []): string[] {
    for (const name of readdirSync(dir)) {
      if (SKIP.has(name)) continue;
      const full = join(dir, name);
      if (statSync(full).isDirectory()) testFiles(full, out);
      else if (/\.test\.tsx?$/.test(name)) out.push(relative(DESKTOP, full));
    }
    return out;
  }

  it("every *.test.ts(x) lives in an included folder", () => {
    const files = testFiles(DESKTOP);
    expect(files.length).toBeGreaterThan(100);
    expect(files.filter((f) => !included(f))).toEqual([]);
  });
});
