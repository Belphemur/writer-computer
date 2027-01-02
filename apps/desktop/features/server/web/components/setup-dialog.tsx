// The setup dialog (SPECs/server-mode-spec.md §5.2): Docker target → start and pair → Git → agents →
// logins → MCP servers → Matrix gateway → done, and for a server that already exists the same steps from Agents
// (or the one its row names) on. One pending state at a time (a repeated click does nothing),
// failures show a reason and "Show logs", and closing never waits on an unreachable host.
import { useCallback, useEffect, useRef, useState } from "react";
import { MODAL_PANEL, ModalShell } from "@/components/modal-shell";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { errorMessage } from "@/lib/error-message";
import { logger } from "@/lib/logger";
import { confirmAction } from "@/lib/tauri";
import { newestQuestion } from "@/lib/newest";
import { sentSecretErrorText } from "@/lib/secrets-client";
import { openExternal } from "@/lib/link-activation";
import * as ipc from "../ipc";
import {
  agentSummary,
  backendLabel,
  gatewaySummary,
  hostTrouble,
  runnableBackends,
  TONE_CLASS,
} from "../lib/host-summary";
import { phaseLabel, withStartProgress, type StartPhase } from "../lib/start-progress";
import { useIsOpen } from "../lib/state";
import { ANOTHER_ACTION, BUTTON, INPUT, MUTED } from "../lib/ui";
import { useUnusedContexts } from "../hooks/use-server-work";
import { contextMade, contextSettled } from "../stores/server-work-store";
import { GatewayStep } from "./gateway-step";
import { McpStep } from "./mcp-step";
import { GitStep } from "./git-step";
import { RemoteTarget } from "./remote-target";
import { StartFailure } from "./start-failure";
import { DataPlace, TargetChoice, UnusedContext, VaultPlace } from "./target-facts";

const STEPS = [
  "Docker target",
  "Start and pair",
  "Git",
  "Agents",
  "Logins",
  "MCP servers",
  "Matrix gateway",
  "Done",
] as const;
const at = (name: (typeof STEPS)[number]) => STEPS.indexOf(name);
/** Where a server that already exists enters the dialog. */
export const GIT_STEP = at("Git");
export const AGENTS_STEP = at("Agents");
const LOGINS_STEP = at("Logins");
export const MCP_STEP = at("MCP servers");
export const GATEWAY_STEP = at("Matrix gateway");
const DONE_STEP = at("Done");

type LoginJob = "send" | "token" | `sign-out:${string}`;

/** The last address a login printed: the page the user has to open. */
const loginUrl = (output: string) => output.match(/https:\/\/[!-~]+/g)?.slice(-1)[0] ?? null;

type BufferedLoginEvent =
  | { kind: "output"; payload: ipc.LoginOutput }
  | { kind: "finished"; payload: ipc.LoginFinished };

const MAX_BUFFERED_LOGIN_EVENTS = 64;

const bufferLoginEvent = (buffer: BufferedLoginEvent[], event: BufferedLoginEvent) => {
  if (buffer.length >= MAX_BUFFERED_LOGIN_EVENTS) buffer.shift();
  buffer.push(event);
};

const LOCAL_BIND = "127.0.0.1";
const REMOTE_BIND = "0.0.0.0";
const localAddress = (port: string) => `127.0.0.1:${port || "8443"}`;
/** Where a new server is reached: here, on the machine that was checked, or for the user to say. */
const defaultAddress = (local: boolean, machine: string | undefined, port: string) =>
  local ? localAddress(port) : machine ? `${machine}:${port || "8443"}` : "";
/** The Docker context a field names: what Docker, the app and the progress events know it by. */
const contextName = (typed: string) => typed.trim() || "default";

