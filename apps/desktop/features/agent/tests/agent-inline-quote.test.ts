// The inline quote: a note selection that sits in the composer text as a blockquote, so a comment
// can be typed under it. The shape, parsing, insertion and the helpers every consumer reads.
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vite-plus/test";
import {
  formatQuote,
  isQuotablePath,
  isQuoteRef,
  mapQuotes,
  parseQuotes,
  quoteInsertion,
  quoteRefs,
  splitQuotes,
  stripQuotes,
} from "@features/agent/web/lib/inline-quote";

const sel = (text: string, path = "Notes/a.md", fromLine = 12, toLine = 18) => ({
  path,
  fromLine,
  toLine,
  text,
});

describe("inline quote format", () => {
  it("formats the header and every verbatim line, an empty line as a bare marker", () => {
    expect(formatQuote(sel("one\n\ntwo"))).toBe(
      "> [from @Notes/a.md, lines 12-18]\n> one\n>\n> two",
    );
    expect(formatQuote(sel(""))).toBe("> [from @Notes/a.md, lines 12-18]");
  });

  it("quotes a path with spaces, as a mention token", () => {
    expect(formatQuote(sel("x", "My Notes/a b.md", 1, 1))).toBe(
      '> [from @"My Notes/a b.md", lines 1-1]\n> x',
    );
  });

  it("parses back what it formats, nested quotes and blank lines included", () => {
    for (const q of [
      sel("one\n\ntwo"),
      sel("> a quote in the note\n> > deeper"),
      sel("  indented\n\ttabbed"),
      sel("", "My Notes/a b.md", 3, 3),
    ]) {
      const [parsed] = parseQuotes(`before\n${formatQuote(q)}\nafter`);
      expect(parsed).toMatchObject(q);
    }
  });

  it("a block ends at the first line that does not start with `>`; a header starts a new block", () => {
    const text = `${formatQuote(sel("a"))}\ncomment\n> my own quote\n${formatQuote(sel("b", "b.md", 1, 1))}\n${formatQuote(sel("c", "c.md", 2, 2))}`;
    expect(parseQuotes(text).map((q) => [q.path, q.text])).toEqual([
      ["Notes/a.md", "a"],
      ["b.md", "b"],
      ["c.md", "c"],
    ]);
    // a Markdown quote the user typed (no header) is not a block
    expect(parseQuotes("> just a quote\n> of mine")).toEqual([]);
  });

  it("ranges cover whole lines: the header start to the last quote line end", () => {
    const text = `intro\n${formatQuote(sel("x\ny"))}\nrest`;
    const [q] = parseQuotes(text);
    expect(text.slice(q!.from, q!.to)).toBe(formatQuote(sel("x\ny")));
  });

  it("splits into quote and text parts that join back to the text", () => {
    const text = `intro\n${formatQuote(sel("x"))}\ncomment one\n\n${formatQuote(sel("y"))}\ncomment two`;
    const parts = splitQuotes(text);
    expect(parts.map((p) => p.kind)).toEqual(["text", "quote", "text", "quote", "text"]);
    expect(parts.map((p) => (p.kind === "text" ? p.text : formatQuote(p.quote))).join("")).toBe(
      text,
    );
    expect(splitQuotes("plain")).toEqual([{ kind: "text", text: "plain" }]);
    expect(splitQuotes("")).toEqual([]);
  });

  it("strips, maps and lists the footer refs without the text", () => {
    const text = `${formatQuote(sel("secret @ghost"))}\nhello`;
    expect(stripQuotes(text)).toBe("\nhello");
    expect(mapQuotes(text, (q, i) => `[${i}:${q.fromLine}]`)).toBe("[0:12]\nhello");
    expect(quoteRefs(text)).toEqual([
      { kind: "selection", path: "Notes/a.md", text: "", fromLine: 12, toLine: 18 },
    ]);
  });
});

