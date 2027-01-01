import { useEffect, useRef, useState } from "react";
import { sentSecretsErrorText } from "@/lib/secrets-client";
import { emptyClipboard, type EntryFormProps, type ImportPlan } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { PlanStep, ServerNote } from "./plan-step";
import { SecretField } from "./secret-field";

const textOf = messageOf("Writer could not import the secrets.", sentSecretsErrorText);
const TITLE = "Import secrets";

/** The secrets of an encrypted file (ADR 2026-12-31): the file and its password, then what the
 *  import would do, then the import, on this computer or on the window's server. Rust holds the
 *  file; this page gets names. */
export function ImportForm(props: EntryFormProps) {
  const { client, info, onCancel } = props;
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

  if (plan) {
    const step = { ...props, work, plan, onPlan: setPlan, textOf };
    return <PlanStep {...step} title={TITLE} action="Import" says="Importing…" />;
  }

  return (
    <EntryFrame
      title={TITLE}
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
      <ServerNote info={info} />
    </EntryFrame>
  );
}
