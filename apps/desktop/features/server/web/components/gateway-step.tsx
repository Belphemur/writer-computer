// The Matrix gateway of one host (SPECs/server-mode-spec.md §5.2, §6.3, §6.7): log the bot in, pair
// an account, verify a device, and the gateway's settings. One component for the setup dialog of a
// new server and for the "Matrix" action of an existing one.
import { useCallback, useEffect, useRef, useState } from "react";
import { CopyButton } from "@/components/copy-button";
import { DROPDOWN_SETTINGS_CLASS, Dropdown } from "@/components/dropdown/dropdown";
import { BooleanControl, NumberControl } from "@/components/settings-panel/setting-control";
import { SelectControl } from "@/components/settings-panel/select-control";
import { errorMessage } from "@/lib/error-message";
import { keyedQueue } from "@/lib/keyed-queue";
import { newestQuestion } from "@/lib/newest";
import { ALL_FEATURE_SETTINGS } from "@/lib/settings-schema";
import { useSettingsStore } from "@/stores/settings-store";
import * as ipc from "../ipc";
import { backendLabel, gatewaySummary, runnableBackends } from "../lib/host-summary";
import { BUTTON, INPUT, LINK, MUTED } from "../lib/ui";

/** How often the status is read while the step shows: the verification emoji and the paired account
 *  come from the user's phone, so nothing on this side says when. */
const STATUS_INTERVAL_MS = 2500;

const LOGGED_IN_STATES = new Set(["pairing", "connecting", "connected"]);

const PERMISSION_MODE = "agent.permission-mode";
const settingOf = (feature: string, key: string) =>
  ALL_FEATURE_SETTINGS[feature]?.find((def) => def.key === key);

/** Everything that reads or writes a gateway's settings, one after the other per server: also what a
 *  closed step still sends when the step is opened again. */
export const gatewayQueue = keyedQueue<string>();

