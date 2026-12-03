// What Settings > Skills shows, as pure functions over the rows the inventory command answers: the
// groups (one per project, then the vault, the home, Writer's own), the scope tabs and the search,
// the badges and the one line each finding becomes. No rule of the format is here: findings come
// from the Rust validator (`skills_spec.rs`), and this file only decides how they look.
import type { Finding, Inventory, SkillRow } from "../ipc";

export type Scope = "all" | "vault" | "global";

export interface Group {
  /** Stable key. */
  id: string;
  /** The heading: a project's folder, `Vault`, `Global`, `Writer`. */
  title: string;
  /** Where its skills are kept, shown beside the heading. */
  where: string;
  rows: SkillRow[];
}

const byName = (a: SkillRow, b: SkillRow) =>
  a.skill.name.localeCompare(b.skill.name) || a.skill.dir.localeCompare(b.skill.dir);

function matches(row: SkillRow, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return (
    row.skill.name.toLowerCase().includes(q) ||
    row.skill.description.toLowerCase().includes(q) ||
    row.skill.secrets.some((s) => s.toLowerCase().includes(q))
  );
}

/** Project skills show under All only (one group each); Vault and Global narrow to their own. */
export function groups(inv: Inventory, scope: Scope, query: string): Group[] {
  const rows = inv.rows.filter((r) => matches(r, query));
  const out: Group[] = [];
  if (scope === "all") {
    for (const project of inv.projects) {
      const own = rows.filter((r) => r.skill.scope === "project" && r.skill.project === project);
      if (own.length > 0) {
        out.push({
          id: `project:${project}`,
          title: project,
          where: ".agents/skills",
          rows: own.sort(byName),
        });
      }
    }
  }
  const place = (s: SkillRow["skill"]["scope"], title: string, where: string, id: string) => {
    const own = rows.filter((r) => r.skill.scope === s);
    if (own.length > 0) out.push({ id, title, where, rows: own.sort(byName) });
  };
  if (scope !== "global") place("vault", "Vault", ".agents/skills · .claude/skills", "vault");
  if (scope !== "vault") place("global", "Global", "~/.agents/skills · ~/.claude/skills", "global");
  if (scope === "all") place("writer", "Writer", "from features", "writer");
  return out;
}

export function hasAny(inv: Inventory): boolean {
  return inv.rows.some((r) => r.skill.scope !== "writer");
}

export type Tone = "error" | "hint" | "warn";

export interface Issue {
  tone: Tone;
  text: string;
  /** What the link in the line does. */
  action?: "move" | "ask-script";
}

/** The lines under a row: its findings (errors first, in the danger colour; hints in grey), and
 *  for a `.claude/skills` skill the line that its switch cannot stop Claude. */
export function issues(row: SkillRow): Issue[] {
  const s = row.skill;
  const out: Issue[] = [];
  const errors = s.findings.filter((f) => f.severity === "error");
  for (const f of errors) {
    out.push({ tone: "error", text: `Not loaded: ${f.message}` });
  }
  if (s.native && s.scope !== "writer") {
    out.push({
      tone: "warn",
      text: "Claude loads .claude/skills itself, so the switch cannot stop it.",
      action: "move",
    });
  }
  for (const f of s.findings.filter((f) => f.severity === "hint")) {
    out.push({
      tone: "hint",
      text: f.message,
      action: f.code === "no-script" ? "ask-script" : undefined,
    });
  }
  return out;
}

export function hasError(findings: readonly Finding[]): boolean {
  return findings.some((f) => f.severity === "error");
}

/** The pills after a name: scripts, each secret by name, `.claude`, agent-made. */
export function badges(row: SkillRow): { text: string; accent?: boolean }[] {
  const s = row.skill;
  const out: { text: string; accent?: boolean }[] = [];
  if (s.hasScripts) out.push({ text: "scripts", accent: true });
  for (const secret of s.secrets) out.push({ text: secret });
  if (s.native && s.scope !== "writer") out.push({ text: ".claude" });
  if (s.agentMade) out.push({ text: "by agent" });
  if (row.owner) out.push({ text: row.owner });
  return out;
}

/** A switch is live for a skill of Writer's storage that has no error; a native skill has none. */
export function switchState(row: SkillRow): { on: boolean; disabled: boolean } {
  const s = row.skill;
  return { on: s.enabled && !hasError(s.findings), disabled: s.native || hasError(s.findings) };
}
