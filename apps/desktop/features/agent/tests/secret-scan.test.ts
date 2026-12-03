// Finding secrets in a message before it is sent (ADR 2026-12-02, addendum 3, point 5). The shapes
// and the vectors are `shared/secret-patterns.json`; this runs every vector and pins the rules
// the file describes: which patterns, how code blocks are treated, what is never a match.
import { describe, expect, it } from "vite-plus/test";
import patterns from "@shared/secret-patterns.json";
import {
  bitsPerChar,
  findSecrets,
  removeMatch,
  withoutCode,
} from "@features/agent/web/lib/secret-scan";

describe("the shared vectors", () => {
  for (const v of patterns.vectors.match) {
    it(`finds ${v.id} in ${JSON.stringify(v.text.slice(0, 40))}`, () => {
      expect(findSecrets(v.text).map((m) => m.id)).toContain(v.id);
    });
  }
  for (const v of patterns.vectors.noMatch) {
    it(`finds nothing in ${JSON.stringify(v.text.slice(0, 40))} (${v.why})`, () => {
      expect(findSecrets(v.text)).toEqual([]);
    });
  }

  it("covers every pattern the file declares, and the high-entropy rule", () => {
    const covered = new Set(patterns.vectors.match.map((v) => v.id));
    for (const p of patterns.patterns) expect(covered.has(p.id), p.id).toBe(true);
    expect(covered.has(patterns.entropy.id)).toBe(true);
  });

  it("has a vector that matches every prefix the decision lists", () => {
    const found = patterns.vectors.match.flatMap((v) => findSecrets(v.text).map((m) => m.value));
    for (const prefix of [
      "ghp_",
      "github_pat_",
      "xoxb-",
      "xoxp-",
      "sk-ant-",
      "sk-proj-",
      "sk-E",
      "AKIA",
      "ATATT",
      "glpat-",
      "-----BEGIN RSA PRIVATE KEY-----",
    ])
      expect(
        found.some((v) => v.startsWith(prefix)),
        prefix,
      ).toBe(true);
  });
});

describe("what a match carries", () => {
  it("is the token's span, label and a suggested env name, in order of position", () => {
    const token = "ghp_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE1";
    const text = `use ${token} and AKIAIOSFODNN7EXAMPLE`;
    const found = findSecrets(text);
    expect(found.map((m) => [m.id, m.label, m.suggestedName])).toEqual([
      ["github-token", "GitHub token", "GITHUB_TOKEN"],
      ["aws-access-key", "AWS access key", "AWS_ACCESS_KEY_ID"],
    ]);
    expect(text.slice(found[0]!.start, found[0]!.end)).toBe(token);
    expect(found[0]!.value).toBe(token);
  });

  it("takes a whole private key block when it is all there", () => {
    const block = "-----BEGIN RSA PRIVATE KEY-----\nMIIEexample\n-----END RSA PRIVATE KEY-----";
    const [m] = findSecrets(`here:\n${block}\nthanks`);
    expect(m!.value).toBe(block);
  });

  it("holds a private key cut off before its END line but does not offer to save it", () => {
    const whole = "-----BEGIN RSA PRIVATE KEY-----\nMIIEexample\n-----END RSA PRIVATE KEY-----";
    expect(findSecrets(whole)[0]!.savable).toBe(true);
    const cut = findSecrets("-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk");
    expect(cut).toHaveLength(1);
    expect(cut[0]!.id).toBe("private-key");
    expect(cut[0]!.savable).toBe(false);
    // every other match can be saved
    expect(findSecrets("ghp_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE1")[0]!.savable).toBe(true);
  });

  it("reports an overlapping pattern once", () => {
    // the generic rule would also see the body of a prefixed token
    const found = findSecrets("sk-proj-EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE-12");
    expect(found).toHaveLength(1);
    expect(found[0]!.id).toBe("openai-project-key");
  });
});

