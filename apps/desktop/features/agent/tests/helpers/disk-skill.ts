// A `DiskSkill` of the wire (`agent_list_skills`) from the few fields a menu test cares about: the
// rest is what a plain skill of Writer's storage has (on, valid, nothing special).
import type { DiskSkill } from "@features/agent/web/lib/events";

export type SkillFixture = Pick<
  DiskSkill,
  "name" | "invoke" | "description" | "scope" | "path" | "shadows"
> &
  Partial<DiskSkill>;

export const diskSkill = (s: SkillFixture): DiskSkill => ({
  dir: s.path.replace(/\/SKILL\.md$/, ""),
  project: null,
  native: s.path.includes(".claude/"),
  enabled: true,
  findings: [],
  heldBack: null,
  secrets: [],
  folders: [],
  hasScripts: true,
  agentMade: false,
  alsoInClaude: null,
  writable: false,
  linked: null,
  realDir: null,
  ...s,
});
