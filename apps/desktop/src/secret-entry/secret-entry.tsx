import { useEffect, useRef, useState } from "react";
import { NEVER_SEES } from "@/lib/secret-copy";
import {
  agentSecretNameProblem,
  agentSecretValueProblem,
  secretErrorText,
  sentSecretErrorText,
} from "@/lib/secrets-client";
import type { EntryClient, EntryInfo } from "./client";

/**
 * The window where a secret's value is typed (ADR 2026-12-02, addendum 3, point 4). It shows what
 * is asked and holds the one password field; the value goes to Rust in `submit` and is cleared. It
 * is never echoed, logged or sent anywhere else. When a value came with the request (a token the
 * composer found), Writer holds it and this page never sees it: the window shows only that it is
 * there, and "Change" types another instead.
 */
export function SecretEntry({ client }: { client: EntryClient }) {
  const [info, setInfo] = useState<EntryInfo | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [useHeld, setUseHeld] = useState(true);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const field = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let live = true;
    client.info().then(
      (i) => {
        if (!live) return;
        setInfo(i);
        setName(i.suggested ?? "");
      },
      () => live && setLoadError("This window is no longer asking for a value."),
    );
    return () => {
      live = false;
    };
  }, [client]);

  useEffect(() => {
    if (info) field.current?.focus();
  }, [info]);

  const held = !!info?.hasPrefill && useHeld;

  // Never waits for a save under way: the window closes at once, and the window that opened it
  // hears from Writer whether the value was stored.
  async function cancel() {
    setValue("");
    await client.cancel().catch(() => {});
  }

  async function save() {
    if (!info || busy) return;
    const finalName = info.name ?? name.trim();
    // the agent's rules, checked here so the person is not sent to a dialog that would refuse
    if (info.agent && info.name === null) {
      const bad = agentSecretNameProblem(finalName);
      if (bad) return setProblem(bad);
    }
    if (!held && !value) return setProblem("Enter a value.");
    if (info.agent && !held) {
      const bad = agentSecretValueProblem(value);
      if (bad) return setProblem(bad);
    }
    setBusy(true);
    setProblem(null);
    try {
      await client.submit(info.name === null ? finalName : null, held ? null : value);
      setValue("");
    } catch (e) {
      setValue("");
      setProblem(messageOf(e, info.server ? sentSecretErrorText : secretErrorText));
    } finally {
      setBusy(false);
    }
  }

  if (loadError) {
    return (
      <main className="entry">
        <p className="problem" role="alert">
          {loadError}
        </p>
        <div className="actions">
          <button type="button" onClick={() => void cancel()}>
            Close
          </button>
        </div>
      </main>
    );
  }
  if (!info) return <main className="entry" aria-busy="true" />;

  return (
    <main
      className="entry"
      onKeyDown={(e) => {
        if (e.key === "Escape") void cancel();
      }}
    >
      <h1>
        {info.name === null ? (
          "Add a secret"
        ) : (
          <>
            {info.replaces ? "Replace" : "Add"} <code data-entry-name>{info.name}</code>
          </>
        )}
      </h1>
      {info.name === null && (
        <label>
          Name
          <input
            type="text"
            value={name}
            placeholder="JIRA_TOKEN"
            spellCheck={false}
            autoComplete="off"
            data-entry-name-input
            onChange={(e) => setName(e.target.value)}
          />
        </label>
      )}
      {held ? (
        <div className="held" data-entry-held>
          <span>Value from your message (hidden)</span>
          <button type="button" onClick={() => setUseHeld(false)}>
            Change
          </button>
        </div>
      ) : (
        <label>
          Value
          <input
            ref={field}
            type="password"
            value={value}
            autoComplete="off"
            spellCheck={false}
            data-entry-value
            onChange={(e) => setValue(e.target.value)}
            onPaste={() => {
              // let the paste land first, then empty what it came from
              window.setTimeout(() => void client.clearClipboard().catch(() => {}), 0);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                void save();
              }
            }}
          />
        </label>
      )}
      <p className="never" data-entry-never-sees>
        {NEVER_SEES}
      </p>
      <p className="note" data-entry-where>
        {info.server
          ? `Stored on ${info.server} (${info.serverAddress}), for its agent. Values are never shown.`
          : info.agent
            ? `Stored in your system keychain and granted to the agent ${
                info.folder === null ? "in every project" : `in "${info.folder}" only`
              }. Sent to the network only in online Python runs you approve.`
            : info.feature
              ? `Stored in your system keychain, for ${info.feature} only. Values are never shown.`
              : "Stored in your system keychain. Values are never shown."}
      </p>
      {problem && (
        <p className="problem" role="alert" data-entry-problem>
          {problem}
        </p>
      )}
      <div className="actions">
        <button type="button" onClick={() => void cancel()}>
          Cancel
        </button>
        <button type="button" className="primary" disabled={busy} onClick={() => void save()}>
          {busy ? "Saving…" : info.replaces ? "Replace" : "Save"}
        </button>
      </div>
    </main>
  );
}

/** A rejection's text: Tauri rejects with the command's error as a string (never a value). */
function messageOf(e: unknown, text: (e: unknown) => string): string {
  return typeof e === "string" && e ? text(e) : "Writer could not store the secret.";
}
