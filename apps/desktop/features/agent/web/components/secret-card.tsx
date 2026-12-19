import { useState } from "react";
import { Key01Icon } from "@hugeicons/core-free-icons";
import { answerAgentSecret, openAgentSecretEntry } from "@features/agent/web/hooks/agent-api";
import type { SecretRequestView } from "@features/agent/web/lib/transcript";
import { AgentWaiting } from "@/components/agent-waiting";
import { SecretRow } from "@/components/secret-row";
import { NEVER_SEES } from "@/lib/secret-copy";
import { Ico } from "./agent-icon";
import { PlainText } from "./plain-text";

export { NEVER_SEES };

/** The two warnings every request card carries (ADR 2026-12-02, addendum 3, point 3). */
export const WRITTEN_BY_AGENT =
  "Written by the agent. It may come from something it read; check the service and the address before you paste.";
export const TRUST_THE_SCRIPTS = "Only add a secret you'd trust the scripts you approve with.";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

/**
 * The agent asked the user to store secrets (`ask_user_for_secret`), pinned above the composer
 * like the permission card: one card, one row per secret (the shared `SecretRow` of the skill
 * card). A row shows the name (the request's own), the agent's reason and hint as plain text and
 * whether it is stored; the warnings are said once for the card. An update row (`update`: the
 * agent asks to replace a secret it is already granted in this project) offers Replace… only,
 * never Grant. The value is NOT typed here:
 * Save… and Replace… open the secret-entry window, a Writer window of its own that never loads
 * the plugin host, and the card learns the result from the request's events. No value is ever in
 * this webview. Not now and Don't ask again are for the whole card.
 */
export function SecretCard({
  request,
  waiting = false,
}: {
  request: SecretRequestView;
  waiting?: boolean;
}) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  async function run(f: () => Promise<string | null>) {
    setBusy(true);
    setProblem(null);
    const error = await f();
    setBusy(false);
    if (error) setProblem(error);
  }
  const answer = (kind: "grant" | "not-now" | "mute", name?: string) =>
    run(() => answerAgentSecret(request.requestId, kind, name));
  const updates = request.secrets.filter((r) => r.update).length;
  const heading =
    updates === 0
      ? request.secrets.length === 1
        ? "Add a secret"
        : "Add secrets"
      : updates === request.secrets.length
        ? request.secrets.length === 1
          ? "Update a secret"
          : "Update secrets"
        : "Add or update secrets";

  return (
    <div
      role="alert"
      data-agent-secret
      aria-label="Secret requested"
      className="rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-3 text-[13px] text-text-primary"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          void answer("not-now");
        }
      }}
    >
      <div className="mb-1.5 flex items-center gap-2 font-medium">
        <Ico icon={Key01Icon} size={15} className="text-[var(--agent-warn)]" />
        <span>{heading}</span>
      </div>
      {waiting && <AgentWaiting />}
      {request.secrets.map((row) => (
        <SecretRow
          key={row.name}
          name={row.name}
          stored={row.stored}
          disabled={busy}
          notStoredLabel={row.update ? "Stored" : row.exists ? "Stored, not granted" : "Not stored"}
          saveLabel={row.exists ? "Replace…" : "Save…"}
          saveAria={`${row.exists ? "Replace" : "Save"} ${row.name}`}
          onSave={() => void run(() => openAgentSecretEntry(request.requestId, row.name))}
          actions={
            row.exists &&
            !row.update && (
              <button
                type="button"
                disabled={busy}
                aria-label={`Grant ${row.name}`}
                onClick={() => void answer("grant", row.name)}
                className="rounded-md bg-[var(--surface-subtle)] px-2 py-0.5 font-medium text-[var(--text-primary)] disabled:opacity-50"
              >
                Grant
              </button>
            )
          }
          reason={
            <span data-agent-secret-reason>
              The agent says: <PlainText text={row.reason} />
              {row.hint && (
                <span className="block">
                  Where to find it: <PlainText text={row.hint} />
                </span>
              )}
            </span>
          }
        />
      ))}
      <p className="mt-1.5 text-[11.5px] text-text-muted" data-agent-secret-warning="agent">
        {WRITTEN_BY_AGENT}
      </p>
      <p className="mt-0.5 text-[11.5px] text-text-muted" data-agent-secret-warning="scripts">
        {TRUST_THE_SCRIPTS}
      </p>
      <p className="mt-2 text-[12.5px] font-medium" data-agent-secret-never-sees>
        {NEVER_SEES}
      </p>
      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("not-now")}
          className={BUTTON}
        >
          Not now
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("mute")}
          className={BUTTON}
        >
          Don't ask again in this chat
        </button>
      </div>
      <p className="mt-1.5 text-[11px] text-text-muted" data-agent-secret-where>
        You type the value in a separate Writer window. It is stored in your system keychain and
        granted to the agent in this project only. Sent to the network only in online Python runs
        you approve.
      </p>
      {problem && (
        <p role="alert" className="mt-1 text-[12px] text-red-500" data-agent-secret-problem>
          {problem}
        </p>
      )}
    </div>
  );
}
