import { describe, expect, it } from "vite-plus/test";
import { hasHidden, splitHidden } from "@/lib/visible-chars";
import vectors from "@shared/visible-chars-vectors.json";

const marks = (t: string) => splitHidden(t).flatMap((p) => (p.mark ? [p.mark] : []));

describe("visible characters", () => {
  it("marks bidi, zero-width, BOM, CR and the line and paragraph separators, not a tab", () => {
    expect(marks("a‮b​c﻿\r\t")).toEqual(["⟨U+202E⟩", "⟨U+200B⟩", "⟨U+FEFF⟩", "⟨CR⟩"]);
    expect(marks("x y z")).toEqual(["⟨U+2028⟩", "⟨U+2029⟩"]);
    expect(hasHidden("x y")).toBe(true);
  });

  it("marks what the host marks in a server chat's card", () => {
    for (const { text, marked } of vectors) {
      expect(
        splitHidden(text)
          .map((p) => p.mark ?? p.text)
          .join(""),
      ).toBe(marked);
      expect(hasHidden(text)).toBe(text !== marked);
    }
  });

  it("leaves the joiner of an emoji sequence alone, and marks one anywhere else", () => {
    const family = "👨‍👩‍👧";
    expect(marks(family)).toEqual([]);
    expect(hasHidden(family)).toBe(false);
    expect(marks("👩️‍❤️‍👨")).toEqual([]);
    expect(marks("a‍b")).toEqual(["⟨U+200D⟩"]);
    expect(marks("👨‍b")).toEqual(["⟨U+200D⟩"]);
    expect(marks("a‍👩")).toEqual(["⟨U+200D⟩"]);
    expect(hasHidden("a‍b")).toBe(true);
  });
});
