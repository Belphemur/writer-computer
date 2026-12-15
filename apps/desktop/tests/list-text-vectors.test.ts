// The one comma rule of a list given as text, pinned by the same vectors as the Rust patcher
// (`split_list_line` / `parse_tag_list` in `src-tauri/src/index/patch.rs`).
import { describe, expect, test } from "vite-plus/test";
import vectors from "@shared/list-text-vectors.json";
import { joinList, splitList, splitTags } from "../src/lib/property-conversion";

type Case = { text: string; items: string[] };

describe("shared list-text vectors", () => {
  test("the vectors are there", () => {
    expect(vectors.line.length).toBeGreaterThan(10);
    expect(vectors.tags.length).toBeGreaterThan(0);
  });

  test.each(vectors.line as Case[])("line %j", ({ text, items }) => {
    expect(splitList(text)).toEqual(items);
  });

  test.each(vectors.tags as Case[])("tags %j", ({ text, items }) => {
    expect(splitTags(text)).toEqual(items);
  });

  test.each(vectors.join as Case[])("join %j", ({ text, items }) => {
    expect(joinList(items)).toBe(text);
    expect(splitList(text)).toEqual(items);
  });

  test.each(vectors.line as Case[])("join then split %j", ({ items }) => {
    expect(splitList(joinList(items))).toEqual(items);
  });
});
