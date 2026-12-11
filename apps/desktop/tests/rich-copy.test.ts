// @vitest-environment jsdom
import { describe, expect, it, vi } from "vite-plus/test";

const { writeHtml } = vi.hoisted(() => ({
  writeHtml: vi.fn(async (_html: string, _alt?: string) => {}),
}));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeHtml }));

import { copyMarkdownAsRichText, markdownToRichHtml } from "../src/lib/rich-copy";

describe("copy as rich text", () => {
  it("renders Markdown as HTML", () => {
    const html = markdownToRichHtml("# Title\n\nSome **bold** and *em* text.\n\n- one\n- two\n");
    expect(html).toContain("<h1>Title</h1>");
    expect(html).toContain("<strong>bold</strong>");
    expect(html).toContain("<em>em</em>");
    expect(html).toContain("<li>one</li>");
  });

  it("leaves the front matter out", () => {
    const html = markdownToRichHtml("---\ntitle: x\ntags: [a]\n---\nBody text\n");
    expect(html).not.toContain("title:");
    expect(html).toContain("<p>Body text</p>");
  });

  it("reads Obsidian's syntax the way it reads", () => {
    const html = markdownToRichHtml(
      "See [[Notes/Plan|the plan]] and [[Malaga]], ==this== %%hidden%%, ![[chart.png]].",
    );
    expect(html).toContain("the plan");
    expect(html).toContain("Malaga");
    expect(html).not.toContain("[[");
    expect(html).toContain("<mark>this</mark>");
    expect(html).not.toContain("hidden");
    expect(html).toContain("chart.png");
  });

  it("scrubs links into the vault to their text", () => {
    const html = markdownToRichHtml(
      "[[Notes/Plan|the plan]], ![[Malaga]], [doc](Notes/x.md), [rel](../y.md#h) and [web](https://example.com).",
    );
    // every vault link is plain text: no anchor, no path
    expect(html.match(/<a\b/g)).toHaveLength(1);
    expect(html).toContain('<a href="https://example.com">web</a>');
    for (const gone of ["Notes/Plan", "Notes/x.md", "../y.md", 'href="#'])
      expect(html).not.toContain(gone);
    for (const kept of ["the plan", "Malaga", "doc", "rel"]) expect(html).toContain(kept);
  });

  it("turns a callout into a quote with its title in bold", () => {
    const titled = markdownToRichHtml("> [!warning] Mind the gap\n> Body\n");
    expect(titled).toContain("<blockquote>");
    expect(titled).toContain("<strong>Mind the gap</strong>");
    expect(titled).not.toContain("[!warning]");
    expect(markdownToRichHtml("> [!note]\n> Body\n")).toContain("<strong>Note</strong>");
  });

  it("keeps code fences as written", () => {
    const html = markdownToRichHtml("```md\n> [!note] not a callout\n%%kept%%\n```\n");
    expect(html).toContain("[!note] not a callout");
    expect(html).toContain("%%kept%%");
  });

  it("keeps web links and images, drops vault paths and scripts", () => {
    const html = markdownToRichHtml(
      '[site](https://example.com) [local](Notes/x.md) ![web](https://example.com/a.png) ![local](img/a.png)\n\n<script>alert(1)</script><b onclick="x()">b</b>',
    );
    expect(html).toContain('href="https://example.com"');
    expect(html).not.toContain("Notes/x.md");
    expect(html).toContain('src="https://example.com/a.png"');
    expect(html).not.toContain("img/a.png");
    expect(html).toContain("local");
    expect(html).not.toContain("<script");
    expect(html).not.toContain("onclick");
  });

  it("renders a table and task boxes", () => {
    const html = markdownToRichHtml("| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] todo\n");
    expect(html).toContain("<table>");
    expect(html).toContain("☑");
    expect(html).toContain("☐");
  });

  it("writes the HTML with the Markdown as the plain-text fallback", async () => {
    await copyMarkdownAsRichText("**hi**");
    expect(writeHtml).toHaveBeenCalledWith(
      expect.stringContaining("<strong>hi</strong>"),
      "**hi**",
    );
  });
});
