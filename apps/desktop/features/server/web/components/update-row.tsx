// A server's update line (SPECs/server-mode-spec.md §5.1 "Upgrade"): the desktop updates what it set
// up; a server the user set up only says that there is a newer version. Nothing to update: nothing.
import { useEffect, useState } from "react";
import { logger } from "@/lib/logger";
import * as ipc from "../ipc";
import { PHASES } from "../lib/progress";
import { DANGER, LINK, MUTED, message } from "../lib/ui";

export function UpdateRow({
  host,
  version,
  busy,
  run,
  onShowLogs,
}: {
  host: ipc.HostRecord;
  /** The version the server reported: its record has it by then. */
  version: string | null | undefined;
  /** Another action runs on a server. */
  busy: boolean;
  /** Runs one action on this server, with the page's own guard. */
  run: (work: () => Promise<void>) => void;
  onShowLogs: () => void;
}) {
  const [info, setInfo] = useState<ipc.UpdateInfo | null>(null);
  const [updating, setUpdating] = useState(false);
  const [phase, setPhase] = useState<ipc.StartPhase | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    void ipc
      .updateInfo(host.id)
      .then((next) => live && setInfo(next))
      .catch(() => {
        logger.warn("server", "the update of a server could not be looked up");
        if (live) setInfo(null);
      });
    return () => {
      live = false;
    };
  }, [host, version]);

  const update = () =>
    run(async () => {
      setError(null);
      setUpdating(true);
      const stopListening = await ipc
        .listenStartProgress((p) => p.host === host.id && setPhase(p.phase))
        .catch(() => () => {});
      try {
        await ipc.updateHost(host.id);
      } catch (e) {
        setError(message(e));
      } finally {
        stopListening();
        setPhase(null);
        setUpdating(false);
      }
    });

  if (!info?.available && !error && !updating) return null;
  return (
    <div
      className="space-y-1 border-t border-[var(--line-subtler)] px-4 py-2 text-[13px]"
      data-server-update-row={host.id}
    >
      <div className="flex items-center justify-between gap-4">
        <span className={MUTED} data-server-update-state={host.id}>
          {updating
            ? phase
              ? PHASES[phase]
              : "Updating…"
            : info?.available && `Version ${info.available} available`}
        </span>
        {info?.managed && info.available && (
          <button
            type="button"
            className={LINK}
            disabled={busy}
            data-server-update={host.id}
            onClick={update}
          >
            {updating ? "Updating…" : "Update"}
          </button>
        )}
      </div>
      {error && (
        <p role="alert" className={`flex items-baseline gap-2 ${DANGER}`}>
          <span>{error}</span>
          <button
            type="button"
            className="underline"
            data-server-update-logs={host.id}
            onClick={onShowLogs}
          >
            Show logs
          </button>
        </p>
      )}
    </div>
  );
}
