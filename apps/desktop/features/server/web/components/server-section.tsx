// Settings > Server (SPECs/server-mode-spec.md §5.2): one row per configured host (name, address,
// status Connected/Offline/Not paired, version, what is wrong with it), "Set up server" and "Connect
// to a server". Row actions: Configure, Matrix and Secrets (a connected host), Update, Show logs,
// Stop or Start, Remove (volumes kept unless "Delete volumes" is ticked).
import { useEffect, useRef, useState } from "react";
import { newestQuestion } from "@/lib/newest";
import * as ipc from "../ipc";
import {
  agentSummary,
  changedAddressText,
  gatewaySummary,
  hostTrouble,
  TONE_CLASS,
} from "../lib/host-summary";
import { phaseLabel, withStartProgress, type StartPhase } from "../lib/start-progress";
import { BUTTON, LINK, message } from "../lib/ui";
import { ConnectServerDialog } from "./connect-dialog";
import { HostSecrets } from "./host-secrets";
import { AGENTS_STEP, GATEWAY_STEP, ServerSetupDialog } from "./setup-dialog";

const CARD =
  "overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]";
const ROW = "flex items-center justify-between gap-4 px-4 py-3 text-[13px]";
const MUTED = "text-[var(--text-muted)]";
const STATUS_LABEL: Record<string, string> = {
  connected: "Connected",
  offline: "Offline",
  "not-paired": "Not paired",
};

/** The one dialog this page has open: a new server, an existing one at a step, or a connection. */
type OpenDialog =
  | { kind: "setup"; host?: ipc.HostRecord; step?: number }
  | { kind: "connect" }
  | null;

type Action = "start" | "stop" | "update" | "remove";
/** The action behind an operation the app says is running. */
const ACTION_OF: Record<NonNullable<ipc.HostSummary["operation"]>, Action> = {
  starting: "start",
  stopping: "stop",
  removing: "remove",
};

