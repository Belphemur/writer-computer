// A server's Git under its row in Settings > Server: one line, and the keys the user still has to
// delete on a forge. Everything that changes it is in the dialog's Git step.
import * as ipc from "../ipc";
import { openExternal } from "@/lib/link-activation";
import { gitLine, type GitLine } from "../lib/git-state";
import { LINK, MUTED } from "../lib/ui";
import { useServerGit } from "../hooks/use-server-git";

const TONE = {
  muted: "text-[var(--text-muted)]",
  warning: "text-[var(--warning)]",
  danger: "text-[var(--danger)]",
} as const;

export function GitLineText({ line, prefix = "" }: { line: GitLine; prefix?: string }) {
  return (
    <div role="status" className={`text-[12px] ${TONE[line.tone]}`} data-server-git-line>
      <p>
        {prefix}
        {line.text}
      </p>
      {line.more && (
        <p className="text-[var(--text-muted)]" data-selectable>
          {line.more}
        </p>
      )}
    </div>
  );
}

/** `reread`: another number asks the server again. */
export function GitRow({ host, reread }: { host: ipc.HostRecord; reread: number }) {
  const { view, error, job, run } = useServerGit(host.id, reread);
  // a server that does not answer says so in its own row
  if (!view) return null;
  const { remote, auth } = view.status;
  const line = gitLine(view);
  return (
    <div
      className="flex items-center justify-between gap-4 border-t border-[var(--line-subtler)] px-4 py-2"
      data-server-git={host.id}
    >
      <div className="min-w-0">
        <GitLineText line={line} prefix="Git: " />
        {error && (
          <p role="alert" className="text-[12px]">
            {error}
          </p>
        )}
      </div>
      {remote && auth && (
        <button
          type="button"
          className={`shrink-0 ${LINK}`}
          disabled={job !== null || view.status.syncing}
          data-server-git-sync={host.id}
          onClick={() => void run("sync", () => ipc.gitSync(host.id))}
        >
          Sync now
        </button>
      )}
    </div>
  );
}

/** The deploy keys that are still on a forge and of no use. */
export function KeysLeft({
  keys,
  onDismiss,
}: {
  keys: readonly ipc.KeyLeft[];
  onDismiss: () => void;
}) {
  if (keys.length === 0) return null;
  return (
    <div className="space-y-1" role="status" data-server-keys-left>
      {keys.map(({ line, page }) => (
        <div key={line} className="flex items-center justify-between gap-3">
          <p className={MUTED}>{line}</p>
          {page && (
            <button
              type="button"
              className={`shrink-0 ${LINK}`}
              onClick={() => void openExternal(page)}
            >
              Open deploy keys
            </button>
          )}
        </div>
      ))}
      <button type="button" className={LINK} onClick={onDismiss}>
        Dismiss
      </button>
    </div>
  );
}
