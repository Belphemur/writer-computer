// Inventory guard (`writer-dialogs` skill, rule 1): a native dialog is opened through the keyed
// wrappers of `src/lib/tauri.ts` only (`confirmAction`, `pickPath`, `pickSavePath`), so a repeated
// trigger can never stack a second one. No other file imports the dialog plugin's functions.
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { DESKTOP, sourceFiles } from "./helpers/import-graph";

const WRAPPER = "src/lib/tauri.ts";
const IMPORT = /from\s+["']@tauri-apps\/plugin-dialog["']/;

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