export function ServerSetupDialog({
  host: existing,
  step: firstStep = AGENTS_STEP,
  onClose,
  onDone,
  onHostsChanged,
  onFailedLate,
}: {
  /** A server that is already paired: opens at `step`, and nothing is started. */
  host?: ipc.HostRecord;
  step?: number;
  onClose: () => void;
  onDone: (host: ipc.HostRecord) => void;
  onHostsChanged?: () => void;
  /** The start failed after this dialog was closed. */
  onFailedLate?: (text: string, context: string) => void;
}) {
  const isOpen = useIsOpen();
  const [step, setStep] = useState(existing ? firstStep : 0);
  const [docker, setDocker] = useState<ipc.DockerInfo | null>(null);
  const [dockerError, setDockerError] = useState<string | null>(null);
  const [name, setName] = useState("Writer server");
  const [context, setContext] = useState("");
  const target = contextName(context);
  const [vaultPath, setVaultPath] = useState("");
  const [vaultVolume, setVaultVolume] = useState<string>(ipc.vaultVolume);
  const [secretsSource, setSecretsSource] = useState("");
  const [port, setPort] = useState("8443");
  const [bind, setBind] = useState(LOCAL_BIND);
  const [bindEdited, setBindEdited] = useState(false);
  const [hostAddress, setHostAddress] = useState(localAddress("8443"));
  const [addressEdited, setAddressEdited] = useState(false);
  const [image, setImage] = useState("");
  const [startBusy, setStartBusy] = useState(false);
  /** "Another machine" asks for its address. */
  const [adding, setAdding] = useState(false);
  /** The machines reached from here, by the context that was made for each. */
  const [machines, setMachines] = useState<Record<string, string>>({});
  const unusedContexts = useUnusedContexts();
  const [machineWarning, setMachineWarning] = useState<string | null>(null);
  const [stopBusy, setStopBusy] = useState(false);
  /** Why the last Stop did not end the start. */
  const [stopError, setStopError] = useState<string | null>(null);
  /** The last start ended because the user stopped it. */
  const [stopped, setStopped] = useState(false);
  const [phase, setPhase] = useState<StartPhase | null>(null);
  const [startError, setStartError] = useState<string | null>(null);
  const [host, setHost] = useState<ipc.HostRecord | null>(existing ?? null);
  const [info, setInfo] = useState<ipc.HostInfo | null>(null);
  const [infoError, setInfoError] = useState<string | null>(null);
  const [installError, setInstallError] = useState<string | null>(null);
  const [skipped, setSkipped] = useState<Record<string, boolean>>({});
  const [agentBusy, setAgentBusy] = useState<string | null>(null);
  /** The one thing being done to a login; the ref is the truth, for a click that comes before the
   *  render. */
  const [loginBusy, setLoginBusy] = useState<LoginJob | null>(null);
  const loginBusyRef = useRef(false);
  /** What a sign-out left for the user to do on the server. */
  const [signOutNote, setSignOutNote] = useState<{ backend: string; text: string } | null>(null);
  const [loginError, setLoginError] = useState<string | null>(null);
  const [claudeLogin, setClaudeLogin] = useState<{
    id: string | null;
    output: string;
    input: string;
    running: boolean;
  } | null>(null);
  /** The login that runs now, a new object for each: a stopped one is known by it. */
  const claudeRef = useRef<{ id: string | null; running: boolean }>({
    id: null,
    running: false,
  });
  const loginBufferRef = useRef<BufferedLoginEvent[]>([]);
  const claudeRunning = claudeLogin?.running ?? false;
  const [configured, setConfigured] = useState<Record<string, boolean>>({});

  useEffect(() => {
    if (existing) return;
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
      .catch((e) => live && setDockerError(errorMessage(e)));
    return () => {
      live = false;
    };
  }, [existing]);

  /** Locality comes from the Rust-computed endpoint flag on the listed context (B10). */
  const contextLocal = (value: string) => {
    const name = contextName(value);
    const hit = docker?.contexts.find((c) => c.name === name);
    return hit ? hit.local : name === "default";
  };

  const [newestInfo] = useState(() => newestQuestion());
  const refreshInfo = useCallback(
    async (id: string) => {
      const isNewest = newestInfo();
      try {
        const next = await ipc.hostInfo(id);
        if (!isNewest()) return;
        setInfo(next);
        setInfoError(null);
        for (const backend of runnableBackends(next)) {
          const ok = await ipc.credentialsStatus(id, backend).catch(() => false);
          if (!isNewest()) return;
          setConfigured((c) => ({ ...c, [backend]: ok }));
        }
      } catch (e) {
        if (!isNewest()) return;
        setInfo(null);
        setInfoError(errorMessage(e));
      }
    },
    [newestInfo],
  );

  useEffect(() => {
    if (existing) void refreshInfo(existing.id);
  }, [existing, refreshInfo]);

  const applyLoginOutput = useCallback((p: ipc.LoginOutput) => {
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
    (p: ipc.LoginFinished, hostId: string) => {
      claudeRef.current = { id: null, running: false };
      if (p.backend !== "claude") return;
      if (p.ok) {
        setConfigured((c) => ({ ...c, claude: true }));
        setClaudeLogin(null);
        setLoginError(null);
        void refreshInfo(hostId);
      } else {
        setClaudeLogin((s) => (s ? { ...s, running: false, id: p.loginId } : s));
        // the login made a token here and sent it to the server
        setLoginError(p.error ? sentSecretErrorText(p.error) : "the login failed");
      }
    },
    [refreshInfo],
  );

  const start = async () => {
    if (startBusy) return;
    const portNumber = Number(port) || 8443;
    const local = contextLocal(context);
    const address = hostAddress.trim() || (local ? localAddress(port) : "");
    if (!address) {
      setStartError("Host address is required for a remote Docker context");
      return;
    }
    setStartBusy(true);
    setStopped(false);
    setStartError(null);
    try {
      const record = await withStartProgress({ context: target }, setPhase, () =>
        ipc.startAndPair({
          name: name.trim() || "Writer server",
          context: target,
          vaultPath: vaultPath.trim() || null,
          vaultVolume: vaultPath.trim() ? null : vaultVolume.trim() || null,
          secretsSource: secretsSource.trim() || null,
          dataVolume: null,
          port: portNumber,
          bind: bind.trim() || (local ? LOCAL_BIND : REMOTE_BIND),
          address,
          image: image.trim() || null,
        }),
      );
      if (!record) {
        setStopped(true);
        return;
      }
      contextSettled(target);
      setHost(record);
      setStep(GIT_STEP);
      onHostsChanged?.();
      await refreshInfo(record.id);
    } catch (e) {
      logger.warn("server", "starting the server failed");
      if (isOpen()) setStartError(errorMessage(e));
      else onFailedLate?.(errorMessage(e), target);
      onHostsChanged?.();
    } finally {
      setStartBusy(false);
      setStopError(null);
    }
  };

  /** Ends the start under way, whatever it waits for; `start` then says that it was stopped. */
  const stopStart = async () => {
    if (stopBusy) return;
    setStopBusy(true);
    setStopError(null);
    try {
      await ipc.stopSetup(target);
    } catch (e) {
      logger.warn("server", "stopping the setup failed");
      setStopError(errorMessage(e));
    } finally {
      setStopBusy(false);
    }
  };

  const changePort = (value: string) => {
    setPort(value);
    if (!addressEdited) {
      setHostAddress(defaultAddress(contextLocal(context), machines[context], value));
    }
  };

  const applyContext = (next: string, local: boolean, machine: string | undefined) => {
    setAdding(false);
    setMachineWarning(null);
    setContext(next);
    if (!addressEdited) setHostAddress(defaultAddress(local, machine, port));
    if (!bindEdited) setBind(local ? LOCAL_BIND : REMOTE_BIND);
  };
  const changeContext = (next: string) => applyContext(next, contextLocal(next), machines[next]);

  const changeTarget = (remote: boolean) => {
    if (remote) {
      setAdding(true);
      return;
    }
    const locals = docker?.contexts.filter((c) => c.local) ?? [];
    const back = locals.find((c) => c.current) ?? locals[0];
    if (contextLocal(context)) setAdding(false);
    else applyContext(back?.name ?? "default", true, undefined);
  };

  const machineReady = (ready: ipc.DockerContext, machine: string, warning: string | null) => {
    setDocker((d) =>
      d ? { ...d, contexts: [...d.contexts.filter((c) => c.name !== ready.name), ready] } : d,
    );
    setMachines((m) => ({ ...m, [ready.name]: machine }));
    applyContext(ready.name, false, machine);
    setMachineWarning(warning);
  };

  const install = async (backend: string, update: boolean) => {
    if (!host || agentBusy) return;
    setAgentBusy(backend);
    setInstallError(null);
    try {
      await ipc.agentsInstall(host.id, backend, update);
      await refreshInfo(host.id);
    } catch (e) {
      setInstallError(errorMessage(e));
    } finally {
      setAgentBusy(null);
    }
  };

  /** A login is being changed or signed in to: nothing else may touch one. */
  const loginHeld = () => loginBusyRef.current || claudeRef.current.running;

  /** One change of a login at a time (a repeated click does nothing), then every login is read
   *  again. False: another one is under way, and nothing was done. */
  const changeLogin = async (job: LoginJob, change: (hostId: string) => Promise<void>) => {
    if (!host || loginHeld()) return false;
    loginBusyRef.current = true;
    setLoginBusy(job);
    setLoginError(null);
    setSignOutNote(null);
    try {
      await change(host.id);
      await refreshInfo(host.id);
    } catch (e) {
      logger.warn("server", "changing an agent login failed");
      setLoginError(sentSecretErrorText(e));
    } finally {
      loginBusyRef.current = false;
      setLoginBusy(null);
    }
    return true;
  };

  const forward = () =>
    changeLogin("send", async (id) => {
      await ipc.forwardLogin(id, "opencode");
    });

  /** False: a login is under way, and the token was not taken. */
  const saveClaudeToken = (token: string) => {
    if (loginHeld()) return false;
    void changeLogin("token", async (id) => {
      await ipc.credentialsPut(id, "claude", "oauth-token", token);
      setClaudeLogin(null);
    });
    return true;
  };

  const signOut = async (backend: string) => {
    if (!host) return;
    const yes = await confirmAction(
      `Sign ${backendLabel(backend)} out of ${host.name}?`,
      "Sign out",
      `sign-out-server:${host.id}:${backend}`,
    );
    if (yes !== true) return;
    const ran = await changeLogin(`sign-out:${backend}`, async (id) => {
      const note = (await ipc.credentialsDelete(id, backend))?.note;
      setConfigured((c) => ({ ...c, [backend]: false }));
      if (note) setSignOutNote({ backend, text: note });
    });
    // a login began while the question was open: the yes was not applied
    if (!ran) setLoginError(ANOTHER_ACTION);
  };

  const startClaude = async () => {
    if (!host || loginHeld()) return;
    setSignOutNote(null);
    loginBufferRef.current = [];
    const mine: typeof claudeRef.current = { id: null, running: true };
    claudeRef.current = mine;
    setLoginError(null);
    setClaudeLogin({ id: null, output: "", input: "", running: true });
    try {
      const loginId = await ipc.loginStart(host.id, "claude");
      // stopped before its id came, and maybe another one started since (the events that wait are
      // that one's)
      if (claudeRef.current !== mine) {
        void ipc.loginStop(loginId).catch(() => {});
        return;
      }
      mine.id = loginId;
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
      if (claudeRef.current !== mine) return;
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
      setLoginError(errorMessage(e));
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
      setLoginError(errorMessage(e));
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

  const agent = (backend: string) => info?.agents?.find((a) => a.backend === backend);
  const backends = runnableBackends(info);
  const trouble = info && hostTrouble(info);
  const signInUrl = claudeLogin ? loginUrl(claudeLogin.output) : null;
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
          {existing ? `Configure ${existing.name}` : "Set up server"}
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
            <TargetChoice remote={adding || !contextLocal(context)} onChange={changeTarget} />
          )}
          {docker?.found && adding && (
            <>
              <RemoteTarget
                contexts={docker.contexts.filter((c) => !c.local)}
                onPick={changeContext}
                onReady={machineReady}
                onCreated={contextMade}
              />
              <button type="button" className={BUTTON} onClick={onClose}>
                Cancel
              </button>
            </>
          )}
          {docker?.found && !adding && (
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
              {machineWarning && (
                <p role="alert" className="text-[13px]" data-test="server-machine-warning">
                  {machineWarning}
                </p>
              )}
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
                <span className={MUTED}>Vault folder</span>
                <input
                  className={INPUT}
                  value={vaultPath}
                  placeholder="Blank: use a new named volume"
                  onChange={(e) => setVaultPath(e.target.value)}
                  data-test="server-vault-path"
                />
                <VaultPlace
                  folder={vaultPath}
                  volume={vaultVolume}
                  context={context}
                  local={contextLocal(context)}
                />
                {vaultPath.trim() && (
                  <p className="text-[12px] text-[var(--text-muted)]" data-test="server-vault-note">
                    Runs as this folder's owner (1000 if root). Files of other owners become its
                    own.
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
              <label className="block space-y-1">
                <span className={MUTED}>Secrets folder</span>
                <input
                  className={INPUT}
                  value={secretsSource}
                  placeholder="Blank: in the data volume"
                  onChange={(e) => setSecretsSource(e.target.value)}
                  data-test="server-secrets-source"
                />
                <p className="text-[12px] text-[var(--text-muted)]">
                  Not the data volume. Who has this and the passphrase has the server's secrets.
                </p>
              </label>
              <DataPlace context={context} local={contextLocal(context)} />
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
                <span className={MUTED}>Image (blank: this Writer release, amd64 only)</span>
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
              {phaseLabel(phase)}
            </p>
          ) : (
            startError && <StartFailure text={startError} context={target} />
          )}
          {stopError && startBusy && (
            <p role="alert" className="text-[13px]" data-test="server-stop-error">
              {stopError}
            </p>
          )}
          {stopped && !startBusy && (
            <p role="status" className={MUTED} data-test="server-start-stopped">
              Stopped by you.
            </p>
          )}
          <div className="flex items-center justify-between gap-2">
            {startBusy ? (
              <button
                type="button"
                className={BUTTON}
                disabled={stopBusy}
                data-test="server-start-stop"
                onClick={() => void stopStart()}
              >
                {stopBusy ? "Stopping…" : "Stop"}
              </button>
            ) : (
              <button type="button" className={BUTTON} onClick={() => setStep(0)}>
                Back
              </button>
            )}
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

      {step === GIT_STEP && host && (
        <GitStep host={host} onNext={() => setStep(AGENTS_STEP)} onClose={onClose} />
      )}

      {step === AGENTS_STEP && host && (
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
          {backends.map((id) => {
            const a = agent(id);
            const version = a?.version ? `v${a.version}` : null;
            return (
              <div
                key={id}
                className="flex items-center justify-between gap-3 rounded-lg border border-[var(--border-subtle)] px-3 py-2"
                data-test={`server-agent-${id}`}
              >
                <label className="flex items-center gap-2 text-[13px] text-[var(--text-primary)]">
                  <input
                    type="checkbox"
                    checked={!skipped[id]}
                    onChange={(e) => setSkipped((c) => ({ ...c, [id]: !e.target.checked }))}
                  />
                  <span>{backendLabel(id)}</span>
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
                  data-test={`server-agent-install-${id}`}
                  onClick={() => void install(id, Boolean(a?.installed))}
                >
                  {agentBusy === id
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
              onClick={() => setStep(LOGINS_STEP)}
            >
              Next
            </button>
          </div>
        </div>
      )}

      {step === LOGINS_STEP && host && (
        <div className="space-y-3" data-test="server-step-logins">
          {backends
            .filter((id) => !skipped[id])
            .map((id) => (
              <div
                key={id}
                className="space-y-1 rounded-lg border border-[var(--border-subtle)] px-3 py-2"
                data-test={`server-login-${id}`}
              >
                <div className="flex items-center justify-between gap-3">
                  <div className="text-[13px] text-[var(--text-primary)]">
                    {backendLabel(id)}{" "}
                    <span className={MUTED}>
                      {configured[id] ? "Configured" : "Not configured"}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {configured[id] && (
                      <button
                        type="button"
                        className={BUTTON}
                        disabled={loginBusy !== null || claudeRunning}
                        data-test={`server-login-sign-out-${id}`}
                        onClick={() => void signOut(id)}
                      >
                        {loginBusy === `sign-out:${id}` ? "Signing out…" : "Sign out"}
                      </button>
                    )}
                    <button
                      type="button"
                      className={BUTTON}
                      disabled={loginBusy !== null || claudeRunning}
                      data-test={`server-login-forward-${id}`}
                      onClick={() => (id === "claude" ? void startClaude() : void forward())}
                    >
                      {id === "claude"
                        ? claudeRunning
                          ? "Signing in…"
                          : "Sign in to Claude Code"
                        : loginBusy === "send"
                          ? "Signing in…"
                          : "Send OpenCode login"}
                    </button>
                  </div>
                </div>
                {signOutNote?.backend === id && (
                  <p className={MUTED} data-test="server-login-note">
                    {signOutNote.text}
                  </p>
                )}
              </div>
            ))}
          {claudeLogin && (
            <div className="space-y-2" data-test="server-login-stream">
              <pre
                data-test="server-login-output"
                className="max-h-40 overflow-auto whitespace-pre-wrap rounded-lg border border-[var(--border-subtle)] p-2 text-[11px] text-[var(--text-muted)]"
              >
                {claudeLogin.output || "Waiting for Claude Code…"}
              </pre>
              {claudeLogin.running && signInUrl && (
                <button
                  type="button"
                  className={BUTTON}
                  data-test="server-login-open"
                  onClick={() => void openExternal(signInUrl)}
                >
                  Open sign-in page
                </button>
              )}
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
          {!skipped.claude && !claudeRunning && (!configured.claude || claudeLogin !== null) && (
            <ClaudeToken busy={loginBusy} onSave={saveClaudeToken} />
          )}
          <div className="flex items-center justify-between gap-2">
            <button type="button" className={BUTTON} onClick={() => setStep(AGENTS_STEP)}>
              Back
            </button>
            <button
              type="button"
              className={BUTTON}
              data-test="server-logins-next"
              onClick={() => setStep(MCP_STEP)}
            >
              Next
            </button>
          </div>
        </div>
      )}

      {step === MCP_STEP && host && infoError && (
        // without it only the agent every server has is offered
        <div className="flex items-center justify-between gap-3" data-test="server-mcp-info-error">
          <p role="alert" className="text-[13px]">
            {infoError}
          </p>
          <button type="button" className={BUTTON} onClick={() => void refreshInfo(host.id)}>
            Try again
          </button>
        </div>
      )}
      {step === MCP_STEP && host && (
        <McpStep
          host={host}
          backends={backends.filter((id) => !skipped[id])}
          onBack={() => setStep(LOGINS_STEP)}
          onNext={() => setStep(GATEWAY_STEP)}
        />
      )}

      {step === GATEWAY_STEP && host && (
        <GatewayStep
          host={host}
          info={info}
          onBack={() => setStep(MCP_STEP)}
          onNext={() => {
            // what was read before this step does not know what it changed
            setInfo(null);
            void refreshInfo(host.id);
            setStep(DONE_STEP);
          }}
        />
      )}

      {step === DONE_STEP && host && (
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
                {trouble && (
                  <p
                    role="status"
                    className={`text-[13px] ${TONE_CLASS[trouble.tone]}`}
                    data-test="server-done-trouble"
                  >
                    {trouble.text}
                  </p>
                )}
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
      {unusedContexts.map((name) => (
        <UnusedContext key={name} name={name} onDismiss={() => contextSettled(name)} />
      ))}
    </ModalShell>
  );
}

/** The Claude token typed here: sent once and cleared, never stored or logged. It lives in this field
 *  alone, so it is gone as soon as the field is: another step, a login that starts, one that is
 *  configured. */
function ClaudeToken({
  busy,
  onSave,
}: {
  busy: LoginJob | null;
  /** False: it was not taken, and stays in the field. */
  onSave: (token: string) => boolean;
}) {
  const [token, setToken] = useState("");
  const save = () => {
    const typed = token.trim();
    if (typed && onSave(typed)) setToken("");
  };
  return (
    <div className="flex items-center gap-2">
      <input
        type="password"
        autoComplete="off"
        className={INPUT}
        value={token}
        placeholder="or a token from claude setup-token"
        aria-label="Claude Code token"
        onChange={(e) => setToken(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            save();
          }
        }}
        data-test="server-login-token"
      />
      <button
        type="button"
        className={BUTTON}
        disabled={busy !== null || token.trim() === ""}
        data-test="server-login-token-save"
        onClick={save}
      >
        {busy === "token" ? "Saving…" : "Save"}
      </button>
    </div>
  );
}
