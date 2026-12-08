// The footnote grammar and model (ADR 2026-12-07): `lib/footnotes/syntax.ts` and `model.ts`, pure.
import { describe, expect, test } from "vite-plus/test";
import { parseDocumentHeadings } from "../src/hooks/use-document-headings";
import {
  continuesDefinition,
  DEFINITION_INDENT,
  endsWithDefinition,
  labelKey,
  matchDefinitionStart,
  bracketPairs,
  matchInlineFootnoteAt,
  matchInlineFootnoteAtStart,
  matchReferenceAtStart,
  stripReferences,
  writtenLabels,
} from "../src/lib/footnotes/syntax";
import {
  backrefLetter,
  buildFootnoteModel,
  definitionsOf,
  nextFreeNumber,
  type FootnoteItem,
} from "../src/lib/footnotes/model";

describe("references", () => {
  test.each(["1", "smith-2020", "note", "Zażółć", "a.b_c"])("label %s", (label) => {
    expect(matchReferenceAtStart(`[^${label}] tail`)).toEqual({ label, length: label.length + 3 });
  });

  test.each(["[^two words]", "[^]", "[^a\tb]", "[^1", "[1]", "^[1]", " [^1]"])(
    "%j is not a reference",
    (src) => expect(matchReferenceAtStart(src)).toBeNull(),
  );
});

describe("definitions", () => {
  test("the mark takes `]:` and one space or tab", () => {
    expect(matchDefinitionStart("[^1]: text")).toEqual({ label: "1", markLength: 6 });
    expect(matchDefinitionStart("[^1]:\ttext")?.markLength).toBe(6);
    expect(matchDefinitionStart("[^1]:   text")?.markLength).toBe(6);
    expect(matchDefinitionStart("[^1]:")).toEqual({ label: "1", markLength: 5 });
  });

  test.each(["[^1] text", "[^a b]: x", "x [^1]: y", "[1]: x"])("%j is not a definition", (line) =>
    expect(matchDefinitionStart(line)).toBeNull(),
  );

  test("four columns continue a definition", () => expect(DEFINITION_INDENT).toBe(4));
});

describe("inline footnotes", () => {
  test("take balanced brackets, wiki links and escapes", () => {
    expect(matchInlineFootnoteAtStart("^[plain] x")).toEqual({ length: 8 });
    expect(matchInlineFootnoteAtStart("^[see [[Note]] and [a](b)] x")).toEqual({ length: 26 });
    expect(matchInlineFootnoteAtStart("^[a \\] b] x")).toEqual({ length: 9 });
  });

  test.each(["^[]", "^[open", "^x", "[^x]", "^[a [b]"])("%j is not one", (src) =>
    expect(matchInlineFootnoteAtStart(src)).toBeNull(),
  );

  test("a precomputed bracket table gives the same answer at any position", () => {
    const src = "x ^[a [b] c] y ^[open ^[late] z";
    const pairs = bracketPairs(src);
    expect(matchInlineFootnoteAt(src, 2, pairs)).toEqual({ length: 10 });
    expect(matchInlineFootnoteAt(src, 15, pairs)).toBeNull(); // never closes
    expect(matchInlineFootnoteAt(src, 22, pairs)).toEqual({ length: 7 }); // the later one does
    expect(matchInlineFootnoteAt(src, 2)).toEqual(matchInlineFootnoteAt(src, 2, pairs));
  });
});

test("labels match case-insensitively after trimming", () => {
  expect(labelKey(" Note ")).toBe("note");
  expect(labelKey("SMITH-2020")).toBe(labelKey("smith-2020"));
});

// -- the model ---------------------------------------------------------------------------------

const ref = (label: string, from: number): FootnoteItem => ({
  kind: "reference",
  label,
  from,
  to: from + label.length + 3,
});
const def = (label: string, from: number, to = from + 20): FootnoteItem => ({
  kind: "definition",
  label,
  from,
  to,
  contentFrom: from + label.length + 5,
  contentTo: to,
});
const inline = (from: number, to: number): FootnoteItem => ({
  kind: "inline",
  from,
  to,
  contentFrom: from + 2,
  contentTo: to - 1,
});

