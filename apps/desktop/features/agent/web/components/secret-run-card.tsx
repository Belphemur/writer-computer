import { AgentWaiting } from "@/components/agent-waiting";
import { useState } from "react";
import { Key01Icon } from "@hugeicons/core-free-icons";
import { answerAgentSecretRun } from "@features/agent/web/hooks/agent-api";
import type { SecretRunView } from "@features/agent/web/lib/transcript";
import {
  NEVER_SEES,
  SHELL_CHAT_NOTE,
  VAULT_WRITES_CARD_TITLE,
  approvedRows,
  isVaultRow,
} from "@/lib/secret-copy";
import { FolderGrants, useFolderModes } from "@/components/folder-grants";
import { SplitButton } from "@/components/split-button";
import type { SecretRunAnswer } from "@features/agent/web/lib/events";
import { inputJson } from "@features/agent/web/lib/tool-kinds";
import { Ico } from "./agent-icon";
import { CodeBlock } from "./code-block";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

/**
 * Writer's own approval of an online Python run, pinned above the composer: one that uses stored
 * secrets, or one that only uses the network. It is decided in the app, so no permission mode of
 * the agent skips it; the agent's call waits until this is answered and is then repeated. It shows
 * what will run, as the app observed it (the script, the dependencies, the files) and the secret
 * names, never a value. A run with no secret may be allowed for the project (Always allow), never
 * one with a secret, one that reads folders of the home folder (one row each, with its mode) or one
 * that came by the shell. A run with secrets has a split button: Allow
 * once, and in its dropdown Allow for this chat (this set of secrets, folders and network, any
 * code, until the chat ends; ADR 2026-12-02, addendum D7), on either route; so has a run with
 * folders.
 */
export function SecretRunCard({ run, waiting = false }: { run: SecretRunView; waiting?: boolean }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  // Read-only / Read and write per row; the answer carries what the user made stricter
  const modes = useFolderModes(run.folders);

  const withSecrets = run.secrets.length > 0;
  // the information rows (saved results, temp folder) are shown, never approved: no button changes
  const withFolders = approvedRows(run.folders).length > 0;
  // allowed once or for this chat: what names a secret or a folder is never allowed project-wide
  const guarded = withSecrets || withFolders;
  const canAlways = !guarded && !run.viaShell;

  async function answer(kind: SecretRunAnswer) {
    setBusy(true);
    setProblem(null);
    const error = await answerAgentSecretRun(
      run.requestId,
      kind,
      kind === "deny" ? [] : modes.readOnly,
    );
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
          {withSecrets ? (
            <>
              Run uses{" "}
              {run.secrets.map((n, i) => (
                <span key={n}>
                  {i > 0 && ", "}
                  <code data-agent-secret-run-name>{n}</code>
                </span>
              ))}
            </>
          ) : run.online ? (
            "Run uses the network"
          ) : run.folders.some((r) => isVaultRow(r) && modes.modeOf(r) === "readWrite") ? (
            VAULT_WRITES_CARD_TITLE
          ) : (
            "Run reads your folders"
          )}
        </span>
      </div>
      {waiting && <AgentWaiting />}
      <div className="mt-2" data-agent-secret-run-input>
        <CodeBlock text={inputJson(run.input, "")} label="What will run" />
      </div>
      {run.folders.length > 0 && (
        <div className="mt-2" data-agent-secret-run-folders>
          <FolderGrants folders={run.folders} modes={modes} />
        </div>
      )}
      {withSecrets && (
        <p className="mt-2 text-[12.5px] font-medium" data-agent-secret-never-sees>
          {NEVER_SEES}
        </p>
      )}
      {run.online && (
        <p className="mt-1 text-[12px] text-text-muted" data-agent-secret-run-warning>
          {withSecrets
            ? "The script can send it to any host."
            : "The script can send the files it reads to any host."}
        </p>
      )}
      {guarded && (
        <p className="mt-0.5 text-[12px] text-text-muted" data-agent-secret-run-skill>
          To allow this every time, make it a skill.
        </p>
      )}
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        {guarded ? (
          <SplitButton
            data-agent-secret-run-split
            label="Allow once"
            onClick={() => void answer("once")}
            menuLabel="More ways to allow"
            disabled={busy}
            className={BUTTON}
            items={[
              {
                label: "Allow for this chat",
                onSelect: () => void answer("for-chat"),
                note: run.viaShell ? SHELL_CHAT_NOTE : undefined,
              },
            ]}
          />
        ) : (
          <button
            type="button"
            disabled={busy}
            onClick={() => void answer("once")}
            className={BUTTON}
          >
            Allow once
          </button>
        )}
        {canAlways && (
          <button
            type="button"
            disabled={busy}
            onClick={() => void answer("always")}
            className={BUTTON}
          >
            Always allow
          </button>
        )}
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
