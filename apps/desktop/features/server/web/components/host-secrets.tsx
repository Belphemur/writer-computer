// The secrets the agent of one server may use (SPECs/server-mode-spec.md §6.8), under its row: the
// names, never a value. A value is typed in the secret-entry window, as in Settings > Secrets, and
// goes from there to the server; this page never holds one.
import { useCallback, useEffect, useState } from "react";
import { AddSecret } from "@/components/settings-panel/add-secret";
import { useSecretEntryDone } from "@/hooks/use-secret-entry-done";
import { newestQuestion } from "@/lib/newest";
import { agentSecretNameProblem, secretErrorText } from "@/lib/secrets-client";
import { confirmAction } from "@/lib/tauri";
import * as ipc from "../ipc";
import { NEXT_TOKEN_SECRET } from "../lib/git-state";
import { LINK, MUTED } from "../lib/ui";

/** The secret-entry window for many secrets at once: this computer's, or an exported file's. */
const FOR_MANY = [
  { id: "send", label: "Send secrets…", open: (id: string) => ipc.secretsSendOpen(id) },
  { id: "import", label: "Import file…", open: (id: string) => ipc.secretsImportOpen(id) },
] as const;

/** Off until the maintainer says which projects a name added here is granted to: the server refuses
 *  a name that no chat and no feature asked for. The question is in TODOS.md, Up Next: "Server mode,
 *  open question for you (blocks "Add" on a server's Secrets page)". */
const ADDING_A_NAME_IS_DECIDED: boolean = false;

export function HostSecrets({ host }: { host: ipc.HostRecord }) {
  const [secrets, setSecrets] = useState<readonly ipc.ListedSecret[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** What the entry window is being opened for: a secret, about which the server is asked first, or
   *  the label of a button of `FOR_MANY`. */
  const [opening, setOpening] = useState<string | null>(null);
  /** The secret being removed. */
  const [removing, setRemoving] = useState<string | null>(null);
  const [newestLoad] = useState(() => newestQuestion());

  const load = useCallback(async () => {
    const isNewest = newestLoad();
    try {
      const listed = await ipc.secretsList(host.id);
      if (!isNewest()) return;
      // (one that waits for its check is entered in the Git step)
      setSecrets(listed.filter((s) => s.set || s.name !== NEXT_TOKEN_SECRET));
      setLoadError(null);
    } catch (e) {
      if (isNewest()) setLoadError(secretErrorText(e));
    }
  }, [host.id, newestLoad]);

  useEffect(() => {
    void load();
    return () => void newestLoad();
  }, [load, newestLoad]);
  useSecretEntryDone(load);

  const openWindow = async (what: string, open: () => Promise<unknown>) => {
    setError(null);
    setOpening(what);
    try {
      await open();
      return true;
    } catch (e) {
      setError(secretErrorText(e));
      return false;
    } finally {
      setOpening(null);
    }
  };
  const enter = (name: string) => openWindow(name, () => ipc.secretEnter(host.id, name));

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
      await ipc.secretsDelete(host.id, name);
    } catch (e) {
      setError(secretErrorText(e));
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
          {secrets.map(({ name, set }) => (
            <li
              key={name}
              className="flex items-center justify-between gap-3 text-[13px]"
              data-server-secret={name}
            >
              <span className="min-w-0 truncate font-mono text-[var(--text-primary)]">{name}</span>
              <span className="flex shrink-0 items-center gap-3">
                <span className={MUTED} data-server-secret-state>
                  {set ? "Set" : "Not set"}
                </span>
                <button
                  type="button"
                  className={LINK}
                  disabled={opening !== null}
                  aria-label={`${set ? "Replace" : "Set"} ${name}`}
                  onClick={() => void enter(name)}
                >
                  {opening === name ? "Opening…" : set ? "Replace…" : "Set…"}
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
      <div className="flex gap-3">
        {FOR_MANY.map(({ id, label, open }) => (
          <button
            key={id}
            type="button"
            className={LINK}
            disabled={opening !== null}
            data-server-secrets-open={id}
            onClick={() => void openWindow(label, () => open(host.id))}
          >
            {opening === label ? "Opening…" : label}
          </button>
        ))}
      </div>
      {ADDING_A_NAME_IS_DECIDED && (
        <AddSecret
          busy={opening !== null}
          placeholder="JIRA_TOKEN"
          problemOf={agentSecretNameProblem}
          onEnter={enter}
        />
      )}
    </div>
  );
}
