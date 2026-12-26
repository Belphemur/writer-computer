// The Matrix gateway of one host (SPECs/server-mode-spec.md §5.2, §6.3, §6.7): log the bot in, pair
// an account, verify a device, and the gateway's settings. One component for the setup dialog of a
// new server and for the "Matrix" action of an existing one.
import { useCallback, useEffect, useRef, useState } from "react";
import { DROPDOWN_SETTINGS_CLASS, Dropdown } from "@/components/dropdown/dropdown";
import { BooleanControl, NumberControl } from "@/components/settings-panel/setting-control";
import { SelectControl } from "@/components/settings-panel/select-control";
import { ALL_FEATURE_SETTINGS } from "@/lib/settings-schema";
import { useSettingsStore } from "@/stores/settings-store";
import * as ipc from "../ipc";
import { backendLabel, gatewaySummary, runnableBackends } from "../lib/host-summary";
import { BUTTON, INPUT, LINK, MUTED, message } from "../lib/ui";

/** How often the status is read while the step shows: the verification emoji and the paired account
 *  come from the user's phone, so nothing on this side says when. */
const STATUS_INTERVAL_MS = 2500;

const LOGGED_IN_STATES = new Set(["pairing", "connecting", "connected"]);

const PERMISSION_MODE = "agent.permission-mode";
const settingOf = (feature: string, key: string) =>
  ALL_FEATURE_SETTINGS[feature]?.find((def) => def.key === key);

type Busy = "login" | "pair" | "verify-accept" | "verify-reject" | "save" | "setting";

