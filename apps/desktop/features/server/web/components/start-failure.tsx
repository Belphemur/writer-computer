// Why the setup or the update of a server failed, with the logs the app kept of it: in the setup
// dialog, on the page when the dialog was closed meanwhile, and on the row of a server.
import { useState } from "react";
import { errorMessage } from "@/lib/error-message";
import * as ipc from "../ipc";
import { MUTED } from "../lib/ui";

/** The container every setup makes; a failed one is gone, and its logs are kept under this name. */
const CONTAINER = "writer-server";

export function StartFailure({ text, context }: { text: string; context: string }) {
  const [logs, setLogs] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const showLogs = async () => {
    if (busy) return;
    if (logs !== null) {
      setLogs(null);
      return;
    }
    setBusy(true);
    try {
      setLogs(await ipc.containerLogs(CONTAINER, context, 80));
    } catch (e) {
      setLogs(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <p role="alert" className="flex items-baseline gap-2 text-[13px]">
        <span>{text}</span>
        <button
          type="button"
          className="shrink-0 underline"
          disabled={busy}
          data-test="server-show-logs"
          onClick={() => void showLogs()}
        >
          {busy ? "Loading…" : logs === null ? "Show logs" : "Hide logs"}
        </button>
      </p>
      {busy && (
        <p className={MUTED} data-test="server-logs-loading">
          Loading logs…
        </p>
      )}
      {logs !== null && (
        <pre
          data-test="server-container-logs"
          className="max-h-40 overflow-auto whitespace-pre-wrap rounded-lg border border-[var(--border-subtle)] p-2 text-[11px] text-[var(--text-muted)]"
        >
          {logs || "(no logs)"}
        </pre>
      )}
    </div>
  );
}
