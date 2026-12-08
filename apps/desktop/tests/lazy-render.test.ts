// @vitest-environment jsdom
// KaTeX and Pele are not in the startup chunk: they load on the first formula or diagram a note
// shows. This file runs before either has loaded (and never preloads them).
import { describe, expect, test, vi } from "vite-plus/test";
import { resolve } from "node:path";
import { DESKTOP, importsOf, staticGraph } from "@tests/helpers/import-graph";

const { renderMath, renderMathAsync } = await import("@/components/editor-area/math-renderer");
const { renderMermaid, renderMermaidAsync } =
  await import("@/components/editor-area/mermaid-renderer");
const { katexLibrary } = await import("@/components/editor-area/katex-loader");
const { peleLibrary } = await import("@/components/editor-area/pele-loader");
const { lazyLibrary } = await import("@/lib/lazy-library");

import { allowColdImports, waitLoaded } from "@tests/helpers/cold-import";

allowColdImports();

describe("math before KaTeX has loaded", () => {
  test("a widget shows its source, then swaps in the render in place", async () => {
    const { __testMathDecorations } = await import("@/components/editor-area/math-decorations");
    expect(renderMath("y^3", false)).toBeNull();
    const requestMeasure = vi.fn();
    const widget = new __testMathDecorations.MathWidget("y^3", false);
    const span = widget.toDOM({ requestMeasure } as never);
    expect(span.classList.contains("cm-math-pending")).toBe(true);
    expect(span.textContent).toBe("$y^3$");
    await waitLoaded(() => expect(span.innerHTML).toContain("katex"));
    expect(span.classList.contains("cm-math-pending")).toBe(false);
    expect(requestMeasure).toHaveBeenCalledOnce();
  });

  test("the async path renders, then repeats answer from the cache", async () => {
    const first = await renderMathAsync("x^2", false);
    expect(first.html).toContain("katex");
    expect(renderMath("x^2", false)).toEqual(first);
  });
});

describe("mermaid before Pele has loaded", () => {
  test("renderMermaid answers null, the async path renders and loads Pele once", async () => {
    expect(peleLibrary.loaded()).toBeNull();
    expect(renderMermaid('pie\n  "A" : 1')).toBeNull();
    const first = await renderMermaidAsync('pie\n  "A" : 1');
    expect(first.svg).toContain("<svg");
    expect(peleLibrary.loaded()).not.toBeNull();
    expect(renderMermaid('pie\n  "A" : 1')).toBe(first);
  });
});

describe("lazyLibrary", () => {
  test("shares one import and retries after a failure", async () => {
    const importer = vi
      .fn<() => Promise<{ n: number }>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValue({ n: 1 });
    const lib = lazyLibrary("test-lib", importer);
    expect(lib.loaded()).toBeNull();
    await expect(lib.load()).rejects.toThrow("offline");
    const [a, b] = await Promise.all([lib.load(), lib.load()]);
    expect(a).toBe(b);
    expect(importer).toHaveBeenCalledTimes(2);
    expect(lib.loaded()).toBe(a);
  });
});

describe("startup graph", () => {
  test("the entry chunk reaches neither katex nor pele", () => {
    const specs = [...staticGraph(resolve(DESKTOP, "src/main.tsx"))].flatMap((f) =>
      importsOf(f)
        .filter((i) => !i.dynamic && !i.typeOnly)
        .map((i) => i.spec),
    );
    expect(specs.filter((s) => s === "pele" || s === "katex" || s.startsWith("katex/"))).toEqual(
      [],
    );
  });
});

describe("startup graph reach", () => {
  test("the check walks as far as the editor's math and Mermaid widgets", () => {
    const reached = [...staticGraph(resolve(DESKTOP, "src/main.tsx"))].map((f) =>
      f.replace(/.*\/apps\/desktop\//, ""),
    );
    expect(reached).toContain("src/components/editor-area/math-decorations.ts");
    expect(reached).toContain("src/components/editor-area/mermaid-renderer.ts");
  });
});
