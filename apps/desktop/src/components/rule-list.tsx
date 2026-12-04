import type { ReactNode } from "react";

/** The one outlined button of the agent's settings (rows, dialogs). */
export const BUTTON =
  "shrink-0 rounded-lg border border-[var(--line-subtle)] px-3 py-1.5 text-[13px] text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-subtle-strong)] disabled:opacity-50";

export type RuleRow = {
  key: string;
  /** The row's own marker (a data attribute value), when a test or style needs one. */
  marker?: string;
  /** The muted lead of the row: a kind, an action or a project. */
  label?: string;
  text: string;
};

/**
 * One list of saved permission rules with a Remove on each row: the rows `{key,label,text}`, an
 * empty state that is "Loading…" until `rows` arrives and the error when it could not be read.
 * `readOnly` hides Remove. Rules are never logged: they hold command text.
 */
export function RuleList({
  rows,
  error,
  onRemove,
  readOnly = false,
  rowAttribute,
  empty = "No saved rules.",
}: {
  rows: RuleRow[] | null;
  error: string | null;
  onRemove: (key: string) => void;
  readOnly?: boolean;
  /** The data attribute each row carries (`data-agent-rule` style), for tests. */
  rowAttribute: string;
  /** The empty state once `rows` has arrived. */
  empty?: string;
}): ReactNode {
  const list = rows ?? [];
  return (
    <>
      <div className="overflow-hidden rounded-xl border border-[var(--line-subtler)]">
        {list.length === 0 && (
          <div className="px-3 py-2.5 text-[13px] text-[var(--text-muted)]">
            {error ? `Could not read the rules: ${error}` : rows ? empty : "Loading…"}
          </div>
        )}
        {list.map((r, i) => (
          <div
            key={r.key}
            {...{ [rowAttribute]: r.marker ?? "" }}
            className={`flex items-center justify-between gap-3 px-3 py-2 ${
              i === 0 ? "" : "border-t border-[var(--line-subtler)]"
            }`}
          >
            <span className="min-w-0 flex-1 select-text break-all font-mono text-[12px] text-[var(--text-primary)]">
              {r.label && <span className="mr-2 text-[var(--text-muted)]">{r.label}</span>}
              {r.text}
            </span>
            {!readOnly && (
              <button type="button" className={BUTTON} onClick={() => onRemove(r.key)}>
                Remove
              </button>
            )}
          </div>
        ))}
      </div>
      {error && list.length > 0 && (
        <div role="alert" className="mt-1 text-[12px] text-[var(--danger)]">
          {error}
        </div>
      )}
    </>
  );
}
