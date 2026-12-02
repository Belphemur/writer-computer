import { useState } from "react";
import { Key01Icon } from "@hugeicons/core-free-icons";
import { answerAgentSecret } from "@features/agent/web/hooks/agent-api";
import type { SecretRequestView } from "@features/agent/web/lib/transcript";
import { Ico } from "./agent-icon";

/** Said on the card, in the tool's description and in the skill: the same promise each time. */
export const NEVER_SEES = "The agent never sees this value. Only Writer stores it.";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

/**
 * The agent asked the user to store a secret (`ask_user_for_secret`), pinned above the composer
 * like the permission card. The name is the request's own; the reason and hint are the agent's
 * words and are labelled so. The one password field is local state: the value goes straight to
 * the secrets store through `agent_answer_secret` and is never kept, echoed or put in the
 * transcript.
 */
export function SecretCard({ request }: { request: SecretRequestView }) {
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  async function answer(kind: "save" | "grant" | "not-now") {
    if (kind === "save" && !value) {
      setProblem("Enter a value.");
      return;
    }
    setBusy(true);
    setProblem(null);
    const error = await answerAgentSecret(
      request.requestId,
      kind,
      kind === "save" ? value : undefined,
    );
    setValue("");
    setBusy(false);
    if (error) setProblem(error);
  }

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
      <div className="flex items-center gap-2 font-medium">
        <Ico icon={Key01Icon} size={15} className="text-[var(--agent-warn)]" />
        <span>
          Add <code data-agent-secret-name>{request.name}</code>
        </span>
      </div>
      <p className="mt-1.5 break-words text-[12px] text-text-muted" data-agent-secret-reason>
        The agent says: {request.reason}
        {request.hint && <span className="block">Where to find it: {request.hint}</span>}
      </p>
      <p className="mt-2 text-[12.5px] font-medium" data-agent-secret-never-sees>
        {NEVER_SEES}
      </p>
      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
        <input
          type="password"
          value={value}
          placeholder={request.exists ? "New value" : "Value"}
          aria-label={`Value of ${request.name}`}
          autoComplete="off"
          spellCheck={false}
          onChange={(e) => setValue(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void answer("save");
            }
          }}
          className="h-8 w-56 rounded-lg border border-transparent bg-[var(--surface-input)] px-2.5 text-[13px] outline-none focus:border-[var(--focus-border)]"
        />
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("save")}
          className={BUTTON}
        >
          {request.exists ? "Replace" : "Save"}
        </button>
        {request.exists && (
          <button
            type="button"
            disabled={busy}
            onClick={() => void answer("grant")}
            className={BUTTON}
          >
            Grant
          </button>
        )}
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("not-now")}
          className={BUTTON}
        >
          Not now
        </button>
      </div>
      <p className="mt-1.5 text-[11px] text-text-muted">
        Stored in your system keychain and granted to the agent. Sent to the network only in online
        Python runs you approve.
      </p>
      {problem && (
        <p role="alert" className="mt-1 text-[12px] text-red-500" data-agent-secret-problem>
          {problem}
        </p>
      )}
    </div>
  );
}
