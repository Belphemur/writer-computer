import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { describe, expect, test } from "vite-plus/test";
import { stripFallbackFonts } from "../vite-katex-fonts";

const real = readFileSync(
  createRequire(import.meta.url).resolve("katex/dist/katex.min.css"),
  "utf8",
);

describe("stripFallbackFonts", () => {
  test("keeps only the woff2 source of every font in the real stylesheet", () => {
    const out = stripFallbackFonts(real);
    expect(out).toContain('.woff2) format("woff2")');
    expect(out).not.toMatch(/\.(woff|ttf)\)/);
    expect(out.match(/@font-face/g)).toHaveLength(real.match(/@font-face/g)!.length);
  });

  test("fails when the stylesheet no longer has the fallback sources", () => {
    expect(() => stripFallbackFonts("a{color:red}")).toThrow(/vite-katex-fonts/);
  });

  test("fails when a fallback source is left behind", () => {
    expect(() =>
      stripFallbackFonts('@font-face{src:url(a.woff2) format("woff2"),url(b.ttf) format("x")}'),
    ).toThrow(/vite-katex-fonts/);
  });
});
