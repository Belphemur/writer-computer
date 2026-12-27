// "Another machine" in the setup dialog (SPECs/server-mode-spec.md §5.2 step 1): pick a Docker
// context that exists, or give an address and let Writer check it and make the context. One run at a
// time; its reply ends it, never an event, and closing the dialog stops it.
import { useEffect, useRef, useState } from "react";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { copyText } from "@/lib/copy-text";
import { errorMessage } from "@/lib/error-message";
import { openExternal } from "@/lib/link-activation";
import * as ipc from "../ipc";
import { BUTTON, DANGER, INPUT, LINK, MUTED } from "../lib/ui";

/** The website's page with the same steps by hand (`apps/website/src/docs/pages.ts`). */
const BY_HAND = "https://writer.computer/docs/server-on-another-machine/";

/** The checks of another machine, in the order they run. */
const REMOTE_STEPS: readonly { step: ipc.RemoteStep; label: string }[] = [
  { step: "docker", label: "Docker on this computer" },
  { step: "ssh", label: "SSH to the machine" },
  { step: "remote-docker", label: "Docker on the machine" },
  { step: "context", label: "Docker context" },
  { step: "verify", label: "Docker through the context" },
];

/** How far the last run came: the check it is at, or stopped at. `refused`: it did not begin. */
interface Checked {
  running: boolean;
  step: ipc.RemoteStep | null;
  failure: ipc.RemoteFailure | null;
  refused?: string;
}

export function RemoteTarget({
  contexts,
  onPick,
  onReady,
  onCreated,
}: {
  /** The contexts of other machines that exist. */
  contexts: ipc.DockerContext[];
  onPick: (context: string) => void;
  onReady: (context: ipc.DockerContext, machine: string, warning: string | null) => void;
  onCreated: (context: string) => void;
}) {
  const [host, setHost] = useState("");
  const [user, setUser] = useState("");
  const [port, setPort] = useState("22");
  /** `null`: the host's own name. */
  const [name, setName] = useState<string | null>(null);
  const [checked, setChecked] = useState<Checked | null>(null);
  /** The run that is going on; a stopped one is known by not being it. */
  const runRef = useRef<string | null>(null);
  const contextName = name ?? host.trim();

  const stop = () => {
    const run = runRef.current;
    if (run === null) return;
    runRef.current = null;
    setChecked(null);
    void ipc.remoteCancel(run).catch(() => {});
  };
  useEffect(
    () => () => {
      const run = runRef.current;
      runRef.current = null;
      if (run !== null) void ipc.remoteCancel(run).catch(() => {});
    },
    [],
  );

  const check = async () => {
    if (runRef.current !== null) return;
    const run = crypto.randomUUID();
    runRef.current = run;
    const mine = () => runRef.current === run;
    setChecked({ running: true, step: null, failure: null });
    // a run that cannot be followed still ends with its reply
    const stopListening = await ipc
      .listenRemoteProgress((p) => {
        if (p.run !== run) return;
        if (p.created) onCreated(p.created);
        if (mine()) setChecked({ running: true, step: p.step, failure: null });
      })
      .catch(() => () => {});
    try {
      if (!mine()) return;
      const typed = port.trim() === "" ? 22 : Number(port);
      const done = await ipc.remoteCheck(run, {
        host,
        user,
        // one that is no port at all is refused with the reason
        port: Number.isInteger(typed) && typed > 0 && typed < 65536 ? typed : 0,
        name: contextName,
      });
      if (done.created) onCreated(done.created);
      if (!mine()) return;
      runRef.current = null;
      const failure = done.failure ?? null;
      if (done.context) onReady(done.context, host.trim(), done.warning ?? null);
      else setChecked({ running: false, step: failure?.step ?? null, failure });
    } catch (e) {
      if (!mine()) return;
      runRef.current = null;
      setChecked({ running: false, step: null, failure: null, refused: errorMessage(e) });
    } finally {
      stopListening();
    }
  };

  const running = checked?.running ?? false;
  const field = (label: string, value: string, set: (v: string) => void, test: string) => (
    <label className="block flex-1 space-y-1">
      <span className={MUTED}>{label}</span>
      <input
        className={INPUT}
        value={value}
        disabled={running}
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        onChange={(e) => set(e.target.value)}
        data-test={test}
      />
    </label>
  );

  return (
    <div className="space-y-3" data-test="server-remote">
      {contexts.length > 0 && (
        <div className="block space-y-1">
          <span className={MUTED}>Docker context</span>
          <Dropdown
            value=""
            placeholder="Pick a machine you already use"
            options={contexts.map((c) => ({ value: c.name, label: c.name }))}
            onChange={onPick}
            disabled={running}
            ariaLabel="Docker context of another machine"
            className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
          />
        </div>
      )}
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          void check();
        }}
      >
        <div className="flex gap-3">
          {field("Host", host, setHost, "server-remote-host")}
          {field("User", user, setUser, "server-remote-user")}
        </div>
        <div className="flex gap-3">
          {field("SSH port", port, setPort, "server-remote-port")}
          {field("Name", contextName, setName, "server-remote-name")}
        </div>
        <p className="text-[12px] text-[var(--text-muted)]">
          Writer uses your own SSH keys and never asks for a password.
        </p>
        <div className="flex items-center justify-between gap-2">
          <button
            type="button"
            className={LINK}
            data-test="server-remote-by-hand"
            onClick={() => void openExternal(BY_HAND)}
          >
            Set it up by hand
          </button>
          {running ? (
            <button
              type="button"
              className={BUTTON}
              data-test="server-remote-stop"
              onClick={() => stop()}
            >
              Stop
            </button>
          ) : (
            <button
              type="submit"
              className={BUTTON}
              data-test="server-remote-check"
              disabled={!host.trim() || !user.trim()}
            >
              Check and connect
            </button>
          )}
        </div>
      </form>
      {checked?.refused ? (
        <p role="alert" className={DANGER} data-test="server-remote-error">
          {checked.refused}
        </p>
      ) : (
        checked && <Steps checked={checked} />
      )}
    </div>
  );
}