export function GatewayStep({
  host,
  info,
  onBack,
  onNext,
}: {
  host: ipc.HostRecord;
  info: ipc.HostInfo | null;
  onBack: () => void;
  onNext: () => void;
}) {
  // The bot password and access token are typed once, sent with `gateway.login` and cleared; never
  // stored, logged or emitted.
  const [homeserver, setHomeserver] = useState("");
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState<Busy | null>(null);
  const busyRef = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [status, setStatus] = useState<ipc.GatewayStatusData | null>(null);
  const [config, setConfig] = useState<ipc.ConfigView | null>(null);
  const [project, setProject] = useState("");
  const [agent, setAgent] = useState("");
  const [loggedInHere, setLoggedInHere] = useState(false);
  /** The code to send, and who was paired when it was made (someone new means it was used). */
  const [pairing, setPairing] = useState<{ code: string; before: string[] } | null>(null);

  const statusRead = useRef(0);
  /** Reads the status only, never the typed fields. A newer read wins over a slower older one. */
  const readStatus = useCallback(async () => {
    const mine = ++statusRead.current;
    try {
      const next = await ipc.gatewayStatus(host.id);
      if (mine !== statusRead.current) return;
      setStatus(next);
      setStatusError(null);
    } catch (e) {
      if (mine === statusRead.current) setStatusError(message(e));
    }
  }, [host.id]);

  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // One read at a time: the next is armed when this one has answered. A button's own read counts.
    const poll = async () => {
      if (!busyRef.current) await readStatus();
      if (live) timer = setTimeout(() => void poll(), STATUS_INTERVAL_MS);
    };
    void ipc
      .gatewayConfigGet(host.id)
      .then((loaded) => {
        if (!live) return;
        setConfig(loaded);
        setHomeserver((v) => v || loaded.homeserver);
        setUser((v) => v || loaded.botUser);
        setProject(loaded.defaultProject);
        setAgent(loaded.defaultAgent);
      })
      .catch((e) => live && setError(message(e)));
    void poll();
    return () => {
      live = false;
      clearTimeout(timer);
      statusRead.current++;
    };
  }, [host.id, readStatus]);

  /** One action at a time (a repeated click does nothing); the status is read again after it. */
  const run = async (name: Busy, work: () => Promise<void>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(name);
    setError(null);
    try {
      await work();
      await readStatus();
    } catch (e) {
      setError(message(e));
    } finally {
      busyRef.current = false;
      setBusy(null);
    }
  };

  const save = (patch: ipc.ConfigSet, name: Busy = "setting") =>
    run(name, async () => setConfig(await ipc.gatewayConfigSet(host.id, patch)));

  // A fresh host has the gateway off, and its commands answer "the gateway is turned off": `config.set`
  // works while it is off and writes `enabled` last in one batch.
  const ensureEnabled = async () => {
    if (config?.enabled) return;
    const patch: ipc.ConfigSet = {
      enabled: true,
      homeserver: homeserver.trim(),
      botUser: user.trim(),
    };
    // A host set up for the first time starts with this computer's permission mode. A host too old
    // to know the field would refuse it.
    const mode = useSettingsStore.getState().settings[PERMISSION_MODE];
    if (config && !config.homeserver && config.permissionMode && typeof mode === "string") {
      patch.permissionMode = mode;
    }
    const saved = await ipc.gatewayConfigSet(host.id, patch);
    setConfig(saved);
    if (!saved.enabled) throw new Error("the gateway could not be enabled");
  };

  const login = () =>
    run("login", async () => {
      const secrets = [password.trim() || null, token.trim() || null] as const;
      setPassword("");
      setToken("");
      await ensureEnabled();
      await ipc.gatewayLogin(host.id, homeserver.trim(), user.trim(), ...secrets);
      setLoggedInHere(true);
    });

  // While the gateway is off its status names nobody, but the accounts are still in its settings.
  const accounts = (config?.enabled && status?.allowlist) || config?.allowlist || [];

  const pair = () =>
    run("pair", async () => {
      const before = accounts;
      await ensureEnabled();
      setPairing({ code: (await ipc.gatewayPairingCode(host.id)).code, before });
    });

  const verify = (accept: boolean) => {
    const flowId = status?.sas?.flowId;
    if (!flowId) return;
    void run(accept ? "verify-accept" : "verify-reject", async () => {
      if (accept) await ipc.gatewayVerificationAccept(host.id, flowId);
      else await ipc.gatewayVerificationReject(host.id, flowId);
    });
  };

  const loggedIn =
    status?.loggedIn ?? (loggedInHere || LOGGED_IN_STATES.has(status?.state ?? "unconfigured"));
  const canLogin =
    homeserver.trim() !== "" &&
    user.trim() !== "" &&
    (password.trim() !== "" || token.trim() !== "");
  const paired = pairing !== null && accounts.some((a) => !pairing.before.includes(a));
  const configured = Boolean(config?.homeserver && config.botUser);
  const timeout = settingOf("gateway", "gateway.approval-timeout");
  const permission = settingOf("agent", PERMISSION_MODE);
  const installed = runnableBackends(info).filter((id) =>
    info?.agents?.some((a) => a.backend === id && a.installed),
  );
  const agents = [...new Set(["", ...installed, agent])].map((id) => ({
    value: id,
    label: id ? backendLabel(id) : "Default",
  }));
  const shownError = error ?? statusError;

  return (
    <div className="space-y-3" data-test="server-step-gateway">
      {shownError && (
        <p role="alert" className="text-[13px]" data-test="server-gateway-error">
          {shownError}
        </p>
      )}
      <div className="flex items-center justify-between gap-2">
        <p className="text-[13px] text-[var(--text-primary)]" data-test="server-gateway-state">
          {status ? gatewaySummary(status) : "Gateway: …"}
        </p>
        {config && configured && (
          <span data-test="server-gateway-enabled">
            <BooleanControl
              value={config.enabled}
              label="Matrix gateway"
              disabled={busy !== null}
              onChange={(enabled) => void save({ enabled })}
            />
          </span>
        )}
      </div>
      <label className="block space-y-1">
        <span className={MUTED}>Homeserver URL</span>
        <input
          className={INPUT}
          value={homeserver}
          placeholder="https://matrix.example"
          onChange={(e) => setHomeserver(e.target.value)}
          data-test="server-gateway-homeserver"
        />
      </label>
      <label className="block space-y-1">
        <span className={MUTED}>Bot user id</span>
        <input
          className={INPUT}
          value={user}
          placeholder="@writer:example"
          onChange={(e) => setUser(e.target.value)}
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
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            data-test="server-gateway-password"
          />
        </label>
        <label className="block flex-1 space-y-1">
          <span className={MUTED}>or access token</span>
          <input
            type="password"
            autoComplete="off"
            className={INPUT}
            value={token}
            onChange={(e) => setToken(e.target.value)}
            data-test="server-gateway-token"
          />
        </label>
      </div>
      <div className="flex items-center justify-between gap-2">
        <button
          type="button"
          className={BUTTON}
          disabled={busy !== null || !canLogin}
          data-test="server-gateway-login"
          onClick={() => void login()}
        >
          {busy === "login" ? "Logging in…" : "Log in"}
        </button>
        <button
          type="button"
          className={BUTTON}
          disabled={busy !== null || !loggedIn}
          data-test="server-gateway-pair"
          onClick={() => void pair()}
        >
          {busy === "pair" ? "Pairing…" : "Pair my account"}
        </button>
      </div>
      {pairing && !paired && (
        <p className={MUTED} data-test="server-gateway-pairing">
          Send{" "}
          <code data-selectable data-test="server-gateway-pairing-code">
            !pair {pairing.code}
          </code>{" "}
          to {config?.botUser || "the bot"} in an encrypted direct message.
        </p>
      )}
      {paired && (
        <p className={MUTED} data-test="server-gateway-paired">
          Paired. Now verify the bot in your Matrix app.
        </p>
      )}
      {status?.sas && (
        <div
          className="space-y-1 rounded-lg border border-[var(--border-subtle)] p-2"
          data-test="server-gateway-sas"
        >
          <p className={MUTED}>
            {status.sas.emojiLine ||
              status.sas.emojis.map((e) => e.symbol).join(" ") ||
              "Verify this device"}
          </p>
          {status.sas.emojis.length > 0 && (
            <p className="text-[12px] text-[var(--text-muted)]">
              {status.sas.emojis.map((e) => `${e.symbol} ${e.description}`).join(" · ")}
            </p>
          )}
          <div className="flex items-center gap-2">
            <button
              type="button"
              className={BUTTON}
              disabled={busy !== null || !status.sas.flowId}
              data-test="server-gateway-verify-accept"
              onClick={() => verify(true)}
            >
              {busy === "verify-accept" ? "Confirming…" : "Accept"}
            </button>
            <button
              type="button"
              className={BUTTON}
              disabled={busy !== null || !status.sas.flowId}
              data-test="server-gateway-verify-reject"
              onClick={() => verify(false)}
            >
              Reject
            </button>
          </div>
        </div>
      )}
      {accounts.length > 0 && (
        <div className="space-y-1" data-test="server-gateway-accounts">
          <span className={MUTED}>Paired accounts</span>
          {accounts.map((account) => (
            <div key={account} className="flex items-center justify-between gap-2 text-[13px]">
              <span className="min-w-0 truncate text-[var(--text-primary)]">{account}</span>
              <button
                type="button"
                className={LINK}
                disabled={busy !== null}
                aria-label={`Remove ${account}`}
                data-test="server-gateway-account-remove"
                onClick={() => void save({ allowlist: accounts.filter((a) => a !== account) })}
              >
                Remove
              </button>
            </div>
          ))}
        </div>
      )}
      {config && configured && (
        <div className="space-y-2">
          {config.permissionMode && permission && (
            <div className="flex items-center justify-between gap-2">
              <span className={MUTED}>{permission.label}</span>
              <SelectControl
                value={config.permissionMode}
                options={permission.options ?? []}
                labels={permission.optionLabels}
                ariaLabel={permission.label}
                disabled={busy !== null}
                onChange={(permissionMode) => void save({ permissionMode })}
              />
            </div>
          )}
          <div
            className="flex items-center justify-between gap-2"
            data-test="server-gateway-command-approvals"
          >
            <span className={MUTED}>Shell commands: ask in chat</span>
            <BooleanControl
              value={config.commandApprovals}
              label="Shell commands: ask in chat"
              disabled={busy !== null}
              onChange={(commandApprovals) => void save({ commandApprovals })}
            />
          </div>
          <div
            className="flex items-center justify-between gap-2"
            data-test="server-gateway-approval-timeout"
          >
            <span className={MUTED}>Approval timeout (seconds)</span>
            <NumberControl
              value={config.approvalTimeout}
              min={timeout?.min}
              max={timeout?.max}
              step={timeout?.step}
              onChange={(approvalTimeout) => void save({ approvalTimeout })}
            />
          </div>
        </div>
      )}
      <div className="flex gap-3">
        <label className="block flex-1 space-y-1">
          <span className={MUTED}>Default project</span>
          <input
            className={INPUT}
            value={project}
            placeholder="Vault root"
            onChange={(e) => setProject(e.target.value)}
            data-test="server-gateway-default-project"
          />
        </label>
        <div className="block flex-1 space-y-1">
          <span className={MUTED}>Default agent</span>
          <Dropdown
            value={agent}
            options={agents}
            onChange={setAgent}
            ariaLabel="Default agent"
            className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
          />
        </div>
      </div>
      <button
        type="button"
        className={BUTTON}
        disabled={busy !== null || config === null}
        data-test="server-gateway-save-defaults"
        onClick={() => void save({ defaultProject: project.trim(), defaultAgent: agent }, "save")}
      >
        {busy === "save" ? "Saving…" : "Save defaults"}
      </button>
      <div className="flex items-center justify-between gap-2">
        <button type="button" className={BUTTON} onClick={onBack}>
          Back
        </button>
        <button type="button" className={BUTTON} data-test="server-gateway-next" onClick={onNext}>
          Next
        </button>
      </div>
    </div>
  );
}
