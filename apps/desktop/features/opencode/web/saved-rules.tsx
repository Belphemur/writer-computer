import { useCallback, useEffect, useState } from "react";
import { RuleList } from "@/components/rule-list";
import { removeSavedRule, savedRules, type SavedRules } from "./ipc";

const describe = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The "Always allow" rules saved in OpenCode for this vault's project, each with a Remove. While
 *  the project is not known yet the list is every project's: labelled "All projects", read-only. */
export function SavedRules() {
  const [reply, setReply] = useState<SavedRules | null>(null);
  const rules = reply?.rules ?? null;
  const readOnly = reply ? !reply.projectScoped : false;
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setReply(await savedRules());
      setError(null);
    } catch (e) {
      setError(describe(e));
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  async function remove(id: string) {
    try {
      await removeSavedRule(id);
      await load();
    } catch (e) {
      setError(describe(e));
    }
  }
  return (
    <section data-opencode-rules className="border-t border-[var(--line-subtler)] px-4 py-3.5">
      <h3 className="text-[13px] font-medium text-[var(--text-primary)]">
        Saved permission rules
        {readOnly && (
          <span
            data-opencode-rules-scope
            className="ml-2 text-[12px] font-normal text-[var(--text-muted)]"
          >
            All projects
          </span>
        )}
      </h3>
      <div className="mt-2">
        <RuleList
          rowAttribute="data-opencode-rule"
          rows={
            rules?.map((r) => ({ key: r.id, marker: r.id, label: r.action, text: r.resource })) ??
            null
          }
          error={error}
          readOnly={readOnly}
          onRemove={(id) => void remove(id)}
        />
      </div>
    </section>
  );
}