function Steps({ checked }: { checked: Checked }) {
  const at = REMOTE_STEPS.findIndex((s) => s.step === checked.step);
  return (
    <ul className="space-y-1 text-[13px]" data-test="server-remote-steps">
      {REMOTE_STEPS.map(({ step, label }, n) => {
        const failure = checked.failure?.step === step ? checked.failure : null;
        const state = failure
          ? "failed"
          : n < at
            ? "done"
            : n === at && checked.running
              ? "checking"
              : "waiting";
        return (
          <li key={step} data-remote-step={step} data-state={state}>
            <div className="flex items-baseline justify-between gap-3">
              <span className={state === "waiting" ? "text-[var(--text-muted)]" : ""}>{label}</span>
              <span className={failure ? DANGER : MUTED}>
                {state === "done"
                  ? "✓"
                  : state === "checking"
                    ? "Checking…"
                    : failure
                      ? "Failed"
                      : ""}
              </span>
            </div>
            {failure && (
              <div role="alert" className="space-y-1 py-1">
                <p className={DANGER}>{failure.reason}</p>
                <p>{failure.fix}</p>
                {failure.command && <Command text={failure.command} />}
                {failure.said && (
                  <pre className="max-h-24 overflow-auto whitespace-pre-wrap text-[11px] text-[var(--text-muted)]">
                    {failure.said}
                  </pre>
                )}
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}

/** A command for the user's terminal. */
export function Command({ text }: { text: string }) {
  return (
    <span className="flex items-center gap-2">
      <code className="min-w-0 overflow-x-auto rounded bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[12px]">
        {text}
      </code>
      <button type="button" className={LINK} onClick={() => void copyText(text)}>
        Copy
      </button>
    </span>
  );
}
