// @vitest-environment jsdom
// Footnotes in the agent pane's rendered Markdown (issue #98, ADR 2026-12-07): the marked
// extension installed in the pane's renderer, the shared sanitizer allowlist, and streaming a
// reference before its definition arrives.
import { describe, expect, it, beforeEach } from "vite-plus/test";
import { externalOrAnchorUriRegExp } from "@/lib/external-url";
import { FOOTNOTE_CLASSES, FOOTNOTE_ID, SAFE_ATTR, SAFE_TAGS, sanitizeHtml } from "@/lib/safe-html";
import { liveParts, resetLiveBlocks } from "@features/agent/web/components/assistant-text";
import {
  markdownBlockCache,
  renderAgentMarkdown,
  renderAgentMarkdownBlocks,
} from "@features/agent/web/lib/markdown";

const htmlOf = (markdown: string): HTMLElement => {
  const host = document.createElement("div");
  host.innerHTML = renderAgentMarkdown(markdown);
  return host;
};

beforeEach(() => {
  markdownBlockCache.reset();
  resetLiveBlocks();
});

describe("agent markdown footnotes", () => {
  it("renders a reference and one Footnotes section with its text and back arrow", () => {
    const host = htmlOf("Claim[^1].\n\n[^1]: Smith 2020");
    const sup = host.querySelector("sup.footnote-ref");
    expect(sup?.textContent).toBe("1");
    const ref = sup?.querySelector("a");
    expect(ref?.getAttribute("href")).toBe("#fn-1");
    expect(ref?.getAttribute("id")).toBe("fnref-1-1");

    const section = host.querySelector("section.footnotes");
    expect(section).not.toBeNull();
    expect(section!.querySelector("h2")?.textContent).toBe("Footnotes");
    const li = section!.querySelector("li#fn-1");
    expect(li?.textContent).toContain("Smith 2020");
    const back = li!.querySelector("a.footnote-backref");
    expect(back?.getAttribute("href")).toBe("#fnref-1-1");
    expect(back?.textContent).toBe("↩");
    // the definition is not an ordinary paragraph
    expect(host.querySelector("p")?.textContent).toBe("Claim1.");
    expect(host.textContent).not.toContain("[^1]:");
  });

  it("supports labels, inline footnotes, reuse and numbered backrefs", () => {
    const host = htmlOf("A[^note] B^[an **aside**] C[^NOTE].\n\n[^note]: Source");
    const refs = [...host.querySelectorAll("sup.footnote-ref a")];
    expect(refs.map((a) => [a.textContent, a.getAttribute("href"), a.id])).toEqual([
      ["1", "#fn-1", "fnref-1-1"],
      ["2", "#fn-2", "fnref-2-1"],
      ["1", "#fn-1", "fnref-1-2"],
    ]);
    const section = host.querySelector("section.footnotes")!;
    expect(section.querySelector("#fn-2 p")?.innerHTML).toContain("<strong>aside</strong>");
    const backrefs = [...section.querySelectorAll("#fn-1 a.footnote-backref")];
    expect(backrefs.map((a) => [a.textContent, a.getAttribute("href")])).toEqual([
      ["↩ a", "#fnref-1-1"],
      ["↩ b", "#fnref-1-2"],
    ]);
  });

  it("renders a multi-paragraph definition as one footnote and keeps links inside it", () => {
    const host = htmlOf(
      "Claim[^a].\n\n[^a]: First [site](https://example.com)\n    continued.\n\n    Second [[Note]] paragraph.",
    );
    const lis = host.querySelectorAll("section.footnotes ol > li");
    expect(lis).toHaveLength(1);
    const li = lis[0]!;
    expect(li.querySelectorAll("p")).toHaveLength(2);
    expect(li.textContent).toMatch(/First site\s+continued\./);
    expect(li.textContent).toMatch(/Second Note\s+paragraph\./);
    const external = li.querySelector('a[href="https://example.com"]');
    expect(external?.getAttribute("rel")).toBe("noopener noreferrer nofollow");
    expect(li.querySelector('a[href^="#wikilink:"]')?.textContent).toBe("Note");
  });

  it("first definition wins; unused definitions are listed unnumbered and marked", () => {
    const host = htmlOf("Claim[^a].\n\n[^a]: First\n[^a]: Second\n[^u]: Unused");
    const section = host.querySelector("section.footnotes")!;
    expect(section.querySelector("ol li#fn-1")?.textContent).toContain("First");
    expect(section.querySelector("ol")?.textContent).not.toContain("Second");
    expect(section.textContent).toContain("[^u] Unused");
    expect(section.textContent).toContain("unused");
    expect(section.textContent).toContain("duplicate");
  });

  it("keeps an unresolved reference raw without a number or a section", () => {
    const host = htmlOf("Claim[^x].");
    expect(host.textContent?.trim()).toBe("Claim[^x].");
    expect(host.querySelector("sup.footnote-ref")).toBeNull();
    expect(host.querySelector("section.footnotes")).toBeNull();
  });
});

