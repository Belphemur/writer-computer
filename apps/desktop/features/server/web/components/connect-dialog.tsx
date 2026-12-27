// "Connect to a server": pairs a host that runs without this computer's Docker, from the line
// `writer serve pair` prints there.
import { useRef, useState } from "react";
import { MODAL_PANEL, ModalShell } from "@/components/modal-shell";
import { errorMessage } from "@/lib/error-message";
import * as ipc from "../ipc";
import { useIsOpen } from "../lib/state";
import { BUTTON, INPUT, MUTED } from "../lib/ui";

/** `<hostId> <fingerprint> <code>`, as `writer serve pair` prints it; null when it is not that. */
export function parsePairingLine(line: string) {
  const parts = line.trim().split(/\s+/);
  if (parts.length !== 3) return null;
  const [hostId, fingerprint, code] = parts as [string, string, string];
  return { hostId, fingerprint, code };
}

export function ConnectServerDialog({
  onClose,
  onDone,
  onHostsChanged,
  onFailedLate,
}: {
  onClose: () => void;
  onDone: (host: ipc.HostRecord) => void;
  /** The server answered after this dialog was closed: it is paired, and nothing opens. */
  onHostsChanged: () => void;
  /** The connection failed after this dialog was closed. */
  onFailedLate: (text: string) => void;
}) {
  const [name, setName] = useState("Writer server");
  const [address, setAddress] = useState("");
  const [line, setLine] = useState("");
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const isOpen = useIsOpen();

  const connect = async () => {
    if (busyRef.current) return;
    const parsed = parsePairingLine(line);
    if (!parsed) {
      setError("Paste the whole line that writer serve pair printed.");
      return;
    }
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      const host = await ipc.pair(
        name.trim() || "Writer server",
        address.trim(),
        parsed.fingerprint,
        parsed.hostId,
        parsed.code,
      );
      if (isOpen()) onDone(host);
      else onHostsChanged();
    } catch (e) {
      if (isOpen()) setError(errorMessage(e));
      else onFailedLate(errorMessage(e));
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  return (
    <ModalShell
      onClose={onClose}
      labelledBy="server-connect-title"
      className={`${MODAL_PANEL} flex w-full max-w-lg flex-col gap-3 p-5`}
    >
      <h2 id="server-connect-title" className="text-[15px] font-medium text-[var(--text-primary)]">
        Connect to a server
      </h2>
      {error && (
        <p role="alert" className="text-[13px]">
          {error}
        </p>
      )}
      <label className="block space-y-1">
        <span className={MUTED}>Name</span>
        <input
          className={INPUT}
          value={name}
          onChange={(e) => setName(e.target.value)}
          data-test="server-connect-name"
        />
      </label>
      <label className="block space-y-1">
        <span className={MUTED}>Address</span>
        <input
          className={INPUT}
          value={address}
          placeholder="server.example:8443"
          onChange={(e) => setAddress(e.target.value)}
          data-test="server-connect-address"
        />
      </label>
      <label className="block space-y-1">
        <span className={MUTED}>
          Output of <code data-selectable>writer serve pair</code>
        </span>
        <input
          className={INPUT}
          value={line}
          autoComplete="off"
          onChange={(e) => setLine(e.target.value)}
          data-test="server-connect-line"
        />
      </label>
      <div className="flex items-center justify-between gap-2">
        <button type="button" className={BUTTON} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className={BUTTON}
          disabled={busy || !address.trim() || !line.trim()}
          data-test="server-connect"
          onClick={() => void connect()}
        >
          {busy ? "Connecting…" : "Connect"}
        </button>
      </div>
    </ModalShell>
  );
}
