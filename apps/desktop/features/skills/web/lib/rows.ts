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
  action?: "ask-script" | "remove-claude";
}

/** The line under a paired row. A switch here does not stop Claude loading its own `.claude`
 *  copy, and the line says so. The only place this wording lives. */
export const TWIN_LINES = {
  linked: "linked in .claude, Claude loads it",
  same: "also in .claude: same, Claude loads that copy",
  differs: "also in .claude: differs, Claude loads that copy",
} as const;

/** A skill folder as shown: a global one by its place under `~`, never an absolute home path. */
export function shownDir(s: SkillRow["skill"]): string {
  if (s.scope !== "global") return s.dir;
  return `~/${s.dir.split("/").slice(-3).join("/")}`;
}

/** What a confirmation before Delete says, for a skill that is a link, in a linked folder or has a
 *  `.claude` twin; `null` for a plain skill (Delete asks nothing there). */
export function deleteNote(row: SkillRow): string | null {
  const s = row.skill;
  const real = s.realDir ?? s.dir;
  if (s.linked === "folder") {
    return `${s.dir} is in a linked folder. Delete moves ${real} to the trash.`;
  }
  if (s.linked === "entry") {
    return `${s.dir} is a link to ${real}. Delete moves the link to the trash; ${real} stays.`;
  }
  const twin = s.alsoInClaude;
  if (!twin) return null;
  if (twin.relation !== "linked") {
    return `Delete moves ${s.dir} to the trash. The copy in .claude, ${twin.dir}, stays.`;
  }
  // one folder: where the link is says what else goes
  return twin.linked === "folder"
    ? `${s.dir} is also linked in .claude: .claude/skills is a link to this folder. Delete moves it to the trash, and the skill leaves .claude too.`
    : `${s.dir} is also linked in .claude. Delete moves it to the trash and removes the link ${twin.dir}.`;
}

/** The lines under a row: its findings (errors first, in the danger colour; hints in grey) and,
 *  for a skill that is also in `.claude/skills`, how the two relate. A `.claude` skill is read by
 *  Claude whatever the validator says, so its errors are not "not loaded". */
export function issues(row: SkillRow): Issue[] {
  const s = row.skill;
  const out: Issue[] = [];
  const mine = s.writable;
  for (const f of s.findings.filter((f) => f.severity === "error")) {
    out.push({
      tone: "error",
      text: !s.native ? `Not loaded: ${f.message}` : f.message,
    });
  }
  const twin = s.alsoInClaude;
  if (twin) {
    out.push({
      tone: twin.relation === "differs" ? "warn" : "hint",
      text: TWIN_LINES[twin.relation],
      action: twin.relation !== "linked" && s.scope !== "global" ? "remove-claude" : undefined,
    });
    // what is wrong in a copy that differs (the same copies have the row's own findings)
    for (const f of [...twin.findings].sort((a, b) =>
      a.severity === b.severity ? 0 : a.severity === "error" ? -1 : 1,
    )) {
      out.push({
        tone: f.severity === "error" ? "error" : "hint",
        text: `In .claude: ${f.message}`,
      });
    }
  }
  for (const f of s.findings.filter((f) => f.severity === "hint")) {
    out.push({
      tone: "hint",
      text: f.message,
      action: f.code === "no-script" && mine ? "ask-script" : undefined,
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

/** A switch is live for a skill of Writer's storage that has no error. */
export function switchState(row: SkillRow): { on: boolean; disabled: boolean } {
  const s = row.skill;
  return { on: s.enabled && !hasError(s.findings), disabled: hasError(s.findings) };
}

/** A `.claude/skills` skill is loaded by Claude itself: it has a label, not a switch. */
export function loadedByClaude(row: SkillRow): boolean {
  return row.skill.native && row.skill.scope !== "writer";
}

/** Moving a `.claude` skill to `.agents` is offered unless it is global (outside the vault). */
export function canMove(row: SkillRow): boolean {
  return loadedByClaude(row) && row.skill.scope !== "global";
}
