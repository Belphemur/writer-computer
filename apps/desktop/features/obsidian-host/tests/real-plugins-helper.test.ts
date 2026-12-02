import { describe, expect, it, vi } from "vite-plus/test";

import { REAL_PLUGINS_ENV, resolveRealPlugin } from "./helpers/real-plugins";

describe("resolveRealPlugin", () => {
  it("skips and touches no path when the env var is unset or blank", () => {
    const exists = vi.fn(() => true);
    for (const env of [{}, { [REAL_PLUGINS_ENV]: "  " }]) {
      const p = resolveRealPlugin("dataview", env, exists);
      expect(p.dir).toBeNull();
      expect(p.title("real X")).toBe(`real X [skipped: set ${REAL_PLUGINS_ENV}]`);
    }
    expect(exists).not.toHaveBeenCalled();
  });

  it("returns the bundle folder and the plain title when both files are there", () => {
    const dir = "/bundles/dataview";
    const exists = (p: string) => p === `${dir}/main.js` || p === `${dir}/manifest.json`;
    const p = resolveRealPlugin("dataview", { [REAL_PLUGINS_ENV]: "/bundles" }, exists);
    expect(p.dir).toBe(dir);
    expect(p.title("real X")).toBe("real X");
  });

  it("names the missing bundle in the title when the env var is set", () => {
    const exists = (p: string) => p.endsWith("main.js");
    const p = resolveRealPlugin("dataview", { [REAL_PLUGINS_ENV]: "/bundles" }, exists);
    expect(p.dir).toBeNull();
    expect(p.title("real X")).toBe(`real X [skipped: no dataview bundle in ${REAL_PLUGINS_ENV}]`);
  });

  it("refuses a .obsidian root before touching any path", () => {
    const exists = vi.fn(() => true);
    for (const root of ["/v/.obsidian/plugins", "/v/.obsidian", "C:\\v\\.obsidian\\plugins"]) {
      expect(() => resolveRealPlugin("dataview", { [REAL_PLUGINS_ENV]: root }, exists)).toThrow(
        ".obsidian",
      );
    }
    expect(exists).not.toHaveBeenCalled();
  });
});
