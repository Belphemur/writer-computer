// The setup wizard (SPECs/server-mode-spec.md §5.2): Docker target → start and pair → agents →
// logins → done. One pending state at a time (a repeated click does nothing), failures show a
// reason and "Show logs", and closing never waits on an unreachable host.
import { useCallback, useEffect, useRef, useState } from "react";
import { MODAL_PANEL, ModalShell } from "@/components/modal-shell";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { logger, describeError } from "@/lib/logger";
import { openExternal } from "@/lib/link-activation";
import * as ipc from "../ipc";
import { BACKEND_LABELS, agentSummary, gatewaySummary } from "../lib/host-summary";

const STEPS = [
  "Docker target",
  "Start and pair",
  "Agents",
  "Logins",
  "Matrix gateway",
  "Done",
] as const;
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

type BufferedLoginEvent =
  | { kind: "output"; payload: ipc.LoginOutputPayload }
  | { kind: "finished"; payload: ipc.LoginFinishedPayload };

const MAX_BUFFERED_LOGIN_EVENTS = 64;

const bufferLoginEvent = (buffer: BufferedLoginEvent[], event: BufferedLoginEvent) => {
  if (buffer.length >= MAX_BUFFERED_LOGIN_EVENTS) buffer.shift();
  buffer.push(event);
};

const LOCAL_BIND = "127.0.0.1";
const REMOTE_BIND = "0.0.0.0";
const localAddress = (port: string) => `127.0.0.1:${port || "8443"}`;

