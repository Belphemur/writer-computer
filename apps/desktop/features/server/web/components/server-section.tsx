// Settings > Server (SPECs/server-mode-spec.md §5.2): one row per configured host (name, address,
// status Connected/Offline/Not paired, version, its Git, what is wrong with it), "Set up server" and
// "Connect to a server". Row actions: Configure, Git, MCP servers, Matrix and Secrets (a connected
// host), Update, Show logs, Stop or Start, Remove (volumes kept unless "Delete volumes" is ticked).
import { useEffect, useRef, useState } from "react";
import { errorMessage } from "@/lib/error-message";
import { logger } from "@/lib/logger";
import { newestQuestion } from "@/lib/newest";
import * as ipc from "../ipc";
import {
  agentSummary,
  changedAddressText,
  confinementSummary,
  gatewaySummary,
  hostTrouble,
  pythonSummary,
  TONE_CLASS,
} from "../lib/host-summary";
import { phaseLabel, withStartProgress } from "../lib/start-progress";
import { useByKey } from "../lib/state";
import { BUTTON, LINK } from "../lib/ui";
import { useUnusedContexts } from "../hooks/use-server-work";
import { mcpAskSeen, useAskedMcp } from "../stores/asked-step-store";
import { contextSettled, serverFailures, serverPhases } from "../stores/server-work-store";
import { ConnectServerDialog } from "./connect-dialog";
import { HostSecrets } from "./host-secrets";
import { GitRow, KeysLeft } from "./git-row";
import { AGENTS_STEP, GATEWAY_STEP, GIT_STEP, MCP_STEP, ServerSetupDialog } from "./setup-dialog";
import { StartFailure } from "./start-failure";
import { UnusedContext } from "./target-facts";
import { UpdateRow } from "./update-row";

const CARD =
  "overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]";
const ROW = "flex items-center justify-between gap-4 px-4 py-3 text-[13px]";
const MUTED = "text-[var(--text-muted)]";
const isNotIn = (keys: readonly ipc.KeyLeft[]) => (key: ipc.KeyLeft) =>
  !keys.some((k) => k.public === key.public);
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
  updating: "update",
  stopping: "stop",
  removing: "remove",
};
/** Stop never waits for these: it takes their place, and what is under way ends by itself. */
const ends = (action: Action | null | undefined) => action === "start" || action === "update";

