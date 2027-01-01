// "MCP servers" of a server's setup (ADR 2026-12-31 "Give a server the desktop's MCP servers"): for each
// agent, the servers it has on this computer, which of them go to the server, and how they do there.
// One component for the setup dialog and for the "MCP servers" action of a server's row. This page
// never holds a value: what an agent hides is typed in the secret-entry window, and Rust keeps it until
// the list is sent or the step is closed.
import { useCallback, useEffect, useRef, useState } from "react";
import { useSecretEntryDone } from "@/hooks/use-secret-entry-done";
import { newestQuestion } from "@/lib/newest";
import { secretErrorText, sentSecretErrorText } from "@/lib/secrets-client";
import * as ipc from "../ipc";
import { backendLabel } from "../lib/host-summary";
import { BUTTON, DANGER, LINK, MUTED } from "../lib/ui";

const STATE_LABEL: Record<ipc.McpThere["state"], string> = {
  connected: "Connected",
  "needs-auth": "Needs sign-in",
  failed: "Failed",
  off: "Off",
  unavailable: "Not available",
  unknown: "On the server",
};

/** How a server of the list does, in a few words: there, else here. */
function stateText({ here, enabled, there }: ipc.McpSetupServer): string {
  if (there) {
    const state = there.reason ?? STATE_LABEL[there.state];
    return here ? state : `${state} · not on this computer`;
  }
  return enabled ? "" : "Off";
}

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
  const [servers, setServers] = useState<readonly ipc.McpSetupServer[] | null>(null);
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
        if (isNewest() && answer) setServers(answer.servers);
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
    [newest],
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
  const isRead = servers !== null;
  const view = useCallback(async () => {
    if (!isRead) return;
    const now = await ipc.mcpView(host.id, backend).catch(() => null);
    if (now) setServers((was) => was && now.servers);
  }, [isRead, host.id, backend]);
  useSecretEntryDone(view);

  const goes = (server: ipc.McpSetupServer) =>
    canGo(server) && (ticked[server.name] ?? server.enabled);
  const going = servers?.filter(goes) ?? [];
  const has = servers?.some((server) => server.there) ?? false;
  const missing = going.some((server) => server.asks.some((ask) => !ask.known));

  const check = () => run("check", () => ipc.mcpCheck(host.id, backend));
  const send = async () => {
    const names = going.map((server) => server.name);
    const sent = await run("send", () => ipc.mcpSend(host.id, backend, names), sentSecretErrorText);
    // the list is there; how each does is another question, and a slow one
    if (sent && names.length > 0) await check();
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
      {servers === null && job === null && (
        <button type="button" className={BUTTON} data-test="server-mcp-retry" onClick={read}>
          Try again
        </button>
      )}
      {servers?.length === 0 && <p className={MUTED}>No MCP servers.</p>}
      {servers && servers.length > 0 && (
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
                  {server.reason ?? stateText(server)}
                </span>
              </div>
              {goes(server) &&
                server.asks.map((ask) => {
                  const verb = ask.known ? "Replace" : "Enter";
                  const mine = opening === `${server.name}:${ask.name}`;
                  return (
                    <button
                      key={ask.name}
                      type="button"
                      className={`ml-6 ${LINK}`}
                      disabled={opening !== null || job !== null}
                      onClick={() => void enter(server.name, ask)}
                    >
                      {mine ? "Opening…" : `${verb} ${ask.label}…`}
                    </button>
                  );
                })}
            </li>
          ))}
        </ul>
      )}
      {servers && (servers.length > 0 || has) && (
        <div className="flex items-center justify-end gap-2">
          {has && (
            <button
              type="button"
              className={BUTTON}
              disabled={job !== null}
              data-test="server-mcp-check"
              onClick={() => void check()}
            >
              {job === "check" ? "Checking…" : "Check"}
            </button>
          )}
          <button
            type="button"
            className={BUTTON}
            disabled={job !== null || missing || (going.length === 0 && !has)}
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
