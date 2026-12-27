// A server's update line (SPECs/server-mode-spec.md §5.1 "Upgrade"): the desktop updates what it set
// up; a server the user set up only says that there is a newer version. Nothing to update: nothing.
// The page runs the update and says why it failed, as for every action on a server.
import { useEffect, useState } from "react";
import { logger } from "@/lib/logger";
import * as ipc from "../ipc";
import { phaseLabel, type StartPhase } from "../lib/start-progress";
import { LINK, MUTED } from "../lib/ui";

export function UpdateRow({
  host,
  version,
  busy,
  updating,
  phase,
  onUpdate,
}: {
  host: ipc.HostRecord;
  /** The version the server reported: its record has it by then. */
  version: string | null | undefined;
  /** Something is being done to the server. */
  busy: boolean;
  /** It is its update. */
  updating: boolean;
  phase: StartPhase | undefined;
  onUpdate: () => void;
}) {
  const [info, setInfo] = useState<ipc.UpdateInfo | null>(null);

  useEffect(() => {
    // the record is about to change: read once it has
    if (updating) return;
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
  }, [host, version, updating]);

  if (!info?.available && !updating) return null;
  return (
    <div
      className="flex items-center justify-between gap-4 border-t border-[var(--line-subtler)] px-4 py-2 text-[13px]"
      data-server-update-row={host.id}
    >
      <span className={MUTED} data-server-update-state={host.id}>
        {updating
          ? phase
            ? phaseLabel(phase)
            : "Updating…"
          : info?.available && `Version ${info.available} available`}
      </span>
      {info?.managed && info.available && (
        <button
          type="button"
          className={LINK}
          disabled={busy}
          data-server-update={host.id}
          onClick={onUpdate}
        >
          {updating ? "Updating…" : "Update"}
        </button>
      )}
    </div>
  );
}
