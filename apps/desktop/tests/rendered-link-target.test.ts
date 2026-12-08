// @vitest-environment jsdom
// `renderedLinkTargetAt`: what rendered text outside the editor's DOM (the footnote hover card, the
// fullscreen table) opens, from the markers the editor's own link handlers read.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

const mocks = vi.hoisted(() => ({
  wiki: vi.fn((raw: string, ..._rest: unknown[]) => ({
    kind: "custom",
    open: () => {},
    tag: `wiki:${raw}`,
  })),
  tag: vi.fn((name: string) => ({ kind: "custom", open: () => {}, tag: `tag:${name}` })),
}));
vi.mock("@/lib/link-activation", async (orig) => ({
  ...(await orig<typeof import("@/lib/link-activation")>()),
  wikiLinkTarget: mocks.wiki,
  tagLinkTarget: mocks.tag,
}));

import { editorNotePath } from "../src/lib/editor-views";
import { renderedLinkTargetAt } from "../src/components/editor-area/link-navigation";

const view = {
  state: { facet: (f: unknown) => (f === editorNotePath ? () => "/v/n.md" : undefined) },
  dom: { isConnected: true },
} as never;

const html = (markup: string) => {
  const host = document.createElement("div");
  host.innerHTML = markup;
  return host;
};

describe("renderedLinkTargetAt", () => {
  test("a wiki link carries its raw target to the wiki opener, with the note's path", () => {
    const el = html('<span class="cm-wiki-link" data-wiki-target="Note#H|alias"><i>x</i></span>');
    const hit = renderedLinkTargetAt(el.querySelector("i")!, view);
    expect(hit).toMatchObject({ external: false, target: { tag: "wiki:Note#H|alias" } });
    const [, getPath] = mocks.wiki.mock.calls.at(-1)!;
    expect((getPath as () => string)()).toBe("/v/n.md");
  });

  test("a Markdown link opens through the link-navigation opener; only a web URL is external", () => {
    const web = renderedLinkTargetAt(
      html('<span class="cm-rendered-link" data-href="https://example.com">a</span>')
        .firstElementChild!,
      view,
    );
    expect(web).toMatchObject({ external: true, target: { kind: "custom" } });
    const mail = renderedLinkTargetAt(
      html('<span class="cm-rendered-link" data-href="mailto:a@b.c">a</span>').firstElementChild!,
      view,
    );
    expect(mail?.external).toBe(true);
    const note = renderedLinkTargetAt(
      html('<span class="cm-rendered-link" data-href="dir/Note.md">a</span>').firstElementChild!,
      view,
    );
    expect(note).toMatchObject({ external: false, target: { kind: "custom" } });
  });

  test("a tag pill opens the tag search", () => {
    const el = html('<span class="cm-tag-pill" data-tag="idea">#idea</span>').firstElementChild!;
    expect(renderedLinkTargetAt(el, view)).toMatchObject({ target: { tag: "tag:idea" } });
  });

  test("anything else is not a link", () => {
    expect(renderedLinkTargetAt(html("<p>plain</p>").firstElementChild!, view)).toBeNull();
  });
});

test("footnote class names are spelled once, in dom.ts", () => {
  const root = join(import.meta.dirname, "../src");
  const files = [
    ...readdirSync(join(root, "lib/footnotes")).map((f: string) => join(root, "lib/footnotes", f)),
    ...readdirSync(join(root, "components/editor-area"))
      .filter((f: string) => f.startsWith("footnote-"))
      .map((f: string) => join(root, "components/editor-area", f)),
  ].filter((f) => f.endsWith(".ts") && !f.endsWith("dom.ts"));
  expect(files.length).toBeGreaterThan(4);
  for (const file of files) {
    const code = (readFileSync(file, "utf8") as string)
      .split("\n")
      .filter((line: string) => !/^\s*(\/\/|\*|\/\*)/.test(line));
    expect(
      code.filter((line: string) => /["'][^"'\n]*cm-footnote/.test(line)),
      file,
    ).toEqual([]);
  }
  // and the stylesheet names no footnote class dom.ts does not define
  const dom = readFileSync(join(root, "lib/footnotes/dom.ts"), "utf8");
  const css = readFileSync(join(root, "lib/footnotes/footnotes.css"), "utf8");
  for (const [name] of css.matchAll(/\.cm-(?:tooltip-)?footnotes?[\w-]*/g)) {
    expect(dom, name).toContain(name.slice(1));
  }
});
