// An inactive page slot must hide every descendant with `visibility: hidden !important`, or a
// child that sets itself visible (Excalidraw's footer, `.zen-mode-visibility`) draws over the
// active tab. jsdom applies no Tailwind CSS, so this compiles the slot's real classes through
// Tailwind's own compiler and reads the rules it emits.
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { compile } from "tailwindcss";
import { describe, expect, test } from "vite-plus/test";
import { PAGE_SLOT_CLASS } from "@/lib/page-visibility";

const req = createRequire(import.meta.url);

async function css(classes: string): Promise<string> {
  const compiler = await compile('@import "tailwindcss/utilities";', {
    base: import.meta.dirname,
    loadStylesheet: async (id: string, base: string) => {
      const path = req.resolve(id === "tailwindcss/utilities" ? "tailwindcss/utilities.css" : id);
      return { path, base, content: readFileSync(path, "utf8") };
    },
  });
  return compiler.build(classes.split(" "));
}

/** The declarations of the rules whose selector reaches descendants (`… *`). */
function descendantRules(sheet: string): string[] {
  return [...sheet.matchAll(/([^{}]*\s\*\)?)\s*\{([^}]*)\}/g)].map((m) => m[2].trim());
}

describe("page slot CSS", () => {
  test("an inactive slot hides every descendant, with !important", async () => {
    const rules = descendantRules(await css(PAGE_SLOT_CLASS.inactive));
    expect(rules).toContain("visibility: hidden !important;");
  });

  test("an active slot hides nothing", async () => {
    const sheet = await css(PAGE_SLOT_CLASS.active);
    expect(sheet).not.toMatch(/visibility:\s*hidden/);
  });
});
