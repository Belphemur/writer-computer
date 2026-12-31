import { useEffect, useRef, useState } from "react";
import { secretErrorText } from "@/lib/secrets-client";
import { emptyClipboard, type EntryFormProps, type ImportPlan } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { SecretField } from "./secret-field";

const textOf = messageOf("Writer could not import the secrets.", secretErrorText);

/** The password field, and the focus in it, goes away when the preview comes. */
const focusWhenShown = (el: HTMLElement | null) => el?.focus();

/** The secrets of an encrypted file (ADR 2026-12-31): the file and its password, then what the
 *  import would do, then the import. Rust holds the file and opens it; this page gets names. */
export function ImportForm({ client, onCancel }: EntryFormProps) {
  const [file, setFile] = useState<string | null>(null);
  const [password, setPassword] = useState("");
  const [plan, setPlan] = useState<ImportPlan | null>(null);
  const work = useWork();
  const choose = useRef<HTMLButtonElement>(null);
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => choose.current?.focus(), []);

  async function chooseFile() {
    const chose = async () => {
      const name = await client.chooseFile();
      if (name === null) return;
      setFile(name);
      field.current?.focus();
    };
    await work.run(null, chose, textOf);
  }

  async function check() {
    if (!file || !password) return;
    const read = async () => setPlan(await client.preview(password));
    await work.run("Checking…", read, textOf);
    setPassword("");
    field.current?.focus();
  }

  async function importAll() {
    const changed = await client.import();
    if (!changed) return;
    setPlan(changed);
    work.setProblem("The secrets changed. Check the list.");
  }

  if (plan) {
    const parts = [
      ["Replaces", plan.replaced],
      ["Adds", plan.added],
    ] as const;
    return (
      <EntryFrame
        title="Import secrets"
        work={work}
        action="Import"
        onAction={() => void work.run("Importing…", importAll, textOf)}
        onCancel={onCancel}
      >
        <div className="names" tabIndex={0} ref={focusWhenShown}>
          {parts.map(
            ([does, names]) =>
              names.length > 0 && (
                <section key={does} data-entry-plan={does}>
                  <h2>
                    {does} {names.length}
                  </h2>
                  <ul>
                    {names.map((name) => (
                      <li key={name}>
                        <code>{name}</code>
                      </li>
                    ))}
                  </ul>
                </section>
              ),
          )}
        </div>
        {plan.added.length > 0 && <p className="note">New secrets start with no access.</p>}
      </EntryFrame>
    );
  }

  return (
    <EntryFrame
      title="Import secrets"
      work={work}
      action="Continue"
      ready={!!file && !!password}
      onAction={() => void check()}
      onCancel={onCancel}
    >
      <div className="row">
        <button ref={choose} type="button" disabled={work.busy} onClick={() => void chooseFile()}>
          Choose file…
        </button>
        <span className="file" data-entry-file>
          {file ?? "No file chosen"}
        </span>
      </div>
      <SecretField
        ref={field}
        label="Password"
        value={password}
        onType={setPassword}
        onEnter={() => void check()}
        onPasted={emptyClipboard(client)}
        data-entry-password
      />
    </EntryFrame>
  );
}
