// What the page shows: the groups, the scope tabs and the search, the badges and the one line each
// finding becomes. The rules themselves are Rust's (`skills_spec.rs`); the shared vectors give this
// file every code the validator can answer, so a new code cannot reach the page without a look.
import { describe, expect, it } from "vite-plus/test";
import vectors from "@shared/skills-spec-vectors.json";
import type { DiskSkill, Inventory, SkillRow } from "../web/ipc";
import { badges, groups, issues, switchState } from "../web/lib/rows";
import { askAgentPrompt } from "../web/lib/ask-agent";

const skill = (over: Partial<DiskSkill>): DiskSkill => ({
  name: "a",
  description: "",
  scope: "vault",
  path: ".agents/skills/a/SKILL.md",
  invoke: "a",
  shadows: [],
  dir: ".agents/skills/a",
  project: null,
  native: false,
  enabled: true,
  findings: [],
  secrets: [],
  hasScripts: true,
  agentMade: false,
  ...over,
});
const row = (over: Partial<DiskSkill>, owner: string | null = null): SkillRow => ({
  skill: skill(over),
  owner,
});

describe("findings", () => {
  it("every code of the shared vectors is shown by its severity: errors in the danger tone, hints grey", () => {
    for (const [code, severity] of Object.entries(vectors.severities)) {
      const lines = issues(
        row({
          findings: [
            { severity: severity as "error" | "hint", code, field: null, message: `m-${code}` },
          ],
        }),
      );
      const line = lines.find((l) => l.text.includes(`m-${code}`) || code === "no-script");
      expect(line, code).toBeDefined();
      expect(line!.tone, code).toBe(severity === "error" ? "error" : "hint");
      if (severity === "error") expect(line!.text.startsWith("Not loaded:")).toBe(true);
    }
  });

  it("an invalid skill's switch is off and cannot be turned on; a native one cannot be switched", () => {
    const bad = row({
      findings: [{ severity: "error", code: "name-chars", field: "name", message: "x" }],
    });
    expect(switchState(bad)).toEqual({ on: false, disabled: true });
    expect(switchState(row({}))).toEqual({ on: true, disabled: false });
    expect(switchState(row({ enabled: false }))).toEqual({ on: false, disabled: false });
    const native = row({ native: true });
    expect(switchState(native).disabled).toBe(true);
    const lines = issues(native);
    expect(lines).toEqual([expect.objectContaining({ tone: "warn", action: "move" })]);
  });

  it("a skill without a script gets the grey hint with its action", () => {
    const lines = issues(
      row({
        hasScripts: false,
        findings: [
          {
            severity: "hint",
            code: "no-script",
            field: null,
            message: "Instructions only: a script would make it repeatable.",
          },
        ],
      }),
    );
    expect(lines).toEqual([
      {
        tone: "hint",
        text: "Instructions only: a script would make it repeatable.",
        action: "ask-script",
      },
    ]);
  });
});

describe("groups", () => {
  const inv: Inventory = {
    projects: ["Projects/Sprints", "Projects/Book"],
    rows: [
      row({ name: "zeta", scope: "vault", dir: ".agents/skills/zeta" }),
      row({
        name: "jira",
        scope: "project",
        project: "Projects/Sprints",
        dir: "Projects/Sprints/.agents/skills/jira",
        secrets: ["JIRA_TOKEN"],
      }),
      row({ name: "g1", scope: "global", dir: "/h/.agents/skills/g1" }),
      row(
        { name: "writer-python", scope: "writer", native: true, dir: "/d/skills/writer-python" },
        "Python sandbox",
      ),
    ],
  };

  it("lists one group per project, then the vault, the home and Writer's own, with no project filter", () => {
    expect(groups(inv, "all", "").map((g) => g.id)).toEqual([
      "project:Projects/Sprints",
      "vault",
      "global",
      "writer",
    ]);
  });

  it("scope tabs narrow to the vault or the home; projects and Writer show under All only", () => {
    expect(groups(inv, "vault", "").map((g) => g.id)).toEqual(["vault"]);
    expect(groups(inv, "global", "").map((g) => g.id)).toEqual(["global"]);
  });

  it("search matches a name, a description or a secret's name", () => {
    expect(groups(inv, "all", "jira").flatMap((g) => g.rows.map((r) => r.skill.name))).toEqual([
      "jira",
    ]);
    expect(groups(inv, "all", "jira_token")).toHaveLength(1);
    expect(groups(inv, "all", "nothing")).toEqual([]);
  });

  it("badges: scripts, each secret by name, .claude, agent-made, the owning feature", () => {
    expect(badges(inv.rows[1]!).map((b) => b.text)).toEqual(["scripts", "JIRA_TOKEN"]);
    expect(
      badges(row({ native: true, hasScripts: false, agentMade: true })).map((b) => b.text),
    ).toEqual([".claude", "by agent"]);
    expect(badges(inv.rows[3]!).map((b) => b.text)).toEqual(["scripts", "Python sandbox"]);
  });
});

describe("the request the form asks the agent with", () => {
  it("is the form's content in words", () => {
    const prompt = askAgentPrompt({
      name: "n",
      description: "d",
      place: "vault",
      instructions: "",
      secrets: ["A_KEY"],
    });
    expect(prompt).toContain("in the vault");
    expect(prompt).toContain("A_KEY");
    expect(prompt).not.toContain("Notes on how");
  });
});
