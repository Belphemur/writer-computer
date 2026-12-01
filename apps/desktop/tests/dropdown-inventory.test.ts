// Inventory guard (docs/design.md, Overlays): every dropdown picker is the shared searchable
// `Dropdown` (`src/components/dropdown/`), so the pickers look, filter and work the same. A native
// `<select>` is a second picker with no search and an OS-drawn list that cannot be themed.
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { DESKTOP, sourceFiles } from "./helpers/import-graph";

// JSX and `document.createElement`. Not `createEl("select")` in `features/obsidian-host/web/host/api/ui.ts`:
// Obsidian's `DropdownComponent` hands plugins a real `selectEl`, which is the plugin API's contract.
const NATIVE_SELECT = /<select[\s>]|createElement\(\s*["']select["']/;

// Different on purpose, each with a reason. Any new entry needs one. Empty: none needed so far.
const ALLOWED = new Set<string>([]);

describe("dropdown inventory", () => {
  const files = [...sourceFiles(join(DESKTOP, "src")), ...sourceFiles(join(DESKTOP, "features"))]
    .map((f) => relative(DESKTOP, f))
    .filter((rel) => !rel.includes("/tests/"));

  it("scans the source folders", () => {
    expect(files.length).toBeGreaterThan(300);
  });

  it("the shared Dropdown exists", () => {
    expect(files).toContain("src/components/dropdown/dropdown.tsx");
  });

  it("no app file renders a native <select> outside the allowlist", () => {
    const offenders = files
      .filter((rel) => !ALLOWED.has(rel))
      .filter((rel) => NATIVE_SELECT.test(readFileSync(join(DESKTOP, rel), "utf8")));
    expect(offenders).toEqual([]);
  });

  it("every allowlisted file still exists and still needs its entry", () => {
    const stale = [...ALLOWED].filter((rel) => {
      try {
        return !NATIVE_SELECT.test(readFileSync(join(DESKTOP, rel), "utf8"));
      } catch {
        return true;
      }
    });
    expect(stale).toEqual([]);
  });
});
