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
type Step = NonNullable<ipc.McpSetupServer["signIn"]>["step"];

/** What a step that goes on by itself says; null for one that waits for a click. `page`: the site the
 *  browser is on. */
const UNDER_WAY: Record<Step, ((page?: string) => string) | null> = {
  offer: null,
  again: null,
  starting: () => "Starting…",
  waiting: (page) => `Waiting for ${page}…`,
  checking: () => "Checking…",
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
  const [failed, setFailed] = useState<{ what: Asked; text: string } | null>(null);
  const [newest] = useState(() => newestQuestion());
  useEffect(() => () => void newest(), [newest]);

  /** One at a time, except that a cancel overtakes the others: a server can take long to answer them. */
  const ask = async (what: Asked, work: () => Promise<ipc.McpSetup>) => {
    const now = askedRef.current;
    if (now !== null && (what !== "cancel" || now === "cancel")) return;
    const isNewest = newest();
    askedRef.current = what;
    setAsked(what);
    setFailed(null);
    try {
      const setup = await work();
      if (isNewest()) onSetup(setup);
    } catch (e) {
      if (isNewest()) setFailed({ what, text: secretErrorText(e) });
    } finally {
      if (isNewest()) {
        askedRef.current = null;
        setAsked(null);
      }
    }
  };
  const start = () => ask("start", () => ipc.mcpSignIn(host.id, backend, server.name));
  const answer = (address: string) =>
    ask("answer", () => ipc.mcpSignInAnswer(host.id, backend, server.name, address));
  const cancel = () => ask("cancel", () => ipc.mcpSignInCancel(host.id, backend, server.name));

  const { signIn } = server;
  const offered = signIn?.step === "offer" || signIn?.step === "again";
  const step = asked === "start" && offered ? "starting" : signIn?.step;
  const waiting = signIn?.step === "waiting" ? signIn : null;
  const underWay = step && UNDER_WAY[step]?.(waiting?.page);
  // what was wrong with a pasted address ends with the sign-in it was pasted for
  const error = failed?.what === "answer" && !waiting ? null : failed?.text;
  const why = error ?? (step === "starting" ? null : server.signInError);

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
      {waiting?.url && (
        <ByHand url={waiting.url} held={asked !== null} onAddress={(a) => void answer(a)} />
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

/** The page to open, and where it ended. What was pasted is gone with the sign-in: a code is in it. */
function ByHand({
  url,
  held,
  onAddress,
}: {
  url: string;
  held: boolean;
  onAddress: (address: string) => void;
}) {
  const [address, setAddress] = useState("");
  return (
    <form
      className="space-y-1"
      onSubmit={(e) => {
        e.preventDefault();
        onAddress(address);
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
        <button type="submit" className={BUTTON} disabled={held || address.trim() === ""}>
          Continue
        </button>
      </div>
    </form>
  );
}
