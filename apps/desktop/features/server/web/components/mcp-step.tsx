// "MCP servers" of a server's setup (ADR 2026-12-31 "Give a server the desktop's MCP servers"): for each
// agent, the servers it has on this computer, which of them go to the server, and how they do there.
// One component for the setup dialog and for the "MCP servers" action of a server's row. This page
// never holds a value: what an agent hides is typed in the secret-entry window, and Rust keeps it until
// the list is sent or the step is closed.
import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react";
import { useSecretEntryDone } from "@/hooks/use-secret-entry-done";
import { reportOwnerFailure } from "@/lib/features/health";
import { mcpStateWord } from "@/lib/mcp-state";
import { newestQuestion } from "@/lib/newest";
import { secretErrorText, sentSecretErrorText } from "@/lib/secrets-client";
import manifest from "../../feature.json";
import * as ipc from "../ipc";
import { backendLabel } from "../lib/host-summary";
import { BUTTON, DANGER, LINK, MUTED } from "../lib/ui";
import { McpSignIn } from "./mcp-sign-in";

/** What is known of a server there. That nobody said how it does is no state of it. */
function stateThere({ state, reason }: ipc.McpThere): string {
  if (reason) return reason;
  const word = mcpStateWord(state);
  if (word === "unknown") return "On the server";
  return word.charAt(0).toUpperCase() + word.slice(1);
}

/** How a server of the list does, in a few words: there, else here. `hereRead`: is the list of this
 *  computer known? */
function stateText({ here, enabled, there }: ipc.McpSetupServer, hereRead: boolean): string {
  if (!there) return enabled ? "" : "Off";
  const state = stateThere(there);
  return here || !hereRead ? state : `${state} · not on this computer`;
}

/** What the agent says of it can have been read wrong, and nobody looked at it yet. */
const isUncertain = (server: ipc.McpSetupServer) =>
  server.asks.some((ask) => ask.check && !ask.known);

const verbOf = (ask: ipc.McpAsk) => {
  if (ask.known) return "Replace";
  return ask.check ? "Check" : "Enter";
};

const canGo = (server: ipc.McpSetupServer) => server.here && server.reason === null;

export function McpStep({
  host,
  backends,
  onBack,
  onNext,
}: {
  host: ipc.HostRecord;
  backends: readonly string[];
  onBack: () => void;
  onNext: () => void;
}) {
  // what was read and typed is forgotten with the step, however it is left
  useEffect(() => () => void ipc.mcpClose(host.id).catch(() => {}), [host.id]);
  return (
    <div className="space-y-3" data-test="server-step-mcp">
      {backends.map((backend) => (
        <AgentServers key={backend} host={host} backend={backend} />
      ))}
      <div className="flex items-center justify-between gap-2">
        <button type="button" className={BUTTON} onClick={onBack}>
          Back
        </button>
        <button type="button" className={BUTTON} data-test="server-mcp-next" onClick={onNext}>
          Next
        </button>
      </div>
    </div>
  );
}

type Job = "read" | "check" | "send";