export function ServerSetupDialog({
  onClose,
  onDone,
  onHostsChanged,
}: {
  onClose: () => void;
  onDone: (host: ipc.HostRecord) => void;
  onHostsChanged?: () => void;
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
  const [installError, setInstallError] = useState<string | null>(null);
  const [chosen, setChosen] = useState<Record<Backend, boolean>>({
    claude: true,
    opencode: true,
  });
  const [agentBusy, setAgentBusy] = useState<string | null>(null);
  const [loginBusy, setLoginBusy] = useState<string | null>(null);
  const [loginError, setLoginError] = useState<string | null>(null);
  const [claudeLogin, setClaudeLogin] = useState<{
    id: string | null;
    output: string;
    input: string;
    running: boolean;
  } | null>(null);
  const claudeRef = useRef<{ id: string | null; running: boolean }>({
    id: null,
    running: false,
  });
  const loginBufferRef = useRef<BufferedLoginEvent[]>([]);
  const claudeRunning = claudeLogin?.running ?? false;
  const [configured, setConfigured] = useState<Record<Backend, boolean>>({
    claude: false,
    opencode: false,
  });
  // Matrix gateway (optional step 5, SPECs/server-mode-spec.md §5.2): the bot password/access
  // token are typed once, sent with gateway.login and cleared; never stored, logged or emitted.
  const [gwHomeserver, setGwHomeserver] = useState("");
  const [gwUser, setGwUser] = useState("");
  const [gwPassword, setGwPassword] = useState("");
  const [gwToken, setGwToken] = useState("");
  const [gwBusy, setGwBusy] = useState<string | null>(null);
  const gwBusyRef = useRef<string | null>(null);
  const [gwError, setGwError] = useState<string | null>(null);
  const [gwStatus, setGwStatus] = useState<ipc.GatewayStatusData | null>(null);
  const [gwConfig, setGwConfig] = useState<ipc.ConfigView | null>(null);
  const [gwProject, setGwProject] = useState("");
  const [gwAgent, setGwAgent] = useState("");
  const [gwPairing, setGwPairing] = useState<ipc.GatewayPairingReply | null>(null);

  useEffect(() => {
    let live = true;
    void ipc
      .dockerInfo()
      .then((d) => {
        if (!live) return;
        setDocker(d);
        if (!d.found) return;
        // preselect the current context by name (default listed like any other context)
        const current =
          d.contexts.find((c) => c.current) ?? d.contexts.find((c) => c.name === "default");
        const name = current?.name ?? "default";
        setContext(name);
        const local = current ? current.local : name === "default";
        setHostAddress(local ? localAddress("8443") : "");
        setBind(local ? LOCAL_BIND : REMOTE_BIND);
      })
      .catch((e) => live && setDockerError(message(e)));
    return () => {
      live = false;
    };
  }, []);

  /** Locality comes from the Rust-computed endpoint flag on the listed context (B10). */
  const contextLocal = (value: string) => {
    const name = value.trim() || "default";
    const hit = docker?.contexts.find((c) => c.name === name);
    return hit ? hit.local : name === "default";
  };

  const refreshInfo = useCallback(async (id: string) => {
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
  }, []);

  const applyLoginOutput = useCallback((p: ipc.LoginOutputPayload) => {
    setClaudeLogin((s) => {
      if (!s || !s.running || s.id !== p.loginId) return s;
      const output = s.output + p.text;
      return {
        ...s,
        output: output.length > 64 * 1024 ? output.slice(output.length - 64 * 1024) : output,
      };
    });
  }, []);

  const applyLoginFinished = useCallback(
    (p: ipc.LoginFinishedPayload, hostId: string) => {
      claudeRef.current = { id: null, running: false };
      if (p.backend !== "claude") return;
      if (p.ok) {
        setConfigured((c) => ({ ...c, claude: true }));
        setClaudeLogin(null);
        setLoginError(null);
        void refreshInfo(hostId);
      } else {
        setClaudeLogin((s) => (s ? { ...s, running: false, id: p.loginId } : s));
        setLoginError(p.error ?? "the login failed");
      }
    },
    [refreshInfo],
  );

  const start = async () => {
    if (startBusy) return;
    const portNumber = Number(port) || 8443;
    const trimmedContext = context.trim();
    const local = contextLocal(context);
    const address = hostAddress.trim() || (local ? localAddress(port) : "");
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
        context: trimmedContext || "default",
        vaultPath: vaultPath.trim() || null,
        vaultVolume: vaultPath.trim() ? null : vaultVolume.trim() || null,
        dataVolume: null,
        port: portNumber,
        bind: bind.trim() || (local ? LOCAL_BIND : REMOTE_BIND),
        address,
        image: image.trim() || null,
      });
      setHost(record);
      setStep(2);
      onHostsChanged?.();
      await refreshInfo(record.id);
    } catch (e) {
      logger.warn("server", "starting the server failed");
      setStartError(message(e));
      onHostsChanged?.();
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
      setHostAddress(contextLocal(context) ? localAddress(value) : "");
    }
  };

  const changeContext = (next: string) => {
    setContext(next);
    const local = contextLocal(next);
    if (!addressEdited) setHostAddress(local ? localAddress(port) : "");
    if (!bindEdited) setBind(local ? LOCAL_BIND : REMOTE_BIND);
  };

  const install = async (backend: Backend, update: boolean) => {
    if (!host || agentBusy) return;
    setAgentBusy(backend);
    setInstallError(null);
    try {
      await ipc.agentsInstall(host.id, backend, update);
      await refreshInfo(host.id);
    } catch (e) {
      setInstallError(message(e));
    } finally {
      setAgentBusy(null);
    }
  };

  const forward = async (backend: Backend) => {
    if (!host || loginBusy || claudeRef.current.running || backend !== "opencode") return;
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

  const startClaude = async () => {
    if (!host || loginBusy || claudeRef.current.running) return;
    loginBufferRef.current = [];
    claudeRef.current = { id: null, running: true };
    setLoginError(null);
    setClaudeLogin({ id: null, output: "", input: "", running: true });
    try {
      const loginId = await ipc.loginStart(host.id, "claude");
      if (!claudeRef.current.running) {
        loginBufferRef.current = [];
        void ipc.loginStop(loginId).catch(() => {});
        return;
      }
      claudeRef.current.id = loginId;
      setClaudeLogin((s) => (s && s.running ? { ...s, id: loginId } : s));
      const buffered = loginBufferRef.current;
      loginBufferRef.current = [];
      // apply the buffered output first, then the finish (issue #121 S14): a login that failed
      // before its id resolved still shows what it printed
      for (const event of buffered) {
        if (event.kind === "output" && event.payload.loginId === loginId) {
          applyLoginOutput(event.payload);
        }
      }
      const finished = buffered.find(
        (e): e is Extract<BufferedLoginEvent, { kind: "finished" }> =>
          e.kind === "finished" && e.payload.loginId === loginId,
      );
      if (finished) {
        applyLoginFinished(finished.payload, host.id);
      }
    } catch (e) {
      logger.warn("server", "starting the Claude login failed");
      const buffered = loginBufferRef.current;
      loginBufferRef.current = [];
      const output = buffered
        .filter((event) => event.kind === "output")
        .map((event) => (event as Extract<BufferedLoginEvent, { kind: "output" }>).payload.text)
        .join("");
      claudeRef.current = { id: null, running: false };
      setClaudeLogin((s) =>
        s
          ? {
              ...s,
              running: false,
              output: output.length > 64 * 1024 ? output.slice(output.length - 64 * 1024) : output,
            }
          : s,
      );
      setLoginError(message(e));
    }
  };

  const stopClaude = () => {
    const active = claudeRef.current;
    claudeRef.current = { id: null, running: false };
    loginBufferRef.current = [];
    setClaudeLogin(null);
    if (active.id) void ipc.loginStop(active.id).catch(() => {});
  };

  const sendLoginLine = async () => {
    const current = claudeLogin;
    if (!current || !current.running || current.id === null) return;
    const line = current.input.trim();
    if (!line) return;
    setClaudeLogin((s) => (s ? { ...s, input: "" } : s));
    try {
      await ipc.loginInput(current.id, line);
    } catch (e) {
      setLoginError(message(e));
    }
  };

  useEffect(() => {
    if (!host) return;
    let live = true;
    const offs: (() => void)[] = [];
    const track = (pending: Promise<() => void>) => {
      void pending.then((off) => {
        if (live) offs.push(off);
        else off();
      });
    };
    track(
      ipc.listenLoginOutput((p) => {
        const current = claudeRef.current;
        if (!current.running) return;
        if (current.id === null) {
          bufferLoginEvent(loginBufferRef.current, { kind: "output", payload: p });
          return;
        }
        if (p.loginId !== current.id) return;
        applyLoginOutput(p);
      }),
    );
    track(
      ipc.listenLoginFinished((p) => {
        const current = claudeRef.current;
        if (!current.running) return;
        if (current.id === null) {
          bufferLoginEvent(loginBufferRef.current, { kind: "finished", payload: p });
          return;
        }
        if (p.loginId !== current.id) return;
        applyLoginFinished(p, host.id);
      }),
    );
    return () => {
      live = false;
      for (const off of offs) off();
    };
  }, [host, applyLoginFinished, applyLoginOutput]);

  useEffect(
    () => () => {
      const active = claudeRef.current;
      claudeRef.current = { id: null, running: false };
      loginBufferRef.current = [];
      if (active.running && active.id) void ipc.loginStop(active.id).catch(() => {});
    },
    [],
  );

  const refreshGateway = useCallback(async (hostId: string, loadConfig = true) => {
    if (loadConfig) {
      try {
        const config = await ipc.gatewayConfigGet(hostId);
        setGwConfig(config);
        setGwHomeserver((v) => v || config.homeserver || "");
        setGwUser((v) => v || config.botUser || "");
        setGwProject(config.defaultProject ?? "");
        setGwAgent(config.defaultAgent ?? "");
      } catch (e) {
        setGwError(message(e));
      }
    }
    try {
      const status = await ipc.gatewayStatus(hostId);
      setGwStatus(status);
    } catch (e) {
      setGwError(message(e));
    }
  }, []);

  useEffect(() => {
    if (step !== 4 || !host) return;
    let live = true;
    void (async () => {
      try {
        const config = await ipc.gatewayConfigGet(host.id);
        if (!live) return;
        setGwConfig(config);
        setGwHomeserver((v) => v || config.homeserver || "");
        setGwUser((v) => v || config.botUser || "");
        setGwProject(config.defaultProject ?? "");
        setGwAgent(config.defaultAgent ?? "");
      } catch (e) {
        if (live) setGwError(message(e));
      }
      try {
        const status = await ipc.gatewayStatus(host.id);
        if (live) setGwStatus(status);
      } catch (e) {
        if (live) setGwError(message(e));
      }
    })();
    return () => {
      live = false;
    };
  }, [step, host]);

  // A fresh host has `features.gateway.enabled` off: the gateway control commands answer
  // "the gateway is turned off" until the wizard turns the feature on through `config.set`
  // (which works while the feature is off and writes `enabled` last in one atomic batch).
  const ensureGatewayEnabled = async (): Promise<boolean> => {
    if (!host) return false;
    if (gwConfig?.enabled === true) return true;
    const saved = await ipc.gatewayConfigSet(host.id, {
      enabled: true,
      homeserver: gwHomeserver.trim(),
      botUser: gwUser.trim(),
    });
    setGwConfig(saved);
    return saved.enabled === true;
  };

  const gatewayEnable = async () => {
    if (!host || gwBusyRef.current) return;
    gwBusyRef.current = "enable";
    setGwBusy("enable");
    setGwError(null);
    try {
      if (!(await ensureGatewayEnabled())) {
        throw new Error("the gateway could not be enabled");
      }
      await refreshGateway(host.id, false);
    } catch (e) {
      setGwError(message(e));
    } finally {
      gwBusyRef.current = null;
      setGwBusy(null);
    }
  };

  const gatewayLogin = async () => {
    if (!host || gwBusyRef.current) return;
    gwBusyRef.current = "login";
    setGwBusy("login");
    setGwError(null);
    const password = gwPassword;
    const accessToken = gwToken;
    // the fields are sent once and cleared; no copy is kept in the dialog
    setGwPassword("");
    setGwToken("");
    try {
      if (!(await ensureGatewayEnabled())) {
        throw new Error("the gateway could not be enabled");
      }
      await ipc.gatewayLogin(
        host.id,
        gwHomeserver.trim(),
        gwUser.trim(),
        password.trim() || null,
        accessToken.trim() || null,
      );
      await refreshGateway(host.id, false);
    } catch (e) {
      setGwError(message(e));
    } finally {
      gwBusyRef.current = null;
      setGwBusy(null);
    }
  };

  const gatewayPair = async () => {
    if (!host || gwBusyRef.current) return;
    gwBusyRef.current = "pair";
    setGwBusy("pair");
    setGwError(null);
    try {
      if (!(await ensureGatewayEnabled())) {
        throw new Error("the gateway could not be enabled");
      }
      setGwPairing(await ipc.gatewayPairingCode(host.id));
      await refreshGateway(host.id, false);
    } catch (e) {
      setGwError(message(e));
    } finally {
      gwBusyRef.current = null;
      setGwBusy(null);
    }
  };

  const gatewayVerify = async (accept: boolean) => {
    const flowId = gwStatus?.sas?.flowId;
    if (!host || gwBusyRef.current || !flowId) return;
    gwBusyRef.current = accept ? "verify-accept" : "verify-reject";
    setGwBusy(accept ? "verify-accept" : "verify-reject");
    setGwError(null);
    try {
      if (accept) await ipc.gatewayVerificationAccept(host.id, flowId);
      else await ipc.gatewayVerificationReject(host.id, flowId);
      await refreshGateway(host.id, false);
    } catch (e) {
      setGwError(message(e));
    } finally {
      gwBusyRef.current = null;
      setGwBusy(null);
    }
  };

  const gatewaySaveDefaults = async () => {
    if (!host || gwBusyRef.current) return;
    gwBusyRef.current = "save";
    setGwBusy("save");
    setGwError(null);
    try {
      const saved = await ipc.gatewayConfigSet(host.id, {
        defaultProject: gwProject.trim(),
        defaultAgent: gwAgent.trim(),
      });
      setGwConfig(saved);
      await refreshGateway(host.id, false);
    } catch (e) {
      setGwError(message(e));
    } finally {
      gwBusyRef.current = null;
      setGwBusy(null);
    }
  };

  const agent = (backend: Backend) => info?.agents?.find((a) => a.backend === backend);
  return (
    <ModalShell
      onClose={() => {
        stopClaude();
        onClose();
      }}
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
                  options={
                    docker.contexts.length
                      ? docker.contexts.map((c) => ({ value: c.name, label: c.name }))
                      : [{ value: "default", label: "default" }]
                  }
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
                {vaultPath.trim() && (
                  <p className="text-[12px] text-[var(--text-muted)]" data-test="server-vault-note">
                    Writer will set this folder's group to writer-agent and make it group-writable.
                  </p>
                )}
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
                    contextLocal(context) ? localAddress(port) : `remote-host:${port || "8443"}`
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
          {info?.warning && (
            <p role="alert" className="text-[13px]" data-test="server-warning">
              {info.warning}
            </p>
          )}
          {installError && (
            <p role="alert" className="text-[13px]" data-test="server-install-error">
              {installError}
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
                disabled={loginBusy !== null || claudeRunning}
                data-test={`server-login-forward-${b.id}`}
                onClick={() => (b.id === "claude" ? void startClaude() : void forward(b.id))}
              >
                {b.id === "claude"
                  ? claudeRunning
                    ? "Signing in…"
                    : "Sign in to Claude Code"
                  : loginBusy === b.id
                    ? "Signing in…"
                    : "Send OpenCode login"}
              </button>
            </div>
          ))}
          {claudeLogin && (
            <div className="space-y-2" data-test="server-login-stream">
              <pre
                data-test="server-login-output"
                className="max-h-40 overflow-auto whitespace-pre-wrap rounded-lg border border-[var(--border-subtle)] p-2 text-[11px] text-[var(--text-muted)]"
              >
                {claudeLogin.output || "(waiting for output)"}
              </pre>
              {claudeLogin.running && (
                <div className="flex items-center gap-2">
                  <input
                    className={INPUT}
                    value={claudeLogin.input}
                    placeholder="Paste the code"
                    onChange={(e) =>
                      setClaudeLogin((s) => (s ? { ...s, input: e.target.value } : s))
                    }
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        void sendLoginLine();
                      }
                    }}
                    data-test="server-login-input"
                  />
                  <button
                    type="button"
                    className={BUTTON}
                    disabled={claudeLogin.id === null || claudeLogin.input.trim() === ""}
                    data-test="server-login-send"
                    onClick={() => void sendLoginLine()}
                  >
                    Send
                  </button>
                  <button
                    type="button"
                    className={BUTTON}
                    data-test="server-login-stop"
                    onClick={stopClaude}
                  >
                    Stop
                  </button>
                </div>
              )}
            </div>
          )}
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
        <div className="space-y-3" data-test="server-step-gateway">
          {gwError && (
            <p role="alert" className="text-[13px]" data-test="server-gateway-error">
              {gwError}
            </p>
          )}
          <p className="text-[13px] text-[var(--text-primary)]" data-test="server-gateway-state">
            Gateway: {gwStatus?.state ?? "…"}
          </p>
          <div className="flex items-center justify-between gap-2">
            <p className={MUTED} data-test="server-gateway-enabled">
              Gateway feature: {gwConfig === null ? "…" : gwConfig.enabled ? "enabled" : "off"}
            </p>
            {gwConfig !== null && !gwConfig.enabled && (
              <button
                type="button"
                className={BUTTON}
                disabled={gwBusy !== null || !gwHomeserver.trim() || !gwUser.trim()}
                data-test="server-gateway-enable"
                onClick={() => void gatewayEnable()}
              >
                {gwBusy === "enable" ? "Enabling…" : "Enable gateway"}
              </button>
            )}
          </div>
          <label className="block space-y-1">
            <span className={MUTED}>Homeserver URL</span>
            <input
              className={INPUT}
              value={gwHomeserver}
              placeholder="https://matrix.example"
              onChange={(e) => setGwHomeserver(e.target.value)}
              data-test="server-gateway-homeserver"
            />
          </label>
          <label className="block space-y-1">
            <span className={MUTED}>Bot user id</span>
            <input
              className={INPUT}
              value={gwUser}
              placeholder="@writer:example"
              onChange={(e) => setGwUser(e.target.value)}
              data-test="server-gateway-user"
            />
          </label>
          <div className="flex gap-3">
            <label className="block flex-1 space-y-1">
              <span className={MUTED}>Password</span>
              <input
                type="password"
                autoComplete="off"
                className={INPUT}
                value={gwPassword}
                onChange={(e) => setGwPassword(e.target.value)}
                data-test="server-gateway-password"
              />
            </label>
            <label className="block flex-1 space-y-1">
              <span className={MUTED}>Access token</span>
              <input
                type="password"
                autoComplete="off"
                className={INPUT}
                value={gwToken}
                onChange={(e) => setGwToken(e.target.value)}
                data-test="server-gateway-token"
              />
            </label>
          </div>
          <div className="flex items-center justify-between gap-2">
            <button
              type="button"
              className={BUTTON}
              disabled={
                gwBusy !== null ||
                gwConfig?.enabled !== true ||
                !gwHomeserver.trim() ||
                !gwUser.trim()
              }
              data-test="server-gateway-login"
              onClick={() => void gatewayLogin()}
            >
              {gwBusy === "login" ? "Logging in…" : "Log in"}
            </button>
            <button
              type="button"
              className={BUTTON}
              disabled={gwBusy !== null || gwConfig?.enabled !== true}
              data-test="server-gateway-pair"
              onClick={() => void gatewayPair()}
            >
              {gwBusy === "pair" ? "Pairing…" : "Pair my account"}
            </button>
          </div>
          {gwPairing && (
            <p className={MUTED} data-test="server-gateway-pairing">
              Send <code data-test="server-gateway-pairing-code">/pair {gwPairing.code}</code> from
              your Matrix account to the bot.
            </p>
          )}
          {gwStatus?.sas && (
            <div
              className="space-y-1 rounded-lg border border-[var(--border-subtle)] p-2"
              data-test="server-gateway-sas"
            >
              <p className={MUTED}>
                {gwStatus.sas.emojiLine ||
                  gwStatus.sas.emojis.map((e) => e.symbol).join(" ") ||
                  "Verify this device"}
              </p>
              {gwStatus.sas.emojis.length > 0 && (
                <p className="text-[12px] text-[var(--text-muted)]">
                  {gwStatus.sas.emojis.map((e) => `${e.symbol} ${e.description}`).join(" · ")}
                </p>
              )}
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  className={BUTTON}
                  disabled={gwBusy !== null || !gwStatus.sas.flowId}
                  data-test="server-gateway-verify-accept"
                  onClick={() => void gatewayVerify(true)}
                >
                  {gwBusy === "verify-accept" ? "Confirming…" : "Accept"}
                </button>
                <button
                  type="button"
                  className={BUTTON}
                  disabled={gwBusy !== null || !gwStatus.sas.flowId}
                  data-test="server-gateway-verify-reject"
                  onClick={() => void gatewayVerify(false)}
                >
                  Reject
                </button>
              </div>
            </div>
          )}
          <div className="flex gap-3">
            <label className="block flex-1 space-y-1">
              <span className={MUTED}>Default project</span>
              <input
                className={INPUT}
                value={gwProject}
                onChange={(e) => setGwProject(e.target.value)}
                data-test="server-gateway-default-project"
              />
            </label>
            <label className="block flex-1 space-y-1">
              <span className={MUTED}>Default agent</span>
              <input
                className={INPUT}
                value={gwAgent}
                onChange={(e) => setGwAgent(e.target.value)}
                data-test="server-gateway-default-agent"
              />
            </label>
          </div>
          <button
            type="button"
            className={BUTTON}
            disabled={gwBusy !== null || gwConfig === null}
            data-test="server-gateway-save-defaults"
            onClick={() => void gatewaySaveDefaults()}
          >
            {gwBusy === "save" ? "Saving…" : "Save defaults"}
          </button>
          <div className="flex items-center justify-between gap-2">
            <button type="button" className={BUTTON} onClick={() => setStep(3)}>
              Back
            </button>
            <button
              type="button"
              className={BUTTON}
              data-test="server-gateway-next"
              onClick={() => setStep(5)}
            >
              Next
            </button>
          </div>
        </div>
      )}

      {step === 5 && host && (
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
