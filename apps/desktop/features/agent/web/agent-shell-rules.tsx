import { useCallback, useEffect, useState } from "react";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { RuleList } from "@/components/rule-list";
import { callAgent } from "./ipc";

// Settings > Agent: Writer's own "Always allow" rules for shell commands, kept by Writer for both
// agents (never in Claude's settings or OpenCode's saved rules). The gate runs first, so a rule
// never lets through a command Writer denies or rewrites. Rules are never logged: they hold
// command text.

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

type Rule = { project: string; rule: string };

export function AgentShellRules() {
  const root = useWorkspaceRoot();
  const [rules, setRules] = useState<Rule[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setRules(await callAgent("agent_shell_rules", {}));
      setError(null);
    } catch (e) {
      setError(message(e));
    }
  }, []);
  useEffect(() => {
    if (root) void load();
  }, [root, load]);
  if (!root) return null;
  async function remove(r: Rule) {
    try {
      await callAgent("agent_remove_shell_rule", { project: r.project, rule: r.rule });
      await load();
    } catch (e) {
      setError(message(e));
    }
  }
  return (
    <section data-agent-shell-rules>
      <h2 className="mt-8 mb-3 text-[13px] font-medium text-[var(--text-muted)]">Shell rules</h2>
      <RuleList
        rowAttribute="data-agent-shell-rule"
        rows={
          rules?.map((r) => ({
            key: `${r.project}\0${r.rule}`,
            label: r.project || undefined,
            text: r.rule,
          })) ?? null
        }
        error={error}
        onRemove={(key) => {
          const r = (rules ?? []).find((x) => `${x.project}\0${x.rule}` === key);
          if (r) void remove(r);
        }}
      />
    </section>
  );
}
