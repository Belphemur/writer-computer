// The chat note's frontmatter quotes the same YAML reserved words as the Rust patcher: both are
// pinned by `shared/yaml-text-vectors.json` (`reserved`).
import { describe, expect, test } from "vite-plus/test";
import vectors from "@shared/yaml-text-vectors.json";
import { RESERVED } from "@features/agent/web/lib/chat-note";

type Case = { text: string; reserved?: boolean };

describe("chat-note RESERVED", () => {
  test.each(vectors.cases as Case[])("%j", ({ text, reserved }) => {
    expect(RESERVED.test(text)).toBe(reserved === true);
  });
});
