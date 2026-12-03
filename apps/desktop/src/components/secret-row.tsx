import type { ReactNode } from "react";

/**
 * One secret on a card: its name, whether it is stored, and "Save…" when it is not. The one row
 * of the agent's request card (one per secret asked for) and of a skill's review card ("Secrets
 * this skill declares"). It has no field for a value: Save… opens Writer's own entry window.
 * `reason` is the agent's own words, passed already rendered as plain text; `actions` are extra
 * buttons after Save… (the request card's Grant).
 */
export function SecretRow({
  name,
  stored,
  storedLabel = "Stored",
  saveLabel = "Save…",
  saveAria = `Save ${name}`,
  notStoredLabel = "Not stored",
  reason,
  actions,
  disabled = false,
  onSave,
}: {
  name: string;
  stored: boolean;
  storedLabel?: string;
  saveLabel?: string;
  saveAria?: string;
  notStoredLabel?: string;
  reason?: ReactNode;
  actions?: ReactNode;
  disabled?: boolean;
  onSave: () => void;
}) {
  return (
    <div data-secret-row={name} className="mb-1">
      <div className="flex items-center gap-2">
        <span className="w-40 shrink-0 font-mono text-[12px]">{name}</span>
        {stored ? (
          <span className="text-[11.5px] text-[var(--text-muted)]" data-secret-row-status="stored">
            {storedLabel}
          </span>
        ) : (
          <span
            className="flex flex-wrap items-center gap-2 text-[11.5px] text-[var(--text-muted)]"
            data-secret-row-status="open"
          >
            {notStoredLabel}
            <button
              type="button"
              aria-label={saveAria}
              disabled={disabled}
              onClick={onSave}
              className="rounded-md bg-[var(--surface-subtle)] px-2 py-0.5 font-medium text-[var(--text-primary)] disabled:opacity-50"
            >
              {saveLabel}
            </button>
            {actions}
          </span>
        )}
      </div>
      {reason && <div className="mt-0.5 text-[12px] text-[var(--text-muted)]">{reason}</div>}
    </div>
  );
}
