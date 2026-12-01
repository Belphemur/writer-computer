// Sending never throws over an inline quote: a header that cannot be written again goes out as typed.
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@features/agent/web/lib/inline-quote", async (orig) => ({
  ...(await orig<typeof import("@features/agent/web/lib/inline-quote")>()),
  formatQuote: () => {
    throw new Error("cannot be written");
  },
}));

import { buildPrompt } from "@features/agent/web/lib/context-text";

describe("buildPrompt with a quote header that cannot be re-formatted", () => {
  it("keeps the block as typed", () => {
    const text = "> [from @Notes/a.md, lines 1-2]\n> x\ncomment";
    const prompt = buildPrompt({ text, refs: [], cwd: null });
    expect(prompt).toBe("> [from @Notes/a.md, lines 1-2]\n> x\n\ncomment");
  });
});
