// A server's Git under its row in Settings > Server: one line, and the keys the user still has to
// delete on a forge. Everything that changes it is in the dialog's Git step.
import * as ipc from "../ipc";
import { openExternal } from "@/lib/link-activation";
import { gitLine, isBusy, type GitLine } from "../lib/git-state";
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

export function GitRow({ host }: { host: ipc.HostRecord }) {
  const { view, error, readError, job, keysLeft, run, read, dismiss } = useServerGit(host.id);
  if (!view && !readError) return null;
  const shownError = error ?? readError;
  return (
    <div
      className="space-y-2 border-t border-[var(--line-subtler)] px-4 py-2"
      data-server-git={host.id}
    >
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          {view && <GitLineText line={gitLine(view)} prefix="Git: " />}
          {shownError && (
            <p role="alert" className="text-[12px]">
              {view ? shownError : `Git: ${shownError}`}
            </p>
          )}
        </div>
        {readError ? (
          <button
            type="button"
            className={`shrink-0 ${LINK}`}
            data-server-git-reread={host.id}
            onClick={() => void read()}
          >
            Check again
          </button>
        ) : (
          view?.status.remote &&
          view.status.auth && (
            <button
              type="button"
              className={`shrink-0 ${LINK}`}
              disabled={job !== null || isBusy(view)}
              data-server-git-sync={host.id}
              onClick={() => void run("sync", () => ipc.gitSync(host.id))}
            >
              Sync now
            </button>
          )
        )}
      </div>
      <KeysLeft keys={keysLeft} onDismiss={dismiss} />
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
      {keys.map(({ line, page, public: key }) => (
        <div key={key} className="flex items-center justify-between gap-3">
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
