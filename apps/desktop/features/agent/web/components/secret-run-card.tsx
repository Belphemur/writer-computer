import { useState } from "react";
import { Key01Icon } from "@hugeicons/core-free-icons";
import { answerAgentSecretRun } from "@features/agent/web/hooks/agent-api";
import type { SecretRunView } from "@features/agent/web/lib/transcript";
import type { SecretRunAnswer } from "@features/agent/web/lib/events";
import { inputJson } from "@features/agent/web/lib/tool-kinds";
import { Ico } from "./agent-icon";
import { NEVER_SEES } from "./secret-card";
import { CodeBlock } from "./tool-row";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

/**
 * Writer's own approval of an online Python run that uses stored secrets, pinned above the
 * composer. It is decided in the app, so no permission mode of the agent skips it; the agent's
 * call waits until this is answered and is then repeated. It shows what will run, as the app
 * observed it (the script, the dependencies, the files) and the secret names, never a value.
 */
export function SecretRunCard({ run }: { run: SecretRunView }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  async function answer(kind: SecretRunAnswer) {
    setBusy(true);
    setProblem(null);
    const error = await answerAgentSecretRun(run.requestId, kind);
    setBusy(false);
    if (error) setProblem(error);
  }

  return (
    <div
      role="alert"
      data-agent-secret-run
      aria-label="Secrets for a run"
      className="rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-3 text-[13px] text-text-primary"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          void answer("deny");
        }
      }}
    >
      <div className="flex items-center gap-2 font-medium">
        <Ico icon={Key01Icon} size={15} className="text-[var(--agent-warn)]" />
        <span>
          Run uses{" "}
          {run.secrets.map((n, i) => (
            <span key={n}>
              {i > 0 && ", "}
              <code data-agent-secret-run-name>{n}</code>
            </span>
          ))}
        </span>
      </div>
      <div className="mt-2" data-agent-secret-run-input>
        <CodeBlock text={inputJson(run.input, "")} label="What will run" />
      </div>
      <p className="mt-2 text-[12.5px] font-medium" data-agent-secret-never-sees>
        {NEVER_SEES}
      </p>
      <p className="mt-1 text-[12px] text-text-muted" data-agent-secret-run-warning>
        The script can send it to any host.
      </p>
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("once")}
          className={BUTTON}
        >
          Allow once
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("always")}
          className={BUTTON}
        >
          Always allow
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer("deny")}
          className={BUTTON}
        >
          Deny
        </button>
      </div>
      {problem && (
        <p role="alert" className="mt-1 text-[12px] text-red-500" data-agent-secret-problem>
          {problem}
        </p>
      )}
    </div>
  );
}