export function ServerSection() {
  const [hosts, setHosts] = useState<ipc.HostSummary[] | null>(null);
  /** Why the servers could not be read. What an action failed on is kept apart, by server. */
  const [loadError, setLoadError] = useState<string | null>(null);
  const checks = useByKey<ipc.HostCheck>();
  const failures = useByKey(serverFailures);
  const [dialog, setDialog] = useState<OpenDialog>(null);
  /** What a dialog could no longer say, since it was closed. `context`: of a setup, which has logs. */
  const [failedLate, setFailedLate] = useState<{ text: string; context?: string } | null>(null);
  const [logsFor, setLogsFor] = useState<string | null>(null);
  const [logs, setLogs] = useState<ipc.LogLine[]>([]);
  const [containerLogs, setContainerLogs] = useState<string>("");
  const [logsError, setLogsError] = useState<string | null>(null);
  const [logsBusyFor, setLogsBusyFor] = useState<string | null>(null);
  const unusedContexts = useUnusedContexts();
  const [secretsFor, setSecretsFor] = useState<string | null>(null);
  /** The deploy keys of removed servers that the user has to delete. The app keeps them, and tries
   *  each again, until they are gone or dismissed. */
  const [keysLeft, setKeysLeft] = useState<readonly ipc.KeyLeft[]>([]);
  useEffect(() => {
    let open = true;
    void ipc
      .gitKeysLeft([])
      .then((left) => open && setKeysLeft((was) => [...left.filter(isNotIn(was)), ...was]))
      .catch(() => {});
    return () => {
      open = false;
    };
  }, []);
  const dismissKeys = () => {
    // (a word that does not arrive is asked for again the next time)
    void ipc.gitKeysLeft(keysLeft.map((k) => k.public)).catch(() => {});
    setKeysLeft([]);
  };

  /** What this page is doing, by server: one action on a server never holds another server. */
  const busy = useByKey<Action>();
  const phases = useByKey(serverPhases);
  /** The servers this page asked to remove, until the app says how it went: only what the button says
   *  meanwhile. The app opens one question about a server and answers a repeat with null. */
  const asking = useByKey<true>();
  /** The Docker contexts a new server is being set up in: it has no row yet, and its dialog may be
   *  closed or in another window. */
  const [setups, setSetups] = useState<string[]>([]);
  const stoppingSetups = useByKey<true>();
  const setupFailures = useByKey<string>();
  /** What is being done with a server: what this page asked for, else what the app says runs (it was
   *  asked for before this page was opened, or in another window). */
  const actionOn = (h: ipc.HostSummary): Action | null =>
    busy.values[h.id] ?? (h.operation ? ACTION_OF[h.operation] : null);

  const [newestRead] = useState(() => newestQuestion());
  const [newestLook] = useState(() => newestQuestion());
  /** The servers an operation ran on, and the setups that ran, when the rows were last read. */
  const running = useRef<ReadonlySet<string>>(new Set());
  /** How the servers are may have changed: the next read that works asks each of them. */
  const lookNext = useRef(true);
  /** The servers of the last read, each asked how it is by then: one that is not among them came
   *  since (another window paired it). */
  const listedBefore = useRef<ReadonlySet<string>>(new Set());

  const look = (listed: ipc.HostSummary[]) => {
    const isNewest = newestLook();
    const show = (id: string, check: ipc.HostCheck) => {
      if (isNewest()) checks.set(id, check);
    };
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
            error: errorMessage(e),
            confinement: null,
            python: null,
            safeMode: false,
            crashDisabled: [],
          }),
        );
    }
  };

  /** The one read of the page: the servers, what runs on them and the setups. A read that a newer one
   *  overtook changes nothing. Each server is asked how it is when `andLook`, or when something that
   *  ran has ended since, or a server is new. */
  const read = async (andLook: boolean) => {
    if (andLook) lookNext.current = true;
    const isNewest = newestRead();
    const [listed, inSetup] = await Promise.allSettled([ipc.hostsList(), ipc.setups()]);
    if (!isNewest()) return;
    const contexts = inSetup.status === "fulfilled" ? inSetup.value : [];
    setSetups(contexts);
    setupFailures.keepOnly(contexts);
    const unread = [listed, inSetup].find((r) => r.status === "rejected");
    setLoadError(unread ? errorMessage(unread.reason) : null);
    if (listed.status === "rejected") {
      // The rows stay, but nothing stays pending on them: what ran may be over, and this read was
      // what would have said so.
      setHosts((was) => was?.map((h) => ({ ...h, operation: null })) ?? null);
      lookNext.current = true;
      return;
    }
    setHosts(listed.value);
    // a server that is paired again later has the same id
    failures.keepOnly(listed.value.map((h) => h.id));
    const now = new Set([
      ...listed.value.filter((h) => h.operation).map((h) => h.id),
      ...contexts.map((context) => `setup:${context}`),
    ]);
    if ([...running.current].some((id) => !now.has(id))) lookNext.current = true;
    running.current = now;
    if (listed.value.some((h) => !listedBefore.current.has(h.id))) lookNext.current = true;
    listedBefore.current = new Set(listed.value.map((h) => h.id));
    if (!lookNext.current) return;
    lookNext.current = false;
    look(listed.value);
  };

  useEffect(() => {
    let open = true;
    const listening = ipc.listenHostsChanged(() => void read(false));
    // read once it listens: what ends before that is in the read, and what ends after is told
    void listening
      .catch((e) => logger.warn("server", `hosts-changed is not heard: ${errorMessage(e)}`))
      .then(() => (open ? read(true) : undefined));
    return () => {
      open = false;
      newestRead();
      newestLook();
      void listening.then((off) => off()).catch(() => {});
    };
  }, []);

  const toggleLogs = async (host: ipc.HostRecord) => {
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
      if (failed.length === 2) setLogsError(errorMessage(failed[0]));
    } catch (e) {
      setLogsError(errorMessage(e));
    } finally {
      setLogsBusyFor(null);
    }
  };

  /** One action on a server at a time (a repeated click does nothing), then the rows are read
   *  again. */
  const act = async (name: Action, { id }: ipc.HostRecord, work: () => Promise<unknown>) => {
    const now = busy.now.current[id];
    if (now !== undefined && !(name === "stop" && ends(now))) return;
    busy.set(id, name);
    failures.set(id, null);
    try {
      await work();
    } catch (e) {
      failures.set(id, { text: errorMessage(e), forget: false, logs: name === "update" });
    }
    // also after a failure: it may have done half
    await read(true);
    if (busy.now.current[id] === name) busy.set(id, null);
  };

  /** A start or an update, with its phases on the row. */
  const actInPhases = (name: Action, h: ipc.HostRecord, work: () => Promise<unknown>) =>
    act(name, h, () =>
      withStartProgress({ hostId: h.id }, (phase) => phases.set(h.id, phase), work),
    );

  /** A removal, which the app asks about itself (`ipc.removeHost`). Nothing is under way while the
   *  question is open, so the row is not busy; the app says when it began. */
  const remove = async ({ id }: ipc.HostRecord, work: () => ReturnType<typeof ipc.removeHost>) => {
    const first = !asking.now.current[id];
    asking.set(id, true);
    try {
      const answer = await work();
      if (answer?.end === "failed")
        failures.set(id, {
          text: errorMessage(answer.error),
          forget: true,
          gone: answer.containerGone,
        });
      // (those of a server removed before stay until they are dismissed)
      if (answer?.end === "removed") setKeysLeft((was) => [...was, ...(answer.keysLeft ?? [])]);
      if (answer && answer.end !== "kept") await read(true);
    } catch (e) {
      // refused: this one did nothing, and one that failed before still did
      const { forget = false, gone } = failures.now.current[id] ?? {};
      failures.set(id, { text: errorMessage(e), forget, gone });
      await read(true);
    }
    if (first) asking.set(id, null);
  };

  /** Ends a setup that this page, or another one, left running. */
  const stopSetup = async (context: string) => {
    if (stoppingSetups.now.current[context]) return;
    stoppingSetups.set(context, true);
    setupFailures.set(context, null);
    try {
      await ipc.stopSetup(context);
    } catch (e) {
      setupFailures.set(context, errorMessage(e));
    }
    await read(true);
    stoppingSetups.set(context, null);
  };

  // "Sign in" in the pane of a chat that a server runs. A dialog that is open stays: it can be a setup.
  const askedMcp = useAskedMcp((s) => s.hostId);
  useEffect(() => {
    if (askedMcp === null || hosts === null) return;
    mcpAskSeen();
    const host = hosts.find((h) => h.id === askedMcp);
    if (host) setDialog((was) => was ?? { kind: "setup", host, step: MCP_STEP });
  }, [askedMcp, hosts]);

  const closeDialog = () => {
    setDialog(null);
    void read(true);
  };
  /** A new try: what the last one said is over. */
  const openNew = (kind: "setup" | "connect") => {
    setFailedLate(null);
    setDialog({ kind });
  };

  return (
    <div className="space-y-4" data-server-settings>
      {loadError && (
        <p role="alert" className="px-1 text-[13px]" data-server-load-error>
          {loadError}
        </p>
      )}
      {hosts === null ? (
        !loadError && <p className={`px-1 ${MUTED}`}>Loading…</p>
      ) : hosts.length === 0 ? (
        !loadError && <p className={`px-1 ${MUTED}`}>No server configured.</p>
      ) : (
        <div className={CARD}>
          {hosts.map((h, i) => {
            const check = checks.values[h.id];
            const failure = failures.values[h.id];
            const status = check ? (STATUS_LABEL[check.status] ?? "Offline") : "Checking…";
            const version = check?.version ?? h.version;
            const connected = check?.status === "connected";
            const startable = check?.status === "offline" && h.container;
            const trouble = connected ? hostTrouble(check) : null;
            const moved = changedAddressText(h);
            const action = actionOn(h);
            const starting = action === "start";
            const updating = action === "update";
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
                    {connected && check.confinement && (
                      <div
                        className="text-[12px] text-[var(--text-muted)]"
                        data-server-confinement={h.id}
                      >
                        {confinementSummary(check.confinement)}
                      </div>
                    )}
                    {connected && check.python && (
                      <div
                        className="text-[12px] text-[var(--text-muted)]"
                        data-server-python={h.id}
                      >
                        {pythonSummary(check.python)}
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
                          data-server-git-open={h.id}
                          onClick={() => setDialog({ kind: "setup", host: h, step: GIT_STEP })}
                        >
                          Git
                        </button>
                        <button
                          type="button"
                          className={LINK}
                          data-server-mcp={h.id}
                          onClick={() => setDialog({ kind: "setup", host: h, step: MCP_STEP })}
                        >
                          MCP servers…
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
                    <button
                      type="button"
                      className={LINK}
                      disabled={logsBusyFor !== null}
                      data-server-logs={h.id}
                      onClick={() => void toggleLogs(h)}
                    >
                      {logsBusyFor === h.id
                        ? "Loading…"
                        : logsFor === h.id
                          ? "Hide logs"
                          : "Show logs"}
                    </button>
                    {(startable || starting) && !stopping && !updating && (
                      <button
                        type="button"
                        className={LINK}
                        disabled={action !== null}
                        data-server-start={h.id}
                        onClick={() => void actInPhases("start", h, () => ipc.startHost(h.id))}
                      >
                        {starting ? phaseLabel(phases.values[h.id] ?? null) : "Start"}
                      </button>
                    )}
                    {/* Stop, Start, Update and the volumes are Docker's: a server that was only
                        connected has no container here. A start or an update that runs can be
                        stopped. */}
                    {h.container && (!startable || ends(action) || stopping) && (
                      <button
                        type="button"
                        className={LINK}
                        disabled={action !== null && !ends(action)}
                        data-server-stop={h.id}
                        onClick={() => void act("stop", h, () => ipc.stopHost(h.id))}
                      >
                        {stopping ? "Stopping…" : "Stop"}
                      </button>
                    )}
                    <RemoveHost
                      host={h}
                      busy={action !== null}
                      label={
                        action === "remove"
                          ? "Removing…"
                          : asking.values[h.id]
                            ? "Asking…"
                            : "Remove"
                      }
                      onRemove={(deleteVolumes) =>
                        void remove(h, () => ipc.removeHost(h.id, deleteVolumes))
                      }
                    />
                  </div>
                </div>
                {connected && <GitRow host={h} />}
                <UpdateRow
                  host={h}
                  version={check?.version}
                  busy={action !== null}
                  updating={updating}
                  phase={phases.values[h.id]}
                  onUpdate={() => void actInPhases("update", h, () => ipc.updateHost(h.id))}
                />
                {failure && (
                  <div
                    className="flex items-center justify-between gap-4 border-t border-[var(--line-subtler)] px-4 py-2 text-[13px]"
                    data-server-failure={h.id}
                  >
                    <div className="min-w-0 flex-1">
                      {failure.logs ? (
                        <StartFailure text={failure.text} context={h.context ?? "default"} />
                      ) : (
                        <p role="alert">{failure.text}</p>
                      )}
                      {failure.forget && !failure.gone && (
                        <p className={MUTED}>The server may still be running.</p>
                      )}
                    </div>
                    {failure.forget && (
                      <button
                        type="button"
                        className={`shrink-0 ${LINK}`}
                        disabled={action !== null}
                        data-server-forget={h.id}
                        onClick={() => void remove(h, () => ipc.hostRemove(h.id))}
                      >
                        Forget this server
                      </button>
                    )}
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
          <div className="min-w-0">
            <span className={MUTED}>Setting up a server in {context}…</span>
            {setupFailures.values[context] && <p role="alert">{setupFailures.values[context]}</p>}
          </div>
          <button
            type="button"
            className={LINK}
            disabled={stoppingSetups.values[context]}
            onClick={() => void stopSetup(context)}
          >
            {stoppingSetups.values[context] ? "Stopping…" : "Stop"}
          </button>
        </div>
      ))}
      <KeysLeft keys={keysLeft} onDismiss={dismissKeys} />
      {failedLate && (
        <div className="px-1" data-server-failed-late>
          {failedLate.context === undefined ? (
            <p role="alert" className="text-[13px]">
              {failedLate.text}
            </p>
          ) : (
            <StartFailure text={failedLate.text} context={failedLate.context} />
          )}
        </div>
      )}
      <div className="flex items-center justify-end gap-2 px-1">
        <button
          type="button"
          className={BUTTON}
          data-server-connect
          onClick={() => openNew("connect")}
        >
          Connect to a server
        </button>
        <button type="button" className={BUTTON} data-server-setup onClick={() => openNew("setup")}>
          Set up server
        </button>
      </div>
      {dialog === null &&
        unusedContexts.map((name) => (
          <UnusedContext key={name} name={name} onDismiss={() => contextSettled(name)} />
        ))}
      {dialog?.kind === "setup" && (
        <ServerSetupDialog
          key={dialog.host?.id ?? "new"}
          host={dialog.host}
          step={dialog.step}
          onClose={closeDialog}
          onDone={closeDialog}
          onHostsChanged={() => void read(true)}
          onFailedLate={(text, context) => setFailedLate({ text, context })}
        />
      )}
      {dialog?.kind === "connect" && (
        <ConnectServerDialog
          onClose={closeDialog}
          onDone={(host) => {
            // the next thing a new server needs is its agents
            setDialog({ kind: "setup", host, step: AGENTS_STEP });
            void read(true);
          }}
          onHostsChanged={() => void read(true)}
          onFailedLate={(text) => setFailedLate({ text })}
        />
      )}
    </div>
  );
}

function RemoveHost({
  host,
  busy,
  label,
  onRemove,
}: {
  host: ipc.HostRecord;
  busy: boolean;
  /** What its button says: what a removal is doing. */
  label: string;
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
        {label}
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
        {label}
      </button>
      <button type="button" className={LINK} onClick={() => setOpen(false)}>
        Cancel
      </button>
    </span>
  );
}
