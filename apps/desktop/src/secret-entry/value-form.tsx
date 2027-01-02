import { useEffect, useRef, useState } from "react";
import { NEVER_SEES } from "@/lib/secret-copy";
import {
  agentSecretNameProblem,
  agentSecretValueProblem,
  secretErrorText,
  sentSecretErrorText,
} from "@/lib/secrets-client";
import { emptyClipboard, type EntryFormProps, type EntryInfo } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { SecretField } from "./secret-field";

/** Where the value goes, in one line. */
function where(info: EntryInfo): string {
  if (info.held)
    return `Kept until you press Send, then stored on ${info.server} (${info.serverAddress}), for its agent.`;
  if (info.server)
    return `Stored on ${info.server} (${info.serverAddress}), for its agent. Values are never shown.`;
  if (info.agent) {
    const scope = info.folder === null ? "in every project" : `in "${info.folder}" only`;
    return `Stored in your system keychain and granted to the agent ${scope}. Sent to the network only in online Python runs you approve.`;
  }
  if (info.feature)
    return `Stored in your system keychain, for ${info.feature} only. Values are never shown.`;
  return "Stored in your system keychain. Values are never shown.";
}

/** A secret's value (ADR 2026-12-02, addendum 3, point 4). It goes to Rust in `submit` and is
 *  cleared: never echoed, logged or sent anywhere else. When a value came with the request (a token
 *  the composer found), Writer holds it and this page never sees it: the form shows only that it is
 *  there, and "Change" types another instead. */
export function ValueForm({ client, info, onCancel }: EntryFormProps) {
  const [name, setName] = useState(info.suggested ?? "");
  const [value, setValue] = useState("");
  const [useHeld, setUseHeld] = useState(true);
  const work = useWork();
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => field.current?.focus(), []);

  const held = info.hasPrefill && useHeld;

  /** The agent's rules, checked here so the person is not sent to a dialog that would refuse. */
  function problemOf(finalName: string): string | null {
    const badName = info.agent && info.name === null ? agentSecretNameProblem(finalName) : null;
    if (badName || held) return badName;
    if (!value) return "Enter a value.";
    return info.agent ? agentSecretValueProblem(value) : null;
  }

  async function save() {
    if (work.busy) return;
    const finalName = info.name ?? name.trim();
    const problem = problemOf(finalName);
    if (problem) return work.setProblem(problem);
    await work.run(
      "Saving…",
      () => client.submit(info.name === null ? finalName : null, held ? null : value),
      messageOf(
        "Writer could not store the secret.",
        info.server ? sentSecretErrorText : secretErrorText,
      ),
    );
    setValue("");
  }

  return (
    <EntryFrame
      title={
        info.name === null ? (
          "Add a secret"
        ) : (
          <>
            {info.replaces ? "Replace" : "Add"} <code data-entry-name>{info.name}</code>
          </>
        )
      }
      work={work}
      action={info.replaces ? "Replace" : "Save"}
      onAction={() => void save()}
      onCancel={onCancel}
    >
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
        <div className="row" data-entry-held>
          <span>
            {info.held ? "As Writer read it (hidden)" : "Value from your message (hidden)"}
          </span>
          <button type="button" onClick={() => setUseHeld(false)}>
            Change
          </button>
        </div>
      ) : (
        <SecretField
          ref={field}
          label="Value"
          value={value}
          onType={setValue}
          onEnter={() => void save()}
          onPasted={emptyClipboard(client)}
          data-entry-value
        />
      )}
      {info.note && (
        <p className="note" data-entry-note>
          {info.note}
        </p>
      )}
      <p className="never" data-entry-never-sees>
        {NEVER_SEES}
      </p>
      <p className="note" data-entry-where>
        {where(info)}
      </p>
    </EntryFrame>
  );
}
