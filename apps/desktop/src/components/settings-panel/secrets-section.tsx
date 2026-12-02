import { useEffect, useState } from "react";
import { detectPlatform } from "@/lib/platform";
import { confirmAction } from "@/lib/tauri";
import { secretStoreLabelForPlatform } from "@/lib/platform-labels";
import { useSecretsStore } from "@/stores/secrets-store";
import { BUTTON, ROW, SecretForm } from "./secret-form";

export function SecretsSection() {
  const { entries, consumers, status, error, actionError, busy } = useSecretsStore();
  const setAccess = useSecretsStore((s) => s.setAccess);
  const refresh = useSecretsStore((s) => s.refresh);
  const save = useSecretsStore((s) => s.save);
  const remove = useSecretsStore((s) => s.remove);
  const [editing, setEditing] = useState<string | null>(null);
  const store = secretStoreLabelForPlatform(detectPlatform());

  useEffect(() => {
    void refresh();
  }, [refresh]);

  async function onDelete(id: string) {
    const ok = await confirmAction(
      `Delete the secret "${id}"? Anything that uses it will no longer find a value.`,
      "Delete secret",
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
            entries.map(({ id, consumers: granted }, i) => (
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
                      </label>
                    ))}
                    <button
                      type="button"
                      className={BUTTON}
                      aria-label={`Replace value of ${id}`}
                      onClick={() => setEditing(editing === id ? null : id)}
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
                {editing === id && (
                  <div className="px-4 pb-3">
                    <SecretForm
                      busy={busy}
                      fixedName={id}
                      submitLabel="Save"
                      onCancel={() => setEditing(null)}
                      onSubmit={async (name, value) => {
                        const ok = await save(name, value);
                        if (ok) setEditing(null);
                        return ok;
                      }}
                    />
                  </div>
                )}
              </div>
            ))
          )}
        </div>
      )}
      <h2 className="mb-3 text-[13px] font-medium text-[var(--text-muted)]">Add a secret</h2>
      <SecretForm busy={busy} submitLabel="Add" onSubmit={save} />
    </section>
  );
}