describe("numbering", () => {
  test("by first use, a label used again keeps its number", () => {
    const m = buildFootnoteModel([
      def("b", 200),
      def("a", 230),
      ref("b", 0),
      ref("a", 10),
      ref("b", 20),
    ]);
    expect(
      m.entries.map((e) => [e.number, e.source.kind === "definition" && e.source.label]),
    ).toEqual([
      [1, "b"],
      [2, "a"],
    ]);
    expect(m.refs.map((r) => [r.entry, r.use])).toEqual([
      [0, 0],
      [1, 0],
      [0, 1],
    ]);
    expect(m.entries[0]!.refs).toEqual([0, 2]);
  });

  test("inline footnotes are numbered in document order with the labelled ones", () => {
    const m = buildFootnoteModel([
      ref("x", 0),
      inline(10, 30),
      ref("y", 40),
      def("y", 100),
      def("x", 130),
    ]);
    expect(m.refs.map((r) => r.entry)).toEqual([0, 1, 2]);
    expect(m.entries.map((e) => e.source.kind)).toEqual(["definition", "inline", "definition"]);
  });

  test("labels match case-insensitively; the first definition wins", () => {
    const first = def("Note", 100);
    const second = def("NOTE", 130);
    const m = buildFootnoteModel([ref("note", 0), second, first]);
    expect(m.entries[0]!.source).toBe(first);
    expect(m.shadowed).toEqual([second]);
    expect(m.unused).toEqual([]);
  });

  test("a reference with no definition has no number; a definition no one uses is unused", () => {
    const orphan = def("z", 100);
    const m = buildFootnoteModel([ref("missing", 0), orphan]);
    expect(m.refs[0]).toMatchObject({ entry: null });
    expect(m.entries).toEqual([]);
    expect(m.unused).toEqual([orphan]);
    expect(m.labels).toEqual(new Set(["missing", "z"]));
  });

  test("a footnote inside a footnote's own text is not followed", () => {
    // [^a]: see [^b] and ^[nested]; [^b] is defined but only used inside a's text
    const m = buildFootnoteModel([
      ref("a", 0),
      def("a", 100, 160),
      ref("b", 120),
      inline(135, 150),
      def("b", 200),
    ]);
    expect(m.refs).toHaveLength(1);
    expect(m.entries).toHaveLength(1);
    expect(m.unused.map((d) => d.label)).toEqual(["b"]);
  });

  test("items may come in any order", () => {
    const m = buildFootnoteModel([def("a", 100), ref("a", 10), ref("a", 0)]);
    expect(m.refs.map((r) => r.item.from)).toEqual([0, 10]);
  });
});

test("definitionsOf lists used, unused and shadowed ones in document order", () => {
  const m = buildFootnoteModel([ref("a", 0), def("c", 300), def("a", 100), def("a", 200)]);
  expect(definitionsOf(m).map((d) => d.from)).toEqual([100, 200, 300]);
});

test("the next free number skips every label in use, not only referenced ones", () => {
  expect(nextFreeNumber(new Set())).toBe(1);
  expect(nextFreeNumber(new Set(["1", "2", "4", "note"]))).toBe(3);
});

test("back link letters run a..z, aa, ab", () => {
  expect([0, 1, 25, 26, 27, 701, 702].map(backrefLetter)).toEqual([
    "a",
    "b",
    "z",
    "aa",
    "ab",
    "zz",
    "aaa",
  ]);
});

describe("what continues a definition", () => {
  // The vectors a text scanner (the `marked` extension, phase 2) must agree with the Lezer composite on.
  test.each([
    [0, true, true], // a blank line stays inside; the line after it decides
    [0, false, false], // an unindented line ends it
    [3, false, false],
    [4, false, true],
    [8, false, true],
  ])("indent %i, blank %s -> %s", (indent, blank, expected) =>
    expect(continuesDefinition(indent, blank)).toBe(expected),
  );
});

describe("plain-text reads", () => {
  test("references are stripped from a title", () => {
    expect(stripReferences("Title[^1] and more[^note-2]")).toBe("Title and more");
    expect(stripReferences("A [[^b]] stays [^x y]")).toBe("A [[^b]] stays [^x y]");
  });

  test("a code span or an escaped bracket in a title is not a reference", () => {
    expect(stripReferences("Syntax `[^id]` here")).toBe("Syntax `[^id]` here");
    expect(stripReferences("Syntax \\[^id] here")).toBe("Syntax \\[^id] here");
    expect(stripReferences("`a` real[^1] `b`")).toBe("`a` real `b`");
  });

  test("a heading in the outline has no footnote label", () => {
    const [h] = parseDocumentHeadings("# Title[^1] now\n\n[^1]: x\n", {
      maxDepth: 6,
      slugDepth: 6,
    });
    expect(h!.text).toBe("Title now");
  });

  test("written labels, as keys", () => {
    expect([...writtenLabels("a[^1] b[^Note]\n\n[^1]: x")].sort()).toEqual(["1", "note"]);
  });

  test("a note ends with a definition", () => {
    expect(endsWithDefinition("a[^1]\n\n[^1]: x\n")).toBe(true);
    expect(endsWithDefinition("a[^1]\n\n[^1]: x\n\n    more\n\n")).toBe(true);
    expect(endsWithDefinition("> [^1]: x")).toBe(true);
    expect(endsWithDefinition("> [^1]: x\n>     more")).toBe(true); // indent past the quote mark
    expect(endsWithDefinition("> [^1]: x\n>  after")).toBe(false); // one column: a new paragraph
    expect(endsWithDefinition("[^1]: x\n\nafter\n")).toBe(false);
    expect(endsWithDefinition("")).toBe(false);
  });
});
