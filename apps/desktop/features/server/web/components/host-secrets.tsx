// The secrets the agent of one server may use (SPECs/server-mode-spec.md §6.8), under its row: the
// names, never a value. A value is typed in the secret-entry window, as in Settings > Secrets, and
// goes from there to the server; this page never holds one.
import { useCallback, useEffect, useState } from "react";
import { AddSecret } from "@/components/settings-panel/add-secret";
import { useSecretEntryDone } from "@/hooks/use-secret-entry-done";
import { newestQuestion } from "@/lib/newest";
import { agentSecretNameProblem } from "@/lib/secrets-client";
import { confirmAction } from "@/lib/tauri";
import * as ipc from "../ipc";
import { LINK, MUTED, message } from "../lib/ui";

export function HostSecrets({
  host,
  commands,
}: {
  host: ipc.HostRecord;
  commands: ipc.HostSecretCommands;
}) {
  const [secrets, setSecrets] = useState<readonly ipc.HostSecret[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** The secret being removed. */
  const [removing, setRemoving] = useState<string | null>(null);
  const [newestLoad] = useState(() => newestQuestion());

  const load = useCallback(async () => {
    const isNewest = newestLoad();
    try {
      const listed = await commands.list(host.id);
      if (!isNewest()) return;
      setSecrets(listed);
      setLoadError(null);
    } catch (e) {
      if (isNewest()) setLoadError(message(e));
    }
  }, [host.id, commands, newestLoad]);

  useEffect(() => {
    void load();
    return () => void newestLoad();
  }, [load, newestLoad]);
  useSecretEntryDone(load);

  const enter = async (name: string) => {
    setError(null);
    try {
      await commands.enter(host.id, name);
      return true;
    } catch (e) {
      setError(message(e));
      return false;
    }
  };

  const remove = async (name: string) => {
    const yes = await confirmAction(
      `Remove the secret "${name}" from ${host.name}?`,
      "Remove secret",
      `remove-server-secret:${host.id}:${name}`,
    );
    if (yes !== true) return;
    setError(null);
    setRemoving(name);
    try {
      await commands.remove(host.id, name);
    } catch (e) {
      setError(message(e));
    } finally {
      setRemoving(null);
      await load();
    }
  };

  const shownError = error ?? loadError;
  return (
    <div
      className="space-y-2 border-t border-[var(--line-subtler)] px-4 py-3"
      data-server-secrets-panel={host.id}
    >
      {shownError && (
        <p role="alert" className="text-[13px] text-[var(--danger)]" data-server-secrets-error>
          {shownError}
        </p>
      )}
      {secrets === null ? (
        !loadError && <p className={MUTED}>Loading…</p>
      ) : secrets.length === 0 ? (
        <p className={MUTED}>No secrets yet.</p>
      ) : (
        <ul className="space-y-1">
          {secrets.map(({ name, set, waiting }) => (
            <li
              key={name}
              className="flex items-center justify-between gap-3 text-[13px]"
              data-server-secret={name}
            >
              <span className="min-w-0 truncate font-mono text-[var(--text-primary)]">{name}</span>
              <span className="flex shrink-0 items-center gap-3">
                <span
                  className={waiting ? "text-[var(--warning)]" : MUTED}
                  data-server-secret-state
                >
                  {waiting ? "A chat is waiting" : set ? "Set" : "Not set"}
                </span>
                <button
                  type="button"
                  className={LINK}
                  aria-label={`${set ? "Replace" : "Set"} ${name}`}
                  onClick={() => void enter(name)}
                >
                  {set ? "Replace…" : "Set…"}
                </button>
                {set && (
                  <button
                    type="button"
                    className={LINK}
                    disabled={removing !== null}
                    aria-label={`Remove ${name}`}
                    onClick={() => void remove(name)}
                  >
                    {removing === name ? "Removing…" : "Remove"}
                  </button>
                )}
              </span>
            </li>
          ))}
        </ul>
      )}
      <AddSecret
        busy={false}
        placeholder="JIRA_TOKEN"
        problemOf={agentSecretNameProblem}
        onEnter={enter}
      />
    </div>
  );
}
