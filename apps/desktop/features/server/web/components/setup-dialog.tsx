// The setup wizard (SPECs/server-mode-spec.md §5.2): Docker target → start and pair → agents →
// logins → done. One pending state at a time (a repeated click does nothing), failures show a
// reason and "Show logs", and closing never waits on an unreachable host.
import { useEffect, useState } from "react";
import { MODAL_PANEL, ModalShell } from "@/components/modal-shell";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { logger, describeError } from "@/lib/logger";
import { openExternal } from "@/lib/link-activation";
import * as ipc from "../ipc";
import { BACKEND_LABELS, agentSummary, gatewaySummary } from "../lib/host-summary";

const STEPS = ["Docker target", "Start and pair", "Agents", "Logins", "Done"] as const;
const INPUT =
  "w-full rounded-lg border border-[var(--border-color)] bg-[var(--surface-card)] px-2 py-1 text-[13px] text-[var(--text-primary)] outline-none";
const BUTTON =
  "rounded-lg border border-[var(--border-color)] px-3 py-1 text-[13px] text-[var(--text-primary)] disabled:opacity-50";
const MUTED = "text-[13px] text-[var(--text-muted)]";

type Backend = "claude" | "opencode";
const BACKENDS: { id: Backend; label: string }[] = [
  { id: "claude", label: BACKEND_LABELS.claude },
  { id: "opencode", label: BACKEND_LABELS.opencode },
];

const message = (e: unknown) => describeError(e).message.replace(/^Error:\s*/, "");

const LOCAL_BIND = "127.0.0.1";
const REMOTE_BIND = "0.0.0.0";
const localAddress = (port: string) => `127.0.0.1:${port || "8443"}`;
const isRemoteContext = (context: string) => {
  const trimmed = context.trim();
  return trimmed !== "" && trimmed !== "default";
};