describe("how code blocks are treated", () => {
  const RANDOM = "Xk9fQ2mLp7ZrT4vB8nWc3YdH6gJsA1eU5oRi0Pq2";

  it("hides fenced and inline code from the entropy rule only, keeping offsets", () => {
    const text = `a \`${RANDOM}\` b\n\`\`\`js\nconst k = "${RANDOM}";\n\`\`\`\nc`;
    const masked = withoutCode(text);
    expect(masked).toHaveLength(text.length);
    expect(masked).not.toContain(RANDOM);
    expect(masked.startsWith("a ")).toBe(true);
    expect(masked.endsWith("\nc")).toBe(true);
    expect(masked.split("\n")).toHaveLength(text.split("\n").length);
  });

  it("a random-looking word in code is not a secret, the same word in prose is", () => {
    expect(findSecrets(`hash \`${RANDOM}\``)).toEqual([]);
    expect(findSecrets(`\`\`\`\n${RANDOM}\n\`\`\``)).toEqual([]);
    expect(findSecrets(`~~~\n${RANDOM}\n~~~`)).toEqual([]);
    expect(findSecrets(`password: ${RANDOM}`).map((m) => m.id)).toEqual(["high-entropy"]);
  });

  it("a prefixed token counts everywhere, code included: a real token pasted in a curl line is one", () => {
    const token = "ghp_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE1";
    for (const text of [`\`${token}\``, `\`\`\`\ncurl -H "Authorization: Bearer ${token}"\n\`\`\``])
      expect(findSecrets(text).map((m) => m.id)).toEqual(["github-token"]);
  });

  it("code after a closed block is prose again", () => {
    const text = `\`\`\`\nx\n\`\`\`\nkey ${RANDOM}`;
    expect(findSecrets(text).map((m) => m.id)).toEqual(["high-entropy"]);
  });
});

describe("the high-entropy rule", () => {
  it("measures bits per character", () => {
    expect(bitsPerChar("")).toBe(0);
    expect(bitsPerChar("aaaa")).toBe(0);
    expect(bitsPerChar("abab")).toBeCloseTo(1, 5);
    expect(bitsPerChar("abcdefgh")).toBeCloseTo(3, 5);
  });

  it("needs the length, a digit and a letter, and the entropy", () => {
    // 31 random characters: one short
    expect(findSecrets("Xk9fQ2mLp7ZrT4vB8nWc3YdH6gJsA1e")).toEqual([]);
    // long and random but letters only
    expect(findSecrets("XkfQmLpZrTvBnWcYdHgJsAeUoRiPqXkfQmLpZrTvB")).toEqual([]);
    // digits and letters but a repeated pattern
    expect(findSecrets("a1".repeat(24))).toEqual([]);
    expect(findSecrets("Xk9fQ2mLp7ZrT4vB8nWc3YdH6gJsA1eU").map((m) => m.id)).toEqual([
      "high-entropy",
    ]);
  });

  it("is never a hash of any length, a uuid or an id right after a slash", () => {
    for (const text of [
      "0123456789abcdef0123456789abcdef",
      "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "123e4567-e89b-12d3-a456-426614174000",
      "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
      "https://x.test/Xk9fQ2mLp7ZrT4vB8nWc3YdH6gJsA1eU5oRi0Pq2",
    ])
      expect(findSecrets(text)).toEqual([]);
  });

  it("is not ordinary prose or code identifiers", () => {
    const prose = [
      "Please summarise the meeting notes from last Tuesday and list the three open questions.",
      "The function getUserPreferencesFromLocalStorageAndFallbackToDefaults2 is too long.",
      "git commit -m 'fix: the thing' && git push origin main",
      "Cmd+Shift+A opens the agent; see docs/keyboard-shortcuts.md for the others.",
    ];
    for (const text of prose) expect(findSecrets(text), text).toEqual([]);
  });
});

describe("removeMatch", () => {
  it("takes the token out with the space it leaves and touches nothing else", () => {
    const text = "my token ghp_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE1 is here\n  indented  twice";
    const [m] = findSecrets(text);
    expect(removeMatch(text, m!)).toBe("my token is here\n  indented  twice");
  });

  it("handles the start and the end of the message and a token alone", () => {
    const token = "AKIAIOSFODNN7EXAMPLE";
    for (const [text, want] of [
      [token, ""],
      [`${token} first`, "first"],
      [`last ${token}`, "last"],
      [`a\n${token}\nb`, "a\n\nb"],
    ] as const) {
      const [m] = findSecrets(text);
      expect(removeMatch(text, m!), text).toBe(want);
    }
  });
});
