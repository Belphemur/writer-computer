import { useEffect, useState } from "react";
import { migrationText, skillsMigration } from "@/lib/managed-skills";
import { callAgent, type AgentResult } from "./ipc";

// Settings > Agent > Skills: Writer's skills load in every chat from its own bundle. Two quiet
// lines: what the one-time vault cleanup removed (only when it removed something), and each vault
// or global skill a bundled one stands for ("shadowed by Writer's skill"). Names and counts only.

type Skills = AgentResult<"agent_list_skills">;

export function AgentSkills({ backendId }: { backendId: string }) {
  const [removed, setRemoved] = useState<number | null>(null);
  const [skills, setSkills] = useState<Skills>([]);
  useEffect(() => {
    let live = true;
    skillsMigration()
      .then((n) => live && setRemoved(n))
      .catch(() => live && setRemoved(null));
    return () => {
      live = false;
    };
  }, []);
  useEffect(() => {
    let live = true;
    callAgent("agent_list_skills", { projectPath: null, backend: backendId })
      .then((list) => live && setSkills(list))
      .catch(() => live && setSkills([]));
    return () => {
      live = false;
    };
  }, [backendId]);
  const shadowed = skills.flatMap((s) => (s.scope === "writer" ? s.shadows : []));
  if (!removed && shadowed.length === 0) return null;
  return (
    <div data-agent-skills className="mt-8 text-[13px] text-[var(--text-muted)]">
      {!!removed && <p data-agent-skills-migrated>{migrationText(removed)}.</p>}
      {shadowed.length > 0 && (
        <ul data-agent-skills-shadowed className="mt-2 space-y-1">
          {shadowed.map((path) => (
            <li key={path}>
              <span className="font-mono">{path}</span> shadowed by Writer&apos;s skill
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