export function ServerSetupDialog({
  onClose,
  onDone,
}: {
  onClose: () => void;
  onDone: (host: ipc.HostRecord) => void;
}) {
  const [step, setStep] = useState(0);
  const [docker, setDocker] = useState<ipc.DockerInfo | null>(null);
  const [dockerError, setDockerError] = useState<string | null>(null);
  const [name, setName] = useState("Writer server");
  const [context, setContext] = useState("");
  const [vaultPath, setVaultPath] = useState("");
  const [vaultVolume, setVaultVolume] = useState("writer-vault");
  const [port, setPort] = useState("8443");
  const [bind, setBind] = useState(LOCAL_BIND);
  const [bindEdited, setBindEdited] = useState(false);
  const [hostAddress, setHostAddress] = useState(localAddress("8443"));
  const [addressEdited, setAddressEdited] = useState(false);
  const [image, setImage] = useState("");
  const [startBusy, setStartBusy] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const [logs, setLogs] = useState<string | null>(null);
  const [logsBusy, setLogsBusy] = useState(false);
  const [host, setHost] = useState<ipc.HostRecord | null>(null);
  const [info, setInfo] = useState<ipc.HostInfo | null>(null);
  const [infoError, setInfoError] = useState<string | null>(null);
  const [chosen, setChosen] = useState<Record<Backend, boolean>>({
    claude: true,
    opencode: true,
  });
  const [agentBusy, setAgentBusy] = useState<string | null>(null);
  const [loginBusy, setLoginBusy] = useState<string | null>(null);
  const [loginError, setLoginError] = useState<string | null>(null);
  const [configured, setConfigured] = useState<Record<Backend, boolean>>({
    claude: false,
    opencode: false,
  });

  useEffect(() => {
    let live = true;
    void ipc
      .dockerInfo()
      .then((d) => live && setDocker(d))
      .catch((e) => live && setDockerError(message(e)));
    return () => {
      live = false;
    };
  }, []);

  const refreshInfo = async (id: string) => {
    try {
      const next = await ipc.hostInfo(id);
      setInfo(next);
      setInfoError(null);
      for (const b of BACKENDS) {
        const ok = await ipc.credentialsStatus(id, b.id).catch(() => false);
        setConfigured((c) => ({ ...c, [b.id]: ok }));
      }
    } catch (e) {
      setInfo(null);
      setInfoError(message(e));
    }
  };

  const start = async () => {
    if (startBusy) return;
    const portNumber = Number(port) || 8443;
    const trimmedContext = context.trim();
    const remoteContext = isRemoteContext(context);
    const address = hostAddress.trim() || (remoteContext ? "" : localAddress(port));
    if (!address) {
      setStartError("Host address is required for a remote Docker context");
      return;
    }
    setStartBusy(true);
    setStartError(null);
    setLogs(null);
    try {
      const record = await ipc.startAndPair({
        name: name.trim() || "Writer server",
        context: trimmedContext || null,
        vaultPath: vaultPath.trim() || null,
        vaultVolume: vaultPath.trim() ? null : vaultVolume.trim() || null,
        dataVolume: null,
        port: portNumber,
        bind: bind.trim() || (remoteContext ? REMOTE_BIND : LOCAL_BIND),
        address,
        image: image.trim() || null,
      });
      setHost(record);
      setStep(2);
      await refreshInfo(record.id);
    } catch (e) {
      logger.warn("server", "starting the server failed");
      setStartError(message(e));
    } finally {
      setStartBusy(false);
    }
  };

  const showLogs = async () => {
    if (logsBusy) return;
    if (logs !== null) {
      setLogs(null);
      return;
    }
    setLogsBusy(true);
    try {
      setLogs(await ipc.containerLogs("writer-server", context.trim() || null, 80));
    } catch (e) {
      setLogs(message(e));
    } finally {
      setLogsBusy(false);
    }
  };

  const changePort = (value: string) => {
    setPort(value);
    if (!addressEdited) {
      setHostAddress(isRemoteContext(context) ? "" : localAddress(value));
    }
  };

  const changeContext = (next: string) => {
    setContext(next);
    const remote = isRemoteContext(next);
    if (!addressEdited) setHostAddress(remote ? "" : localAddress(port));
    if (!bindEdited) setBind(remote ? REMOTE_BIND : LOCAL_BIND);
  };

  const install = async (backend: Backend, update: boolean) => {
    if (!host || agentBusy) return;
    setAgentBusy(backend);
    try {
      await ipc.agentsInstall(host.id, backend, update);
      await refreshInfo(host.id);
    } catch (e) {
      setInfoError(message(e));
    } finally {
      setAgentBusy(null);
    }
  };

  const forward = async (backend: Backend) => {
    if (!host || loginBusy) return;
    setLoginBusy(backend);
    setLoginError(null);
    try {
      await ipc.forwardLogin(host.id, backend);
      const ok = await ipc.credentialsStatus(host.id, backend).catch(() => false);
      setConfigured((c) => ({ ...c, [backend]: ok }));
      await refreshInfo(host.id);
    } catch (e) {
      logger.warn("server", "forwarding the login failed");
      setLoginError(message(e));
    } finally {
      setLoginBusy(null);
    }
  };

  const agent = (backend: Backend) => info?.agents?.find((a) => a.backend === backend);
  return (
    <ModalShell
      onClose={onClose}
      labelledBy="server-setup-title"
      className={`${MODAL_PANEL} flex max-h-[min(90vh,720px)] w-full max-w-lg flex-col gap-4 overflow-y-auto p-5`}
    >
      <div className="flex items-baseline justify-between gap-3">
        <h2 id="server-setup-title" className="text-[15px] font-medium text-[var(--text-primary)]">
          Set up server
        </h2>
        <span className={MUTED} data-test="server-setup-step">
          {STEPS[step]}
        </span>
      </div>

      {step === 0 && (
        <div className="space-y-3" data-test="server-step-docker">
          {docker === null && !dockerError && <p className={MUTED}>Checking Docker…</p>}
          {dockerError && (
            <p role="alert" className="text-[13px]">
              {dockerError}
            </p>
          )}
          {docker && !docker.found && (
            <div className="space-y-2">
              <p role="alert" className="text-[13px] text-[var(--text-primary)]">
                Docker not found
              </p>
              <button
                type="button"
                className={BUTTON}
                onClick={() => void openExternal("https://docs.docker.com/engine/install/")}
              >
                Get Docker
              </button>
            </div>
          )}
          {docker?.found && (
            <>
              <div className="block space-y-1" data-test="server-context">
                <span className={MUTED}>Docker context</span>
                <Dropdown
                  value={context}
                  options={[
                    { value: "", label: "Default" },
                    ...docker.contexts.map((c) => ({ value: c.name, label: c.name })),
                  ]}
                  onChange={changeContext}
                  ariaLabel="Docker context"
                  className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
                />
              </div>
              <label className="block space-y-1">
                <span className={MUTED}>Name</span>
                <input
                  className={INPUT}
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  data-test="server-name"
                />
              </label>
              <label className="block space-y-1">
                <span className={MUTED}>Vault folder on the Docker host</span>
                <input
                  className={INPUT}
                  value={vaultPath}
                  placeholder="Blank: use a new named volume"
                  onChange={(e) => setVaultPath(e.target.value)}
                  data-test="server-vault-path"
                />
              </label>
              {!vaultPath.trim() && (
                <label className="block space-y-1">
                  <span className={MUTED}>Vault volume name</span>
                  <input
                    className={INPUT}
                    value={vaultVolume}
                    onChange={(e) => setVaultVolume(e.target.value)}
                    data-test="server-vault-volume"
                  />
                </label>
              )}
              <div className="flex gap-3">
                <label className="block flex-1 space-y-1">
                  <span className={MUTED}>Control port</span>
                  <input
                    className={INPUT}
                    value={port}
                    onChange={(e) => changePort(e.target.value)}
                    data-test="server-port"
                  />
                </label>
                <label className="block flex-1 space-y-1">
                  <span className={MUTED}>Bind address</span>
                  <input
                    className={INPUT}
                    value={bind}
                    onChange={(e) => {
                      setBindEdited(true);
                      setBind(e.target.value);
                    }}
                    data-test="server-bind"
                  />
                </label>
              </div>
              <label className="block space-y-1">
                <span className={MUTED}>Host address</span>
                <input
                  className={INPUT}
                  value={hostAddress}
                  placeholder={
                    isRemoteContext(context) ? `remote-host:${port || "8443"}` : localAddress(port)
                  }
                  onChange={(e) => {
                    setAddressEdited(true);
                    setHostAddress(e.target.value);
                  }}
                  data-test="server-host-address"
                />
              </label>
              <label className="block space-y-1">
                <span className={MUTED}>Image (blank: this Writer release)</span>
                <input
                  className={INPUT}
                  value={image}
                  onChange={(e) => setImage(e.target.value)}
                  data-test="server-image"
                />
              </label>
              <div className="flex items-center justify-between gap-2 pt-1">
                <button type="button" className={BUTTON} onClick={onClose}>
                  Cancel
                </button>
                <button
                  type="button"
                  className={BUTTON}
                  data-test="server-next"
                  onClick={() => setStep(1)}
                >
                  Next
                </button>
              </div>
            </>
          )}
        </div>
      )}

      {step === 1 && (
        <div className="space-y-3" data-test="server-step-start">
          <p className={MUTED}>
            {name || "Writer server"} · {bind}:{port || "8443"}
            {context ? ` · ${context}` : ""}
          </p>
          {startBusy ? (
            <p className={MUTED} data-test="server-starting">
              Starting…
            </p>
          ) : (
            startError && (
              <p role="alert" className="flex items-baseline gap-2 text-[13px]">
                <span>{startError}</span>
                <button
                  type="button"
                  className="underline"
                  disabled={logsBusy}
                  data-test="server-show-logs"
                  onClick={() => void showLogs()}
                >
                  {logsBusy ? "Loading…" : logs === null ? "Show logs" : "Hide logs"}
                </button>
              </p>
            )
          )}
          {logsBusy && (
            <p className={MUTED} data-test="server-logs-loading">
              Loading logs…
            </p>
          )}
          {logs !== null && !logsBusy && (
            <pre
              data-test="server-container-logs"
              className="max-h-40 overflow-auto whitespace-pre-wrap rounded-lg border border-[var(--border-subtle)] p-2 text-[11px] text-[var(--text-muted)]"
            >
              {logs || "(no logs)"}
            </pre>
          )}
          <div className="flex items-center justify-between gap-2">
            <button
              type="button"
              className={BUTTON}
              disabled={startBusy}
              onClick={() => setStep(0)}
            >
              Back
            </button>
            <button
              type="button"
              className={BUTTON}
              data-test="server-start"
              disabled={startBusy}
              onClick={() => void start()}
            >
              {startBusy ? "Starting…" : "Start and pair"}
            </button>
          </div>
        </div>
      )}

      {step === 2 && host && (
        <div className="space-y-3" data-test="server-step-agents">
          {infoError && (
            <p role="alert" className="text-[13px]">
              {infoError}
            </p>
          )}
          {BACKENDS.map((b) => {
            const a = agent(b.id);
            const version = a?.version ? `v${a.version}` : null;
            return (
              <div
                key={b.id}
                className="flex items-center justify-between gap-3 rounded-lg border border-[var(--border-subtle)] px-3 py-2"
                data-test={`server-agent-${b.id}`}
              >
                <label className="flex items-center gap-2 text-[13px] text-[var(--text-primary)]">
                  <input
                    type="checkbox"
                    checked={chosen[b.id]}
                    onChange={(e) => setChosen((c) => ({ ...c, [b.id]: e.target.checked }))}
                  />
                  <span>{b.label}</span>
                  <span className={MUTED}>
                    {!info
                      ? "Checking…"
                      : a?.installed
                        ? `${version ?? "installed"}${a.versionIssue ? ` · ${a.versionIssue}` : ""}`
                        : "Not installed"}
                  </span>
                </label>
                <button
                  type="button"
                  className={BUTTON}
                  disabled={agentBusy !== null}
                  data-test={`server-agent-install-${b.id}`}
                  onClick={() => void install(b.id, Boolean(a?.installed))}
                >
                  {agentBusy === b.id
                    ? a?.installed
                      ? "Updating…"
                      : "Installing…"
                    : !a?.installed
                      ? "Install"
                      : "Update"}
                </button>
              </div>
            );
          })}
          <div className="flex items-center justify-end gap-2">
            <button
              type="button"
              className={BUTTON}
              data-test="server-agents-next"
              onClick={() => setStep(3)}
            >
              Next
            </button>
          </div>
        </div>
      )}

      {step === 3 && host && (
        <div className="space-y-3" data-test="server-step-logins">
          {BACKENDS.filter((b) => chosen[b.id]).map((b) => (
            <div
              key={b.id}
              className="flex items-center justify-between gap-3 rounded-lg border border-[var(--border-subtle)] px-3 py-2"
              data-test={`server-login-${b.id}`}
            >
              <div className="text-[13px] text-[var(--text-primary)]">
                {b.label}{" "}
                <span className={MUTED}>{configured[b.id] ? "Configured" : "Not configured"}</span>
              </div>
              <button
                type="button"
                className={BUTTON}
                disabled={loginBusy !== null}
                data-test={`server-login-forward-${b.id}`}
                onClick={() => void forward(b.id)}
              >
                {loginBusy === b.id
                  ? "Signing in…"
                  : b.id === "claude"
                    ? "Sign in to Claude Code"
                    : "Send OpenCode login"}
              </button>
            </div>
          ))}
          {loginError && (
            <p role="alert" className="text-[13px]">
              {loginError}
            </p>
          )}
          <div className="flex items-center justify-between gap-2">
            <button type="button" className={BUTTON} onClick={() => setStep(2)}>
              Back
            </button>
            <button
              type="button"
              className={BUTTON}
              data-test="server-logins-next"
              onClick={() => setStep(4)}
            >
              Next
            </button>
          </div>
        </div>
      )}

      {step === 4 && host && (
        <div className="space-y-3" data-test="server-step-done">
          <p className="text-[13px] text-[var(--text-primary)]">
            {host.name} · {infoError ? "Not connected" : info ? "Connected" : "Connecting…"}
          </p>
          {infoError ? (
            <p role="alert" className="text-[13px]" data-test="server-done-error">
              {infoError}
            </p>
          ) : (
            info && (
              <>
                <p className={MUTED}>
                  Vault {info.vault} · Writer {info.version}
                </p>
                <p className={MUTED} data-test="server-done-agents">
                  {agentSummary(info.agents)}
                </p>
                <p className={MUTED} data-test="server-done-gateway">
                  {gatewaySummary(info.gateway)}
                </p>
              </>
            )
          )}
          <div className="flex items-center justify-end gap-2">
            <button
              type="button"
              className={BUTTON}
              data-test="server-done"
              onClick={() => onDone(host)}
            >
              Done
            </button>
          </div>
        </div>
      )}
    </ModalShell>
  );
}
