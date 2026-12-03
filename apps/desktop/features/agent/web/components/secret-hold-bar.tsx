import { Key01Icon } from "@hugeicons/core-free-icons";
import type { SecretMatch } from "@features/agent/web/lib/secret-scan";
import { Ico } from "./agent-icon";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

/** What the bar says the message holds: the kinds, never a value ("GitHub token"). */
export function describeMatches(matches: SecretMatch[]): string {
  const labels = [...new Set(matches.map((m) => m.label))];
  if (matches.length === 1) return `This looks like a ${labels[0]}.`;
  return `This holds ${matches.length} things that look like secrets (${labels.join(", ")}).`;
}

/**
 * The bar that holds a message back when it holds a token (ADR 2026-12-02, addendum 3, point 5).
 * Nothing is sent until the person chooses: Save as secret moves the first value into the
 * secret-entry window and takes it out of the message, Send anyway sends the message as written,
 * Edit goes back to it. It names the kind of token and shows no part of the value.
 */
export function SecretHoldBar({
  matches,
  onSave,
  onSendAnyway,
  onEdit,
}: {
  matches: SecretMatch[];
  onSave: () => void;
  onSendAnyway: () => void;
  onEdit: () => void;
}) {
  // "Save as secret" takes the first match it can (a private key without its END line it cannot)
  const canSave = matches.some((m) => m.savable);
  return (
    <div
      role="alert"
      data-agent-secret-hold
      className="mx-3 mb-2 -mt-1 rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-2.5 text-[12.5px] text-text-primary"
    >
      <div className="flex items-center gap-2 font-medium">
        <Ico icon={Key01Icon} size={14} className="text-[var(--agent-warn)]" />
        <span data-agent-secret-hold-text>{describeMatches(matches)}</span>
      </div>
      <p className="mt-1 text-[11.5px] text-text-muted">Nothing is sent until you choose.</p>
      <div className="mt-1.5 flex flex-wrap gap-1.5">
        {canSave ? (
          <button type="button" className={BUTTON} onClick={onSave}>
            Save as secret
          </button>
        ) : (
          <span data-agent-secret-hold-cut className="px-1 py-1 text-[11.5px] text-text-muted">
            The key is cut off. Paste all of it to save it.
          </span>
        )}
        <button type="button" className={BUTTON} onClick={onSendAnyway}>
          Send anyway
        </button>
        <button type="button" className={BUTTON} onClick={onEdit}>
          Edit
        </button>
      </div>
    </div>
  );
}