export function ServerSection() {
  const [hosts, setHosts] = useState<ipc.HostSummary[] | null>(null);
  const [checks, setChecks] = useState<Record<string, ipc.HostCheck>>({});
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<OpenDialog>(null);
  /** The host whose Remove failed: its row can still be forgotten. */
  const [stuck, setStuck] = useState<string | null>(null);
  const [logsFor, setLogsFor] = useState<string | null>(null);
  const [logs, setLogs] = useState<ipc.LogLine[]>([]);
  const [containerLogs, setContainerLogs] = useState<string>("");
  const [logsError, setLogsError] = useState<string | null>(null);
  const [logsBusyFor, setLogsBusyFor] = useState<string | null>(null);
  const [secretsFor, setSecretsFor] = useState<string | null>(null);
  /** What this page is doing, by server: one action on a server never holds another server. */
  const [busy, setBusy] = useState<Readonly<Record<string, Action>>>({});
  const [phases, setPhases] = useState<Readonly<Record<string, StartPhase | null>>>({});
  /** The Docker contexts a new server is being set up in: it has no row yet, and its dialog may be
   *  closed or in another window. */
  const [setups, setSetups] = useState<string[]>([]);
  const [stoppingSetup, setStoppingSetup] = useState<string | null>(null);
  /** The servers a removal was asked for that has not ended: the question may still be open. */
  const asked = useRef(new Set<string>());
  /** `busy` as it is now, for a click that comes before the render. */
  const busyRef = useRef(busy);
  const setAction = (id: string, action: Action | null) => {
    const { [id]: _was, ...others } = busyRef.current;
    busyRef.current = action ? { ...others, [id]: action } : others;
    setBusy(busyRef.current);
  };
  /** What is being done with a server: what this page asked for, else what the app says runs (it was
   *  asked for before this page was opened, or in another window). */
  const actionOn = (h: ipc.HostSummary): Action | null =>
    busy[h.id] ?? (h.operation ? ACTION_OF[h.operation] : null);

  const [newestLoad] = useState(() => newestQuestion());
  const [newestRows] = useState(() => newestQuestion());
  /** The servers an operation ran on, and the setups that ran, when the rows were last read. */
  const running = useRef<ReadonlySet<string>>(new Set());

  /** Reads the rows alone. True: an operation ended since, so how the servers are has changed. */
  const readRows = async () => {
    const isNewest = newestRows();
    const [listed, inSetup] = await Promise.all([ipc.hostsList(), ipc.setups()]);
    if (!isNewest()) return { listed, ended: false };
    setHosts(listed);
    setSetups(inSetup);
    const now = new Set([
      ...listed.filter((h) => h.operation).map((h) => h.id),
      ...inSetup.map((context) => `setup:${context}`),
    ]);
    const ended = [...running.current].some((id) => !now.has(id));
    running.current = now;
    return { listed, ended };
  };

  /** Reads the servers and asks each how it is. A load that a newer one overtook changes nothing. */
  const load = async () => {
    const isNewest = newestLoad();
    const show = (id: string, check: ipc.HostCheck) => {
      if (isNewest()) setChecks((prev) => ({ ...prev, [id]: check }));
    };
    try {
      const { listed } = await readRows();
      if (!isNewest()) return;
      setError(null);
      for (const h of listed) {
        void ipc
          .testConnection(h.id)
          .then((c) => show(h.id, c))
          .catch((e) =>
            show(h.id, {
              status: "offline",
              version: null,
              hostName: null,
              vault: null,
              error: message(e),
              safeMode: false,
              crashDisabled: [],
            }),
          );
      }
    } catch (e) {
      if (!isNewest()) return;
      setError(message(e));
      setHosts([]);
    }
  };

  /** An operation that this page did not ask for began or ended. */
  const follow = async () => {
    const { ended } = await readRows();
    if (ended) await load();
  };

  useEffect(() => {
    void load();
    const listening = ipc.listenHostsChanged(() => void follow().catch(() => {}));
    return () => {
      newestLoad();
      newestRows();
      void listening.then((off) => off()).catch(() => {});
    };
  }, []);

  const showLogs = async (host: ipc.HostRecord) => {
    if (logsBusyFor !== null) return;
    if (logsFor === host.id) {
      setLogsFor(null);
      return;
    }
    setLogsFor(host.id);
    setLogsBusyFor(host.id);
    setLogs([]);
    setContainerLogs("");
    setLogsError(null);
    try {
      // host logs (control channel) and container logs (Docker) are independent: an offline
      // server still shows its container logs and vice versa (B11)
      const [tailResult, containerResult] = await Promise.allSettled([
        // every line of the host's log: what broke it is logged where it broke, not under `serve`
        ipc.logsTail(host.id, null, 100),
        host.container
          ? ipc.containerLogs(host.container, host.context ?? null, 100)
          : Promise.resolve(""),
      ]);
      const failed: unknown[] = [];
      if (tailResult.status === "fulfilled") setLogs(tailResult.value);
      else failed.push(tailResult.reason);
      if (containerResult.status === "fulfilled") {
        setContainerLogs(containerResult.value);
      } else failed.push(containerResult.reason);
      if (failed.length === 2) setLogsError(message(failed[0]));
    } catch (e) {
      setLogsError(message(e));
    } finally {
      setLogsBusyFor(null);
    }
  };

  /** One action on a server at a time (a repeated click does nothing), then the rows are read
   *  again. */
  const act = async (name: Action, { id }: ipc.HostRecord, work: () => Promise<unknown>) => {
    const now = busyRef.current[id];
    // Stop never waits for a start: it takes its place, and the start under way ends by itself
    if (now !== undefined && !(name === "stop" && now === "start")) return;
    setAction(id, name);
    setStuck((was) => (was === id ? null : was));
    try {
      await work();
      await load();
    } catch (e) {
      setError(message(e));
      // (the rows may have been read while it ran)
      await readRows().catch(() => {});
    } finally {
      if (busyRef.current[id] === name) setAction(id, null);
    }
  };

  /** A removal, which the app asks about itself: `work` is false after a no. Nothing is under way
   *  while the question is open, so the row is not busy; the app says when it began. */
  const remove = async ({ id }: ipc.HostRecord, work: () => Promise<boolean>) => {
    if (asked.current.has(id)) return;
    asked.current.add(id);
    try {
      if (await work()) await load();
    } catch (e) {
      setError(message(e));
      setStuck(id);
      await readRows().catch(() => {});
    } finally {
      asked.current.delete(id);
    }
  };

  /** Ends a setup that this page, or another one, left running. */
  const stopSetup = async (context: string) => {
    if (stoppingSetup !== null) return;
    setStoppingSetup(context);
    try {
      await ipc.stopSetup(context);
      await load();
    } catch (e) {
      setError(message(e));
    } finally {
      setStoppingSetup(null);
    }
  };

  const closeDialog = () => {
    setDialog(null);
    void load();
  };
  const { updateHost } = ipc;

  return (
    <div className="space-y-4" data-server-settings>
      {error && (
        <p role="alert" className="px-1 text-[13px]">
          {error}
        </p>
      )}
      {hosts === null ? (
        <p className={`px-1 ${MUTED}`}>Loading…</p>
      ) : hosts.length === 0 ? (
        <p className={`px-1 ${MUTED}`}>No server configured.</p>
      ) : (
        <div className={CARD}>
          {hosts.map((h, i) => {
            const check = checks[h.id];
            const status = check ? (STATUS_LABEL[check.status] ?? "Offline") : "Checking…";
            const version = check?.version ?? h.version;
            const connected = check?.status === "connected";
            const startable = check?.status === "offline" && h.container;
            const trouble = connected ? hostTrouble(check) : null;
            const moved = changedAddressText(h);
            const action = actionOn(h);
            const starting = action === "start";
            const stopping = action === "stop";
            return (
              <div key={h.id} data-server-row={h.id}>
                <div className={`${ROW} ${i === 0 ? "" : "border-t border-[var(--line-subtler)]"}`}>
                  <div className="min-w-0">
                    <div className="font-medium text-[var(--text-primary)]">{h.name}</div>
                    <div className={MUTED}>{h.address}</div>
                    {moved && (
                      <div
                        role="status"
                        className={`text-[12px] ${TONE_CLASS.warning}`}
                        data-server-address-changed={h.id}
                      >
                        {moved}
                      </div>
                    )}
                    {connected && (
                      <div
                        className="text-[12px] text-[var(--text-muted)]"
                        data-server-summary={h.id}
                      >
                        {check.vault ? `Vault ${check.vault} · ` : ""}
                        {agentSummary(check.agents)} · {gatewaySummary(check.gateway)}
                      </div>
                    )}
                    {trouble && (
                      <div
                        role="status"
                        className={`text-[12px] ${TONE_CLASS[trouble.tone]}`}
                        data-server-trouble={h.id}
                      >
                        {trouble.text}
                      </div>
                    )}
                    {connected && check.error && (
                      <div className={MUTED} data-server-warning={h.id}>
                        {check.error}
                      </div>
                    )}
                  </div>
                  <div className="flex items-center gap-3">
                    <span className={MUTED} data-server-status={h.id}>
                      {status}
                    </span>
                    {version && <span className={MUTED}>v{version}</span>}
                    {connected && (
                      <>
                        <button
                          type="button"
                          className={LINK}
                          data-server-configure={h.id}
                          onClick={() => setDialog({ kind: "setup", host: h, step: AGENTS_STEP })}
                        >
                          Configure
                        </button>
                        <button
                          type="button"
                          className={LINK}
                          data-server-matrix={h.id}
                          onClick={() => setDialog({ kind: "setup", host: h, step: GATEWAY_STEP })}
                        >
                          Matrix
                        </button>
                        <button
                          type="button"
                          className={LINK}
                          aria-expanded={secretsFor === h.id}
                          data-server-secrets={h.id}
                          onClick={() => setSecretsFor((was) => (was === h.id ? null : h.id))}
                        >
                          Secrets
                        </button>
                      </>
                    )}
                    {check?.updateAvailable && h.container && updateHost && (
                      <button
                        type="button"
                        className={LINK}
                        disabled={action !== null}
                        data-server-update={h.id}
                        onClick={() => void act("update", h, () => updateHost(h.id))}
                      >
                        {action === "update" ? "Updating…" : "Update"}
                      </button>
                    )}
                    <button
                      type="button"
                      className={LINK}
                      disabled={logsBusyFor !== null}
                      data-server-logs={h.id}
                      onClick={() => void showLogs(h)}
                    >
                      {logsBusyFor === h.id
                        ? "Loading…"
                        : logsFor === h.id
                          ? "Hide logs"
                          : "Show logs"}
                    </button>
                    {(startable || starting) && !stopping && (
                      <button
                        type="button"
                        className={LINK}
                        disabled={action !== null}
                        data-server-start={h.id}
                        onClick={() =>
                          void act("start", h, () =>
                            withStartProgress(
                              { hostId: h.id },
                              (phase) => setPhases((was) => ({ ...was, [h.id]: phase })),
                              () => ipc.startHost(h.id),
                            ),
                          )
                        }
                      >
                        {starting ? phaseLabel(phases[h.id] ?? null) : "Start"}
                      </button>
                    )}
                    {/* Stop, Start, Update and the volumes are Docker's: a server that was only
                        connected has no container here. A start that runs can be stopped. */}
                    {h.container && (!startable || starting || stopping) && (
                      <button
                        type="button"
                        className={LINK}
                        disabled={action !== null && !starting}
                        data-server-stop={h.id}
                        onClick={() => void act("stop", h, () => ipc.stopHost(h.id))}
                      >
                        {stopping ? "Stopping…" : "Stop"}
                      </button>
                    )}
                    <RemoveHost
                      host={h}
                      busy={action !== null}
                      removing={action === "remove"}
                      onRemove={(deleteVolumes) =>
                        void remove(h, () => ipc.removeHost(h.id, deleteVolumes))
                      }
                    />
                  </div>
                </div>
                {stuck === h.id && (
                  <div
                    className="flex items-center justify-between gap-4 border-t border-[var(--line-subtler)] px-4 py-2 text-[13px]"
                    data-server-stuck={h.id}
                  >
                    <span className={MUTED}>The server may still be running.</span>
                    <button
                      type="button"
                      className={LINK}
                      disabled={action !== null}
                      data-server-forget={h.id}
                      onClick={() => void remove(h, () => ipc.hostRemove(h.id))}
                    >
                      Forget this server
                    </button>
                  </div>
                )}
                {connected && secretsFor === h.id && <HostSecrets host={h} />}
                {logsFor === h.id && (
                  <div
                    className="border-t border-[var(--line-subtler)] px-4 py-2"
                    data-server-log-panel={h.id}
                  >
                    {logsBusyFor === h.id ? (
                      <p className={MUTED} data-server-log-loading={h.id}>
                        Loading logs…
                      </p>
                    ) : logsError ? (
                      <p role="alert" className="text-[13px]">
                        {logsError}
                      </p>
                    ) : (
                      <div className="space-y-2">
                        {logs.length === 0 ? (
                          <p className={MUTED}>No host log lines.</p>
                        ) : (
                          <ul
                            className="max-h-48 space-y-1 overflow-auto font-mono text-[11px] text-[var(--text-muted)]"
                            data-server-log-lines={h.id}
                          >
                            {logs.map((l, n) => (
                              <li key={n}>
                                {l.ts} {l.level} {l.target}: {l.message}
                              </li>
                            ))}
                          </ul>
                        )}
                        {containerLogs && (
                          <pre
                            className="max-h-48 overflow-auto whitespace-pre-wrap rounded-lg border border-[var(--border-subtle)] p-2 font-mono text-[11px] text-[var(--text-muted)]"
                            data-server-container-log={h.id}
                          >
                            {containerLogs}
                          </pre>
                        )}
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
      {setups.map((context) => (
        <div key={context} className={`${ROW} ${CARD}`} data-server-setting-up={context}>
          <span className={MUTED}>Setting up a server in {context}…</span>
          <button
            type="button"
            className={LINK}
            disabled={stoppingSetup !== null}
            onClick={() => void stopSetup(context)}
          >
            {stoppingSetup === context ? "Stopping…" : "Stop"}
          </button>
        </div>
      ))}
      <div className="flex items-center justify-end gap-2 px-1">
        <button
          type="button"
          className={BUTTON}
          data-server-connect
          onClick={() => setDialog({ kind: "connect" })}
        >
          Connect to a server
        </button>
        <button
          type="button"
          className={BUTTON}
          data-server-setup
          onClick={() => setDialog({ kind: "setup" })}
        >
          Set up server
        </button>
      </div>
      {dialog?.kind === "setup" && (
        <ServerSetupDialog
          key={dialog.host?.id ?? "new"}
          host={dialog.host}
          step={dialog.step}
          onClose={closeDialog}
          onDone={closeDialog}
          onHostsChanged={() => void load()}
        />
      )}
      {dialog?.kind === "connect" && (
        <ConnectServerDialog
          onClose={closeDialog}
          onDone={(host) => {
            // the next thing a new server needs is its agents
            setDialog({ kind: "setup", host, step: AGENTS_STEP });
            void load();
          }}
          onHostsChanged={() => void load()}
        />
      )}
    </div>
  );
}

function RemoveHost({
  host,
  busy,
  removing,
  onRemove,
}: {
  host: ipc.HostRecord;
  busy: boolean;
  removing: boolean;
  onRemove: (deleteVolumes: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const [deleteVolumes, setDeleteVolumes] = useState(false);
  if (!open) {
    return (
      <button
        type="button"
        className={LINK}
        disabled={busy}
        data-server-remove-menu={host.id}
        onClick={() => setOpen(true)}
      >
        {removing ? "Removing…" : "Remove"}
      </button>
    );
  }
  return (
    <span className="flex items-center gap-2" data-server-remove-panel={host.id}>
      {host.container && (
        <label className="flex items-center gap-1 text-[12px] text-[var(--text-muted)]">
          <input
            type="checkbox"
            checked={deleteVolumes}
            onChange={(e) => setDeleteVolumes(e.target.checked)}
          />
          Delete volumes
        </label>
      )}
      <button
        type="button"
        className={LINK}
        disabled={busy}
        data-server-remove={host.id}
        onClick={() => onRemove(deleteVolumes)}
      >
        {removing ? "Removing…" : "Remove"}
      </button>
      <button type="button" className={LINK} onClick={() => setOpen(false)}>
        Cancel
      </button>
    </span>
  );
}
