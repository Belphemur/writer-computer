import { useState } from "react";
import { MODE_WORDS } from "@/lib/secret-copy";
import { revokeAgentChatAllow } from "@features/agent/web/hooks/agent-api";
import type { ChatAllowance } from "@features/agent/web/lib/events";

/**
 * One quiet line for an "Allow for this chat" of a run's secrets and folders, or of a skill's script runs (ADR 2026-12-09; ADR 2026-12-02,
 * addendum D7; ADR 2026-12-04): the names and the folders, and Stop, which ends it so the next run
 * that names them asks again.
 */
export function ChatAllowanceLine({ allowance }: { allowance: ChatAllowance }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  return (
    <div
      data-agent-chat-allowance
      className="flex flex-wrap items-center gap-x-2 px-1 text-[12px] text-text-muted"
    >
      <span className="min-w-0 flex-1 break-words">
        {allowance.shell != null ? (
          <code data-agent-allowance-shell>{allowance.shell}</code>
        ) : (
          <>
            {allowance.skill != null && (
              <>
                <code data-agent-allowance-skill>{allowance.skill}</code>
                {": "}
              </>
            )}
            {allowance.secrets.map((n, i) => (
              <span key={n}>
                {i > 0 && ", "}
                <code>{n}</code>
              </span>
            ))}
            {allowance.folders.map((f, i) => (
              <span key={`${f.folder}\u0000${f.mode}`}>
                {(i > 0 || allowance.secrets.length > 0) && ", "}
                <code>{f.folder}</code>
                {f.mode === "readWrite" && ` (${MODE_WORDS.readWrite})`}
              </span>
            ))}
          </>
        )}{" "}
        allowed for this chat
      </span>
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          setProblem(null);
          const error = await revokeAgentChatAllow(allowance.id);
          setBusy(false);
          if (error) setProblem(error);
        }}
        className="rounded px-1.5 py-0.5 text-[11px] font-medium text-text-secondary hover:bg-[var(--surface-selected)] hover:text-text-primary disabled:opacity-50"
      >
        Stop
      </button>
      {problem && (
        <p
          role="alert"
          className="basis-full text-[11.5px] text-red-500"
          data-agent-allowance-problem
        >
          {problem}
        </p>
      )}
    </div>
  );
}
