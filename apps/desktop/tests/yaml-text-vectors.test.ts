// Text scalars as the Rust patcher writes them read back as the same text in the app's own YAML
// parser (`yaml`, default schema), pinned by `shared/yaml-text-vectors.json`.
import { describe, expect, test } from "vite-plus/test";
import { parse } from "yaml";
import vectors from "@shared/yaml-text-vectors.json";

type Case = { text: string; yaml: string };

describe("shared yaml-text vectors", () => {
  test.each(vectors.cases as Case[])("%j reads back as text", ({ text, yaml }) => {
    expect(parse(`k: ${yaml}`)).toEqual({ k: text });
    expect(parse(`k:\n  - ${yaml}`)).toEqual({ k: [text] });
  });
});
