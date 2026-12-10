// A long note shaped like the ones that made fast scrolling jitter: headings,
// nested bullet lists with bold labels, footnote references and definitions,
// wikilinks, a few misspellings. `?scroll&lines=4000` mounts it.
const WORDS = (
  "the quick brown fox jumps over a lazy dog while writers draft notes about " +
  "planning budgets travel ideas reading lists and weekly reviews of the project"
).split(" ");

function sentence(seed: number, words: number): string {
  const out: string[] = [];
  for (let i = 0; i < words; i++) out.push(WORDS[(seed * 7 + i * 3) % WORDS.length]);
  if (seed % 11 === 0) out[2] = "recieve";
  if (seed % 17 === 0) out[4] = "definately";
  return out.join(" ");
}

export function syntheticNote(lines: number): string {
  const out: string[] = ["---", "tags: [perf]", "---", ""];
  let footnote = 0;
  const defs: string[] = [];
  let i = 0;
  while (out.length < lines) {
    out.push(`## Section ${i} with an idea`, "");
    for (let b = 0; b < 6; b++) {
      const ref = b % 2 === 0 ? `[^${++footnote}]` : "";
      out.push(`- **Label ${i}.${b}:** ${sentence(i + b, 9)}${ref} see [[Note ${i % 40}]]`);
      if (ref) defs.push(`[^${footnote}]: Source for point ${footnote}, ${sentence(footnote, 6)}.`);
      out.push(`  - ${sentence(i + b + 1, 12)} and **bold ${b}** with more text that wraps`);
      out.push(`    - ${sentence(i + b + 2, 7)} [[Other ${b}|alias]]`);
    }
    out.push("", `A paragraph about ${sentence(i, 25)}.`, "");
    i++;
  }
  return out.join("\n") + "\n\n" + defs.join("\n") + "\n";
}