describe("quote insertion", () => {
  const block = formatQuote(sel("x", "a.md", 1, 1));

  it("into an empty text: the block, then the empty comment line the caret lands on", () => {
    const { insert, caret } = quoteInsertion("", 0, [sel("x", "a.md", 1, 1)]);
    expect(insert).toBe(`${block}\n`);
    expect(caret).toBe(insert.length);
  });

  it("mid-line: the block starts its own line, the rest of the line follows the caret", () => {
    const { insert, caret } = quoteInsertion("ab", 1, [sel("x", "a.md", 1, 1)]);
    expect(insert).toBe(`\n${block}\n`);
    const doc = `a${insert}b`;
    expect(doc.slice(caret)).toBe("b");
  });

  it("at a line start before a `>` line: a blank line keeps the two blocks apart", () => {
    const { insert } = quoteInsertion(`${block}\ntail`, 0, [sel("y", "a.md", 2, 2)]);
    expect(insert.endsWith("\n\n")).toBe(true);
    const doc = `${insert}${block}\ntail`;
    expect(parseQuotes(doc)).toHaveLength(2);
  });

  it("behind a quote line a comment line stays under the first block", () => {
    // mid-line at the end of a block, and at the start of the line right under it
    for (const [doc, pos] of [
      [block, block.length],
      [`${block}\n`, block.length + 1],
    ] as const) {
      const { insert } = quoteInsertion(doc, pos, [sel("y", "a.md", 2, 2)]);
      const next = doc.slice(0, pos) + insert + doc.slice(pos);
      expect(parseQuotes(next).map((q) => q.text)).toEqual(["x", "y"]);
      expect(next).toContain(`${block}\n\n> [from`);
    }
  });

  it("several selections are one block each with a comment line between", () => {
    const { insert } = quoteInsertion("", 0, [sel("a", "a.md", 1, 1), sel("b", "a.md", 2, 2)]);
    expect(parseQuotes(insert).map((q) => q.text)).toEqual(["a", "b"]);
    expect(insert).toContain("> a\n\n> [from");
  });
});

describe("the header path is a mention token", () => {
  // every shape the mention-token grammar has (spaces, `@`, trailing punctuation, quotes inside)
  const paths = [
    "Notes/a.md",
    "My Notes/a b.md",
    "a@b.md",
    "weird.",
    "name,",
    "(x)",
    "it's.md",
    "tab\tname.md",
    "Plan (draft).md",
    "a/b/c d/e.md",
    "Draft*",
    "a*",
    "x~",
    "a]",
    "[[x]]",
  ];
  it("round-trips every path through formatQuote and parseQuotes", () => {
    for (const path of paths) {
      expect(isQuotablePath(path), path).toBe(true);
      expect(parseQuotes(formatQuote(sel("x", path, 1, 2)))[0], path).toMatchObject({
        path,
        text: "x",
      });
    }
  });

  it("refuses a path the grammar cannot spell, instead of writing a header nobody reads back", () => {
    for (const path of ['a "b.md', 'x" y.md', "a\nb.md"]) {
      expect(isQuotablePath(path), path).toBe(false);
      expect(() => formatQuote(sel("x", path))).toThrow();
    }
  });
});

describe("shared vectors with title.rs", () => {
  const { cases } = JSON.parse(
    readFileSync(new URL("../../../shared/inline-quote-vectors.json", import.meta.url), "utf8"),
  ) as { cases: { name: string; text: string; stripped: string }[] };
  it("strip the same text as the Rust title code", () => {
    for (const c of cases) {
      const norm = stripQuotes(c.text)
        .replace(/[\s\u0085]+/g, " ")
        .replace(/^[\s\u0085]+|[\s\u0085]+$/g, "");
      expect(norm, c.name).toBe(c.stripped);
    }
  });
});

describe("isQuoteRef", () => {
  const ref = (path: string, fromLine: number, toLine: number, text = "") =>
    ({ kind: "selection", path, text, fromLine, toLine }) as const;
  const text = `${formatQuote(sel("x", "a.md", 1, 2))}\ncomment`;
  it("is a selection with no text whose path and lines a block of the text has", () => {
    expect(isQuoteRef(ref("a.md", 1, 2), text)).toBe(true);
    expect(isQuoteRef(ref("a.md", 1, 3), text)).toBe(false); // no such block: a pin like any other
    expect(isQuoteRef(ref("a.md", 1, 2, "own text"), text)).toBe(false);
    expect(isQuoteRef({ kind: "note", path: "a.md" }, text)).toBe(false);
  });
});
