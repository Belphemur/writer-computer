// The sign-in of one MCP server of a paired server (ADR 2026-12-31 "Give a server the desktop's MCP
// servers", section 4). Rust has it (`mcp_signin.rs`): it goes on while this is closed, and the list
// says how far it is. Its address is shown only when Rust could not open it or not catch its end.
import { useEffect, useRef, useState } from "react";
import { CopyButton } from "@/components/copy-button";
import { newestQuestion } from "@/lib/newest";
import { secretErrorText } from "@/lib/secrets-client";
import * as ipc from "../ipc";
import { BUTTON, DANGER, INPUT, LINK, MUTED } from "../lib/ui";

type Asked = "start" | "answer" | "cancel";

const UNDER_WAY: Record<string, string> = {
  starting: "Starting…",
  waiting: "Waiting for the browser…",
  checking: "Checking…",
};

export function McpSignIn({
  host,
  backend,
  server,
  held,
  onSetup,
}: {
  host: ipc.HostRecord;
  backend: string;
  server: ipc.McpSetupServer;
  /** The list is at work: none is started now. */
  held: boolean;
  onSetup: (setup: ipc.McpSetup) => void;
}) {
  /** What was clicked and is not answered; the ref is the truth, for a click that comes before the
   *  render. */
  const [asked, setAsked] = useState<Asked | null>(null);
  const askedRef = useRef<Asked | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [address, setAddress] = useState("");
  const [newest] = useState(() => newestQuestion());
  useEffect(() => () => void newest(), [newest]);

  /** One at a time, except that a cancel overtakes the others: a server can take long to answer them. */
  const ask = async (what: Asked, work: () => Promise<ipc.McpSetup>) => {
    const now = askedRef.current;
    if (now !== null && (what !== "cancel" || now === "cancel")) return;
    const isNewest = newest();
    askedRef.current = what;
    setAsked(what);
    setError(null);
    try {
      const setup = await work();
      if (!isNewest()) return;
      onSetup(setup);
      if (what === "answer") setAddress("");
    } catch (e) {
      if (isNewest()) setError(secretErrorText(e));
    } finally {
      if (isNewest()) {
        askedRef.current = null;
        setAsked(null);
      }
    }
  };
  const start = () => ask("start", () => ipc.mcpSignIn(host.id, backend, server.name));
  const answer = () =>
    ask("answer", () => ipc.mcpSignInAnswer(host.id, backend, server.name, address));
  const cancel = () => ask("cancel", () => ipc.mcpSignInCancel(host.id, backend, server.name));

  const { signIn } = server;
  const offered = signIn?.step === "offer" || signIn?.step === "again";
  const step = asked === "start" && offered ? "starting" : signIn?.step;
  const underWay = step && UNDER_WAY[step];
  const url = signIn?.step === "waiting" ? signIn.url : null;
  const why = error ?? (underWay ? null : server.signInError);

  return (
    <div className="ml-6 space-y-1" data-test="mcp-sign-in">
      {offered && !underWay && (
        <button
          type="button"
          className={LINK}
          disabled={held || asked !== null}
          onClick={() => void start()}
        >
          {step === "again" ? "Sign in again" : "Sign in"}
        </button>
      )}
      {url && (
        <form
          className="space-y-1"
          onSubmit={(e) => {
            e.preventDefault();
            void answer();
          }}
        >
          <div className="flex items-start gap-2 rounded-lg border border-[var(--border-subtle)] p-2">
            <code
              data-selectable
              className="min-w-0 flex-1 break-all text-[11px] text-[var(--text-primary)]"
              data-test="mcp-sign-in-url"
            >
              {url}
            </code>
            <CopyButton text={url} label="Copy sign-in address" />
          </div>
          <div className="flex items-center gap-2">
            <input
              className={INPUT}
              aria-label="Address the browser ends on"
              placeholder="Address the browser ends on"
              autoComplete="off"
              spellCheck={false}
              value={address}
              onChange={(e) => setAddress(e.target.value)}
            />
            <button
              type="submit"
              className={BUTTON}
              disabled={asked !== null || address.trim() === ""}
            >
              Continue
            </button>
          </div>
        </form>
      )}
      {underWay && (
        <div className="flex items-center gap-2">
          <span role="status" className={MUTED}>
            {underWay}
          </span>
          <button
            type="button"
            className={LINK}
            disabled={asked === "cancel"}
            onClick={() => void cancel()}
          >
            Cancel
          </button>
        </div>
      )}
      {why && (
        <p role="alert" className={DANGER} data-test="mcp-sign-in-error">
          {why}
        </p>
      )}
    </div>
  );
}
