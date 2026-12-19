// The `marked` footnote extension (ADR 2026-12-07, SPECs/footnotes-spec.md): tokens from the one
// syntax module, numbering from the one model, Obsidian's class names and ids.
import { Marked } from "marked";
import { describe, expect, test } from "vite-plus/test";
import {
  appendFootnoteSection,
  footnoteMarkedExtension,
} from "../src/lib/footnotes/marked-extension";

const marked = new Marked();
marked.use(footnoteMarkedExtension);

const render = (source: string): string => marked.parse(source, { async: false }) as string;

const ref = (n: number, id: string, href = `#fn-${n}`) =>
  `<sup class="footnote-ref"><a href="${href}" id="${id}">${n}</a></sup>`;

describe("footnote references and definitions", () => {
  test("a reference renders a superscript and one Footnotes section with a back arrow", () => {
    const html = render("Claim[^1].\n\n[^1]: Smith 2020");
    expect(html).toContain(`${ref(1, "fnref-1-1")}.`);
    expect(html).toContain('<section class="footnotes"><h2>Footnotes</h2><ol><li id="fn-1">');
    expect(html).toContain("<p>Smith 2020 ");
    expect(html).toContain('<a class="footnote-backref" href="#fnref-1-1">↩</a></p>');
    // the definition line is not an ordinary paragraph
    expect(html).not.toContain("<p>[^1]: Smith 2020</p>");
  });

  test("labels, first-use numbering, case-insensitive matching and reuse", () => {
    const html = render(
      "A[^note] B[^Smith-2020] C[^NOTE].\n\n[^note]: First\n[^smith-2020]: Second",
    );
    expect(html).toContain(ref(1, "fnref-1-1"));
    expect(html).toContain(ref(2, "fnref-2-1"));
    expect(html).toContain(ref(1, "fnref-1-2"));
    expect(html).toContain('href="#fnref-1-2">↩ b</a>');
    expect(html).toContain('href="#fnref-1-1">↩ a</a>');
    const lis = [...html.matchAll(/<li id="(fn-\d+)">/g)].map((m) => m[1]);
    expect(lis).toEqual(["fn-1", "fn-2"]);
  });

  test("inline footnotes are numbered with the labelled ones and render their Markdown", () => {
    const html = render(
      "Claim[^1] and ^[an **aside** with [a link](https://example.com)].\n\n[^1]: Source",
    );
    expect(html).toContain(ref(2, "fnref-2-1"));
    expect(html).toContain(
      '<li id="fn-2"><p>an <strong>aside</strong> with <a href="https://example.com">a link</a>',
    );
    expect(html).toContain('href="#fnref-2-1">↩</a>');
  });

  test("indented continuation lines and blank lines make one multi-paragraph footnote", () => {
    const html = render(
      "Claim[^a].\n\n[^a]: First paragraph\n    continued on the next line.\n\n    Second paragraph.\n\tTab continued.",
    );
    expect(html).toContain("<p>First paragraph\ncontinued on the next line.</p>");
    expect(html).toContain("<p>Second paragraph.\nTab continued. ");
    expect([...html.matchAll(/<li id="fn-a"/g)]).toHaveLength(0);
    expect([...html.matchAll(/<li id="fn-\d+">/g)]).toHaveLength(1);
    const section = html.slice(html.indexOf('<section class="footnotes">'));
    expect(section.match(/<p>/g)).toHaveLength(2);
  });

  test("a definition interrupts a paragraph and a definition inside code stays code", () => {
    expect(render("Claim[^1].\n[^1]: Smith 2020")).toContain(ref(1, "fnref-1-1"));
    const fenced = render("```\n[^1]: not a definition\n```\n\nClaim[^1].");
    expect(fenced).toContain("[^1]: not a definition");
    expect(fenced).not.toContain('<section class="footnotes">');
    expect(fenced).not.toContain('class="footnote-ref"');
  });

  test("a reference in a code span is not a footnote", () => {
    const html = render("`[^1]` is syntax.\n\n[^1]: Smith 2020");
    expect(html).toContain("<code>[^1]</code>");
    expect(html).not.toContain('class="footnote-ref"');
  });

  test("a reference with no definition stays raw without a number, and no section appears", () => {
    const html = render("Claim[^x].");
    expect(html).toContain("Claim[^x].");
    expect(html).not.toContain("footnote-ref");
    expect(html).not.toContain("footnotes");
  });

  test("the first definition wins; unused and duplicate definitions are listed unnumbered", () => {
    const html = render("Claim[^a].\n\n[^a]: First\n[^a]: Second\n[^unused]: Left over");
    expect(html).toContain("<p>First ");
    expect(html).not.toContain("Second </p></li>");
    const section = html.slice(html.indexOf('<section class="footnotes">'));
    expect(section).toContain("<h2>Footnotes</h2>");
    expect(section).toContain('<li id="fn-1">');
    expect(section).toContain("[^unused] Left over <em>unused</em>");
    expect(section).toContain("[^a] Second <em>duplicate</em>");
    // listed outside the ordered list, without a back arrow
    expect(section.indexOf("</ol>")).toBeLessThan(section.indexOf("[^unused]"));
  });

  test("an unused-only section still renders the Footnotes title", () => {
    const html = render("[^unused]: Left over");
    expect(html).toContain('<section class="footnotes"><h2>Footnotes</h2>');
    expect(html).toContain("[^unused] Left over <em>unused</em>");
  });

  test("lazy continuation lines stay in the definition, while a block ends it", () => {
    const html = render("Claim[^a].\n\n[^a]: first\ncontinued\n\n# Heading");
    expect(html).toContain("<p>first\ncontinued ");
    expect(html).toContain("<h1>Heading</h1>");
    const next = render("A[^1] B[^2].\n\n[^1]: one\n[^2]: two\nlazy");
    expect(next).toContain("<p>one ");
    expect(next).toContain("<p>two\nlazy ");
  });

  test("a definition inside a blockquote resolves references from the message", () => {
    const html = render("> Claim[^1].\n> [^1]: Smith");
    expect(html).toContain(ref(1, "fnref-1-1"));
    expect(html).toContain('<li id="fn-1"><p>Smith ');
  });

  test("a definition body resolves a reference link defined later in the message", () => {
    const html = render("Claim[^a].\n\n[^a]: See [site].\n\n[site]: https://example.com");
    expect(html).toContain('<a href="https://example.com">site</a>');
    expect(html).not.toContain("[site]");
  });
});

describe("the manual lex path (the agent pane's split parse)", () => {
  test("appendFootnoteSection numbers tokens after lexing and adds one section token", () => {
    const options = { ...marked.defaults, async: false as const };
    const tokens = marked.lexer("Claim[^1].\n\n[^1]: Smith 2020", options);
    appendFootnoteSection(tokens);
    expect(tokens.at(-1)!.type).toBe("footnotes");
    const html = tokens.map((token) => marked.parser([token], options)).join("");
    expect(html).toContain(ref(1, "fnref-1-1"));
    expect(html).toContain('<section class="footnotes">');
    // idempotent
    const count = tokens.length;
    appendFootnoteSection(tokens);
    expect(tokens).toHaveLength(count);
  });
});