/** What the user does with the bot: while one runs, nothing else can be pressed. */
const ACTIONS = ["login", "pair", "verify-accept", "verify-reject"] as const;
type Job = (typeof ACTIONS)[number] | "defaults" | keyof ipc.ConfigSet;
const isAction = (job: Job) => (ACTIONS as readonly string[]).includes(job);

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
  const [password, setPassword] = useState("");
  const [token, setToken] = useState("");
  // What the user typed or picked; a field with no entry is untouched and shows the host's setting.
  const [typed, setTyped] = useState<{
    homeserver?: string;
    user?: string;
    project?: string;
    agent?: string;
  }>({});
  const type = (patch: typeof typed) => setTyped((t) => ({ ...t, ...patch }));
  /** The jobs that wait or run, in order; the ref is the truth, the state is for the render. */
  const [jobs, setJobs] = useState<readonly Job[]>([]);
  const jobsRef = useRef<readonly Job[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [status, setStatus] = useState<ipc.GatewayStatusData | null>(null);
  const [config, setConfig] = useState<ipc.ConfigView | null>(null);
  /** The newest settings, for a job that waited while they changed. */
  const configRef = useRef<ipc.ConfigView | null>(null);
  const adoptConfig = useCallback((next: ipc.ConfigView) => {
    configRef.current = next;
    setConfig(next);
  }, []);
  const homeserver = typed.homeserver ?? config?.homeserver ?? "";
  const user = typed.user ?? config?.botUser ?? "";
  const project = typed.project ?? config?.defaultProject ?? "";
  const agent = typed.agent ?? config?.defaultAgent ?? "";
  const [loggedInHere, setLoggedInHere] = useState(false);
  /** The last login replaced the bot's device, which the user had verified. */
  const [verifyAgain, setVerifyAgain] = useState(false);
  /** The code to send, and who was paired when it was made (someone new means it was used). */
  const [pairing, setPairing] = useState<{ code: string; before: string[] } | null>(null);

  const [newestStatus] = useState(() => newestQuestion());
  /** Reads the status only, never the typed fields. A newer read wins over a slower older one. */
  const readStatus = useCallback(async () => {
    const isNewest = newestStatus();
    try {
      const next = await ipc.gatewayStatus(host.id);
      if (!isNewest()) return;
      setStatus(next);
      setStatusError(null);
    } catch (e) {
      if (isNewest()) setStatusError(errorMessage(e));
    }
  }, [host.id, newestStatus]);

  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    // One read at a time: the next is armed when this one has answered. A button's own read counts.
    const poll = async () => {
      if (jobsRef.current.length === 0) await readStatus();
      if (live) timer = setTimeout(() => void poll(), STATUS_INTERVAL_MS);
    };
    // Nothing here works without the settings, so a read that failed is tried again.
    const loadConfig = async () => {
      try {
        const loaded = await gatewayQueue.run(host.id, () => ipc.gatewayConfigGet(host.id));
        if (!live) return;
        adoptConfig(loaded);
        setConfigError(null);
      } catch (e) {
        if (!live) return;
        setConfigError(errorMessage(e));
        retry = setTimeout(() => void loadConfig(), STATUS_INTERVAL_MS);
      }
    };
    void loadConfig();
    void poll();
    return () => {
      live = false;
      clearTimeout(timer);
      clearTimeout(retry);
      // no answer that comes later counts
      newestStatus();
    };
  }, [host.id, readStatus, adoptConfig, newestStatus]);

  /** Everything that writes to the gateway goes one after the other, so no answer overwrites a newer
   *  one and nothing the user did is dropped; the status is read again after each. A job still runs
   *  when the step closes meanwhile. An error stays until the user does something else. */
  const enqueue = (job: Job, work: () => Promise<void>) => {
    jobsRef.current = [...jobsRef.current, job];
    setJobs(jobsRef.current);
    setError(null);
    void gatewayQueue.run(host.id, async () => {
      try {
        await work();
        await readStatus();
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        const at = jobsRef.current.indexOf(job);
        jobsRef.current = jobsRef.current.filter((_, i) => i !== at);
        setJobs(jobsRef.current);
      }
    });
  };
  /** A control is held while its own job or an action waits or runs (a repeated click does nothing).
   *  A setting that saves holds only itself: leaving the timeout field saves it, and the click that
   *  left it must still count. */
  const heldBy = (list: readonly Job[], job: Job) => list.some((j) => j === job || isAction(j));
  const held = (job: Job) => heldBy(jobs, job);
  const once = (job: Job, work: () => Promise<void>) => {
    if (!heldBy(jobsRef.current, job)) enqueue(job, work);
  };

  const write = (patch: ipc.ConfigSet) => async () =>
    adoptConfig(await ipc.gatewayConfigSet(host.id, patch));

  // A fresh host has the gateway off, and its commands answer "the gateway is turned off": `config.set`
  // works while it is off and writes `enabled` last in one batch.
  const ensureEnabled = async () => {
    const config = configRef.current;
    if (!config || config.enabled) return;
    const patch: ipc.ConfigSet = {
      enabled: true,
      homeserver: homeserver.trim(),
      botUser: user.trim(),
    };
    // A host set up for the first time starts with this computer's permission mode. A host too old
    // to know the field would refuse it.
    const mode = useSettingsStore.getState().settings[PERMISSION_MODE];
    if (!config.homeserver && config.permissionMode && typeof mode === "string") {
      patch.permissionMode = mode;
    }
    const saved = await ipc.gatewayConfigSet(host.id, patch);
    adoptConfig(saved);
    if (!saved.enabled) throw new Error("the gateway could not be enabled");
  };

  const login = () => {
    if (heldBy(jobsRef.current, "login")) return;
    const secrets = [password.trim() || null, token.trim() || null] as const;
    setPassword("");
    setToken("");
    enqueue("login", async () => {
      await ensureEnabled();
      const reply = await ipc.gatewayLogin(host.id, homeserver.trim(), user.trim(), ...secrets);
      setLoggedInHere(true);
      setVerifyAgain(reply.verifyAgain ?? false);
      // the host stored the homeserver and the bot of this login
      adoptConfig(await ipc.gatewayConfigGet(host.id));
    });
  };

  // While the gateway is off its status names nobody, but the accounts are still in its settings.
  const accounts = (config?.enabled && status?.allowlist) || config?.allowlist || [];

  const pair = () =>
    once("pair", async () => {
      const before = accounts;
      await ensureEnabled();
      setPairing({ code: (await ipc.gatewayPairingCode(host.id)).code, before });
    });

  const verify = (accept: boolean) => {
    const flowId = status?.sas?.flowId;
    if (!flowId) return;
    once(accept ? "verify-accept" : "verify-reject", async () => {
      if (accept) {
        await ipc.gatewayVerificationAccept(host.id, flowId);
        setVerifyAgain(false);
      } else await ipc.gatewayVerificationReject(host.id, flowId);
    });
  };

  /** From the host's list as it is now: an account may have been paired or removed since. */
  const removeAccount = (account: string) =>
    once("allowlist", async () => {
      const { allowlist } = await ipc.gatewayConfigGet(host.id);
      await write({ allowlist: allowlist.filter((a) => a !== account) })();
    });

  const loggedIn =
    status?.loggedIn ?? (loggedInHere || LOGGED_IN_STATES.has(status?.state ?? "unconfigured"));
  const canLogin =
    config !== null &&
    homeserver.trim() !== "" &&
    user.trim() !== "" &&
    (password.trim() !== "" || token.trim() !== "");
  /** What the phone sends: shown and copied as one text. */
  const pairCommand = pairing && `!pair ${pairing.code}`;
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
  const shownError = error ?? configError ?? statusError;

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
              disabled={held("enabled")}
              onChange={(enabled) => once("enabled", write({ enabled }))}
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
          onChange={(e) => type({ homeserver: e.target.value })}
          data-test="server-gateway-homeserver"
        />
      </label>
      <label className="block space-y-1">
        <span className={MUTED}>Bot user id</span>
        <input
          className={INPUT}
          value={user}
          placeholder="@writer:example"
          onChange={(e) => type({ user: e.target.value })}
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
          disabled={held("login") || !canLogin}
          data-test="server-gateway-login"
          onClick={login}
        >
          {jobs.includes("login") ? "Logging in…" : "Log in"}
        </button>
        <button
          type="button"
          className={BUTTON}
          disabled={held("pair") || !loggedIn || config === null}
          data-test="server-gateway-pair"
          onClick={pair}
        >
          {jobs.includes("pair") ? "Pairing…" : "Pair my account"}
        </button>
      </div>
      {verifyAgain && accounts.length > 0 && !paired && (
        <p className={MUTED} data-test="server-gateway-verify-again">
          Verify the bot again in your Matrix app.
        </p>
      )}
      {pairCommand && !paired && (
        <p className={MUTED} data-test="server-gateway-pairing">
          Send{" "}
          <code data-selectable data-test="server-gateway-pairing-code">
            {pairCommand}
          </code>{" "}
          <CopyButton text={pairCommand} label="Copy pairing command" className="mr-1" />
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
              disabled={held("verify-accept") || !status.sas.flowId}
              data-test="server-gateway-verify-accept"
              onClick={() => verify(true)}
            >
              {jobs.includes("verify-accept") ? "Confirming…" : "Accept"}
            </button>
            <button
              type="button"
              className={BUTTON}
              disabled={held("verify-reject") || !status.sas.flowId}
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
                disabled={held("allowlist")}
                aria-label={`Remove ${account}`}
                data-test="server-gateway-account-remove"
                onClick={() => removeAccount(account)}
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
                disabled={held("permissionMode")}
                onChange={(permissionMode) => once("permissionMode", write({ permissionMode }))}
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
              disabled={held("commandApprovals")}
              onChange={(commandApprovals) => once("commandApprovals", write({ commandApprovals }))}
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
              // never held: the field has no disabled state, and the last number typed wins
              onChange={(approvalTimeout) => enqueue("approvalTimeout", write({ approvalTimeout }))}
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
            onChange={(e) => type({ project: e.target.value })}
            data-test="server-gateway-default-project"
          />
        </label>
        <div className="block flex-1 space-y-1">
          <span className={MUTED}>Default agent</span>
          <Dropdown
            value={agent}
            options={agents}
            onChange={(id) => type({ agent: id })}
            ariaLabel="Default agent"
            className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
          />
        </div>
      </div>
      <button
        type="button"
        className={BUTTON}
        disabled={held("defaults") || config === null}
        data-test="server-gateway-save-defaults"
        onClick={() =>
          once("defaults", write({ defaultProject: project.trim(), defaultAgent: agent }))
        }
      >
        {jobs.includes("defaults") ? "Saving…" : "Save defaults"}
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