function AgentServers({ host, backend }: { host: ipc.HostRecord; backend: string }) {
  const [setup, setSetup] = useState<ipc.McpSetup | null>(null);
  /** The one way a list comes in: two that were asked for can arrive in the other order. */
  const show = useCallback(
    (now: ipc.McpSetup) => setSetup((was) => (was && was.revision > now.revision ? was : now)),
    [],
  );
  const [error, setError] = useState<string | null>(null);
  /** The one thing being done with the list; the ref is the truth, for a click that comes before the
   *  render. */
  const [job, setJob] = useState<Job | null>(null);
  const jobRef = useRef<Job | null>(null);
  /** What the person ticked or unticked; any other server goes when it is on here. */
  const [ticked, setTicked] = useState<Record<string, boolean>>({});
  /** The value whose window is being opened. */
  const [opening, setOpening] = useState<string | null>(null);
  const [newest] = useState(() => newestQuestion());

  /** One at a time (a repeated click does nothing). An answer that a newer question, or the end of the
   *  step, overtook changes nothing. Resolves true when it did what was asked. */
  const run = useCallback(
    async (
      name: Job,
      work: () => Promise<ipc.McpSetup | null>,
      textOf: (e: unknown) => string = secretErrorText,
    ): Promise<boolean> => {
      if (jobRef.current !== null) return false;
      const isNewest = newest();
      jobRef.current = name;
      setJob(name);
      setError(null);
      try {
        const answer = await work();
        if (isNewest() && answer) show(answer);
        return isNewest() && answer !== null;
      } catch (e) {
        if (isNewest()) setError(textOf(e));
        return false;
      } finally {
        if (isNewest()) {
          jobRef.current = null;
          setJob(null);
        }
      }
    },
    [newest, show],
  );

  const read = useCallback(
    () => run("read", () => ipc.mcpRead(host.id, backend)),
    [run, host.id, backend],
  );
  useEffect(() => {
    void read();
    return () => {
      newest();
      jobRef.current = null;
    };
  }, [read, newest]);

  // the window kept a value: Rust's list says it is there now
  const isRead = setup !== null;
  const view = useCallback(async () => {
    if (!isRead) return;
    try {
      show(await ipc.mcpView(host.id, backend));
    } catch (e) {
      setError(secretErrorText(e));
    }
  }, [isRead, host.id, backend, show]);
  useSecretEntryDone(view);

  // a sign-in goes on by itself, in the browser
  const onSignIn = useEffectEvent((changed: { id: string; backend: string }) => {
    if (changed.id === host.id && changed.backend === backend) void view();
  });
  useEffect(() => {
    const listening = ipc.listenMcpSignIn((changed) => onSignIn(changed));
    const failed = (e: unknown) => reportOwnerFailure(manifest.id, "mcp-sign-in listener", e);
    void listening.catch(failed);
    // (one that was never there has nothing to end)
    return () =>
      void listening
        .then(
          async (off) => off(),
          () => {},
        )
        .catch(failed);
  }, []);

  const goes = (server: ipc.McpSetupServer) =>
    canGo(server) && (ticked[server.name] ?? server.enabled);
  const servers = setup?.servers ?? [];
  const going = servers.filter(goes);
  const has = setup !== null && (setup.damaged || servers.some((server) => server.there));
  const canCheck = setup?.canCheck ?? false;
  /** A value is being asked for, or the list is at work: what is sent now would be another list. */
  const held = job !== null || opening !== null;
  const missing = going.some((server) => server.asks.some((ask) => !ask.known));

  const check = () => run("check", () => ipc.mcpCheck(host.id, backend));
  const send = async () => {
    const names = going.map((server) => server.name);
    const sent = await run("send", () => ipc.mcpSend(host.id, backend, names), sentSecretErrorText);
    // the list is there; how each does is another question, and a slow one
    if (sent && canCheck && names.length > 0) await check();
  };

  const enter = async (server: string, ask: ipc.McpAsk) => {
    if (opening !== null) return;
    setOpening(`${server}:${ask.name}`);
    setError(null);
    try {
      await ipc.mcpEnter(host.id, backend, server, ask.name);
    } catch (e) {
      setError(secretErrorText(e));
    } finally {
      setOpening(null);
    }
  };

  return (
    <section
      className="space-y-2 rounded-lg border border-[var(--border-subtle)] px-3 py-2"
      data-test={`server-mcp-${backend}`}
    >
      <h3 className="text-[13px] text-[var(--text-primary)]">{backendLabel(backend)}</h3>
      {job === "read" && <p className={MUTED}>Reading…</p>}
      {error && (
        <p role="alert" className={DANGER} data-test="server-mcp-error">
          {error}
        </p>
      )}
      {setup?.unread && (
        <p role="alert" className={DANGER} data-test="server-mcp-unread">
          This computer: {setup.unread}
        </p>
      )}
      {(setup === null || setup.unread) && job === null && (
        <button
          type="button"
          className={BUTTON}
          data-test="server-mcp-retry"
          onClick={() => void read()}
        >
          Try again
        </button>
      )}
      {setup?.damaged && (
        <p role="alert" className={DANGER} data-test="server-mcp-damaged">
          The list on the server is damaged. Send it again, or remove it.
        </p>
      )}
      {setup?.unchecked && (
        <p role="alert" className={DANGER} data-test="server-mcp-unchecked">
          The server could not check them: {setup.unchecked}
        </p>
      )}
      {setup && !setup.unread && servers.length === 0 && <p className={MUTED}>No MCP servers.</p>}
      {servers.length > 0 && (
        <ul className="space-y-1">
          {servers.map((server) => (
            <li key={server.name} className="text-[13px]" data-test={`mcp-server-${server.name}`}>
              <div className="flex items-center justify-between gap-3">
                <label className="flex min-w-0 items-center gap-2 text-[var(--text-primary)]">
                  <input
                    type="checkbox"
                    checked={goes(server)}
                    disabled={!canGo(server) || job !== null}
                    onChange={(e) => {
                      const on = e.target.checked;
                      setTicked((was) => ({ ...was, [server.name]: on }));
                    }}
                  />
                  <span className="truncate">{server.name}</span>
                  <span className={`truncate ${MUTED}`}>{server.target}</span>
                </label>
                <span className={`shrink-0 ${MUTED}`} data-test="mcp-server-state">
                  {server.reason ??
                    (goes(server) && isUncertain(server)
                      ? "Not certain"
                      : stateText(server, !setup?.unread))}
                </span>
              </div>
              {goes(server) &&
                server.asks.map((ask) => {
                  const mine = opening === `${server.name}:${ask.name}`;
                  return (
                    <button
                      key={ask.name}
                      type="button"
                      className={`ml-6 ${LINK}`}
                      disabled={held}
                      onClick={() => void enter(server.name, ask)}
                    >
                      {mine ? "Opening…" : `${verbOf(ask)} ${ask.label}…`}
                    </button>
                  );
                })}
              {(server.signIn || server.signInError) && (
                <McpSignIn
                  host={host}
                  backend={backend}
                  server={server}
                  held={held}
                  onSetup={show}
                />
              )}
            </li>
          ))}
        </ul>
      )}
      {has && !canCheck && !setup?.damaged && (
        <p className={MUTED}>The next chat on the server shows how they do.</p>
      )}
      {(servers.length > 0 || has) && (
        <div className="flex items-center justify-end gap-2">
          {has && canCheck && (
            <button
              type="button"
              className={BUTTON}
              disabled={held}
              data-test="server-mcp-check"
              onClick={() => void check()}
            >
              {job === "check" ? "Checking…" : "Check"}
            </button>
          )}
          <button
            type="button"
            className={BUTTON}
            disabled={held || missing || (going.length === 0 && !has)}
            data-test="server-mcp-send"
            onClick={() => void send()}
          >
            {job === "send" ? "Sending…" : going.length === 0 && has ? "Remove all" : "Send"}
          </button>
        </div>
      )}
    </section>
  );
}
