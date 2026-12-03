// What a skill tool answers, read by the card from its marker line (`web/lib/outcome.ts`): the same
// vectors the Rust renderer is held to (`rust/outcome.rs`), so the two ends cannot drift.
import { describe, expect, it } from "vite-plus/test";
import vectors from "@shared/skill-outcome-vectors.json";
import { parseOutcome, scopeOf } from "../web/lib/outcome";

describe("the outcome of a skill tool", () => {
  it.each(vectors.cases.map((c) => [c.name, c] as const))("%s", (_name, c) => {
    expect(parseOutcome(c.text)).toEqual(c.outcome);
  });

  it("reads the last marker line only, and nothing from prose or a broken line", () => {
    expect(parseOutcome("Created skill x in vault (.agents/skills/x/).")).toBeNull();
    expect(parseOutcome("writer-skill {not json")).toBeNull();
    expect(
      parseOutcome('writer-skill {"status":"nope","tool":"t","name":"n","place":"p"}'),
    ).toBeNull();
    const first = '{"status":"review","tool":"skill_create","name":"a","place":"vault"}';
    const last = '{"status":"written","tool":"skill_create","name":"b","place":"vault"}';
    expect(parseOutcome(`x\nwriter-skill ${first}\nwriter-skill ${last}`)?.name).toBe("b");
  });

  it("names the scope the switch takes for a place", () => {
    expect(scopeOf("vault")).toBe("vault");
    expect(scopeOf("Projects/A")).toBe("project");
  });
});