describe("footnote sanitisation", () => {
  const config = {
    tags: SAFE_TAGS,
    attrs: SAFE_ATTR.filter((a) => a !== "target"),
    uriRegexp: externalOrAnchorUriRegExp(),
    allowedClasses: FOOTNOTE_CLASSES,
    allowedIds: FOOTNOTE_ID,
  };
  const clean = (html: string) => sanitizeHtml(html, config, () => {});

  it("keeps only the footnote tags, classes and ids", () => {
    const out = clean(
      '<section class="footnotes evil" id="fn-1"><ol><li id="fn-1 evil"><a class="footnote-ref footnote-backref x" id="fnref-1-1" href="#fn-1">1</a></li></ol></section>',
    );
    const host = document.createElement("div");
    host.innerHTML = out;
    const section = host.querySelector("section")!;
    expect(section.classList.contains("footnotes")).toBe(true);
    expect(section.classList.contains("evil")).toBe(false);
    expect(section.getAttribute("id")).toBe("fn-1");
    const a = host.querySelector("a")!;
    expect(a.classList.contains("footnote-ref")).toBe(true);
    expect(a.classList.contains("footnote-backref")).toBe(true);
    expect(a.classList.contains("x")).toBe(false);
    expect(a.getAttribute("id")).toBe("fnref-1-1");
    expect(host.querySelector("#fn-1.evil")).toBeNull();
  });

  it("strips scripts, event handlers, styles and arbitrary classes/ids", () => {
    const out = clean(
      '<section class="footnotes" id="evil" onclick="alert(1)"><script>alert(1)</script><p class="x" id="arbitrary" style="color:red">ok</p><a href="javascript:alert(1)" onmouseover="x()">link</a></section>',
    );
    const host = document.createElement("div");
    host.innerHTML = out;
    expect(host.querySelector("script")).toBeNull();
    expect(host.querySelector("[onclick], [onmouseover], [style]")).toBeNull();
    expect(host.querySelector('[href^="javascript:"]')).toBeNull();
    expect(host.querySelector(".x")).toBeNull();
    expect(host.querySelector("#arbitrary")).toBeNull();
    expect(host.querySelector("section")!.getAttribute("id")).toBeNull();
  });

  it("rendered agent markdown strips raw HTML footnotes and keeps only generated markup", () => {
    const host = htmlOf(
      'Claim[^1].\n\n[^1]: <script>alert(1)</script> [bad](javascript:alert(1)) <img src=x onerror="alert(1)">',
    );
    expect(host.querySelector("script")).toBeNull();
    expect(host.querySelector("img")).toBeNull();
    expect(host.querySelector('[href^="javascript:"]')).toBeNull();
    expect(host.querySelector("[onerror], [onclick]")).toBeNull();
    expect(host.querySelector("section.footnotes #fn-1")).not.toBeNull();
  });
});

describe("streaming footnotes", () => {
  const block = (text: string) => ({ id: "text:m:0", text });

  it("updates a reference once its definition arrives on a later pass", () => {
    const first = liveParts(block("Claim[^1]."), 0).join("");
    expect(first).toContain("[^1]");
    expect(first).not.toContain("fnref-1-1");

    const second = liveParts(block("Claim[^1].\n\n[^1]: Smith 2020"), 200).join("");
    expect(second).toContain('id="fnref-1-1"');
    expect(second).toContain("Smith 2020");
    expect(second).toContain('<section class="footnotes">');
  });

  it("does not cache blocks of a document with footnote syntax", () => {
    renderAgentMarkdownBlocks("Claim[^1].");
    expect(markdownBlockCache.stats().entries).toBe(0);
    renderAgentMarkdownBlocks("Claim[^1].\n\n[^1]: Smith 2020");
    expect(markdownBlockCache.stats().entries).toBe(0);
    // the same cache still stores ordinary prose
    renderAgentMarkdownBlocks("A paragraph.\n\nAnother paragraph.\n\nLast one.");
    expect(markdownBlockCache.stats().entries).toBeGreaterThan(0);
  });

  it("keeps regex-like footnote text in code spans cacheable", () => {
    renderAgentMarkdownBlocks("`[^a-z]` and `^[a-z]+$`\n\nAnother paragraph.\n\nLast one.");
    expect(markdownBlockCache.stats().entries).toBeGreaterThan(0);
  });
});
