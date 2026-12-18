import { useEffect, useState } from "react";
import { detectPlatform } from "@/lib/platform";
import { confirmAction } from "@/lib/tauri";
import { secretStoreLabelForPlatform } from "@/lib/platform-labels";
import { onSecretEntryDone, useSecretsStore } from "@/stores/secrets-store";
import { isValidSettingsSecretName } from "@/lib/secrets-client";
import { BUTTON, ROW, INPUT } from "./secret-form";

/** The folder name of a project path: what the label and a title say, never the whole path. */
const folderOf = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** "Work only" or "3 projects only": where the agent may use a secret a chat granted. */
function scopeLabel(projects: readonly string[]): string {
  return projects.length === 1
    ? `${folderOf(projects[0]!)} only`
    : `${projects.length} projects only`;
}

/** The name of a new secret. Its value is typed in the secret-entry window, which opens from here:
 *  nothing in this page ever holds a value. */
function AddSecret({
  busy,
  onEnter,
}: {
  busy: boolean;
  onEnter: (name: string) => Promise<boolean>;
}) {
  const [name, setName] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  async function go() {
    if (!isValidSettingsSecretName(name)) {
      setProblem("Use lowercase letters, digits and dashes, or a name like JIRA_TOKEN.");
      return;
    }
    setProblem(null);
    if (await onEnter(name)) setName("");
  }
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <input
          type="text"
          value={name}
          placeholder="secret-name"
          aria-label="Secret name"
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void go();
          }}
          className={`${INPUT} w-48`}
        />
        <button type="button" className={BUTTON} disabled={busy} onClick={() => void go()}>
          Enter value…
        </button>
      </div>
      {problem && (
        <div role="alert" className="text-[13px] text-red-500">
          {problem}
        </div>
      )}
    </div>
  );
}

export function SecretsSection() {
  const { entries, consumers, status, error, actionError, busy } = useSecretsStore();
  const setAccess = useSecretsStore((s) => s.setAccess);
  const refresh = useSecretsStore((s) => s.refresh);
  const enter = useSecretsStore((s) => s.enter);
  const entered = useSecretsStore((s) => s.entered);
  const widenAgent = useSecretsStore((s) => s.widenAgent);
  const remove = useSecretsStore((s) => s.remove);
  const store = secretStoreLabelForPlatform(detectPlatform());

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // the entry window stored a value: read the list again (the window told only a name and a flag)
  useEffect(() => {
    let off: (() => void) | null = null;
    let gone = false;
    onSecretEntryDone(() => void entered()).then(
      (un) => (gone ? un() : (off = un)),
      () => {},
    );
    return () => {
      gone = true;
      off?.();
    };
  }, [entered]);

  async function onDelete(id: string) {
    const ok = await confirmAction(
      `Delete the secret "${id}"? Anything that uses it will no longer find a value.`,
      "Delete secret",
      `delete-secret:${id}`,
    );
    if (ok) await remove(id);
  }

  return (
    <section className="mb-10" data-secrets>
      <p className="mb-4 text-[13px] text-[var(--text-muted)]" data-secrets-keychain>
        Stored in your system {store.toLowerCase()}. Values are never shown.
      </p>
      {status === "error" && (
        <div
          role="alert"
          data-secrets-error
          className="mb-4 rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)] px-4 py-3 text-[13px] text-[var(--text-secondary)]"
        >
          Writer couldn't read the {store} — plugins that need API keys will run without them.
          <span className="mt-1 block text-[12px] text-[var(--text-muted)]">{error}</span>
          <button type="button" className={`${BUTTON} mt-2`} onClick={() => void refresh()}>
            Retry
          </button>
        </div>
      )}
      {actionError && (
        <div role="alert" className="mb-4 text-[13px] text-red-500">
          {actionError}
        </div>
      )}
      {status !== "error" && (
        <div className="mb-6 overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]">
          {status !== "ready" ? (
            <div className="px-4 py-3.5 text-[13px] text-[var(--text-muted)]">Loading…</div>
          ) : entries.length === 0 ? (
            <div data-secrets-empty className="px-4 py-3.5 text-[13px] text-[var(--text-muted)]">
              No secrets yet.
            </div>
          ) : (
            entries.map(({ id, consumers: granted, agentProjects }, i) => (
              <div
                key={id}
                data-secret={id}
                className={i === 0 ? undefined : "border-t border-[var(--line-subtler)]"}
              >
                <div className={ROW}>
                  <div className="min-w-0 flex-1 truncate font-mono text-[13px] text-[var(--text-primary)]">
                    {id}
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {consumers.map((c) => (
                      <label
                        key={c.id}
                        data-secret-consumer={c.id}
                        className="inline-flex items-center gap-1 text-[12px] text-[var(--text-secondary)]"
                      >
                        <input
                          type="checkbox"
                          checked={granted.includes(c.id)}
                          disabled={busy}
                          aria-label={`${c.label} can use ${id}`}
                          onChange={(e) => void setAccess(id, c.id, e.target.checked)}
                        />
                        {c.label}
                        {c.id === "agent" && granted.includes("agent") && agentProjects && (
                          <span
                            data-secret-agent-scope
                            title={agentProjects.map(folderOf).join(", ")}
                            className="text-[var(--text-muted)]"
                          >
                            ({scopeLabel(agentProjects)})
                          </span>
                        )}
                      </label>
                    ))}
                    {granted.includes("agent") && agentProjects && (
                      <button
                        type="button"
                        className={BUTTON}
                        disabled={busy}
                        aria-label={`Let the agent use ${id} in every project`}
                        onClick={() => void widenAgent(id)}
                      >
                        All projects
                      </button>
                    )}
                    <button
                      type="button"
                      className={BUTTON}
                      aria-label={`Replace value of ${id}`}
                      onClick={() => void enter(id)}
                    >
                      Replace
                    </button>
                    <button
                      type="button"
                      className={BUTTON}
                      disabled={busy}
                      aria-label={`Delete ${id}`}
                      onClick={() => void onDelete(id)}
                    >
                      Delete
                    </button>
                  </div>
                </div>
              </div>
            ))
          )}
        </div>
      )}
      <h2 className="mb-3 text-[13px] font-medium text-[var(--text-muted)]">Add a secret</h2>
      <AddSecret busy={busy} onEnter={enter} />
    </section>
  );
}
