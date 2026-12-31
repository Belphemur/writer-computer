import { useEffect, useRef, useState } from "react";
import { EXPORT_PASSWORD_MIN_CHARS, secretErrorText } from "@/lib/secrets-client";
import type { EntryFormProps } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { SecretField } from "./secret-field";

/** Chosen secrets to an encrypted file (ADR 2026-12-31). Rust judges the password, asks where to
 *  save and encrypts: what is typed here goes to it and nowhere else. */
export function ExportForm({ client, info, onCancel }: EntryFormProps) {
  const [left, setLeft] = useState<ReadonlySet<string>>(new Set());
  const [password, setPassword] = useState("");
  const [repeated, setRepeated] = useState("");
  const work = useWork();
  const first = useRef<HTMLInputElement>(null);
  useEffect(() => first.current?.focus(), []);

  const chosen = info.names.filter((n) => !left.has(n));

  function toggle(name: string) {
    const next = new Set(left);
    if (!next.delete(name)) next.add(name);
    setLeft(next);
  }

  // a cancelled save dialog leaves everything as it was
  const save = () =>
    void work.run(
      "Exporting…",
      () => client.export(chosen, password, repeated),
      messageOf("Writer could not export the secrets.", secretErrorText),
    );

  return (
    <EntryFrame
      title="Export secrets"
      work={work}
      action="Export"
      ready={chosen.length > 0}
      onAction={save}
      onCancel={onCancel}
    >
      <label className="check">
        <input
          type="checkbox"
          checked={left.size === 0}
          data-entry-all
          onChange={() => setLeft(new Set(left.size === 0 ? info.names : []))}
        />
        All secrets
      </label>
      <ul className="names">
        {info.names.map((name) => (
          <li key={name}>
            <label className="check">
              <input
                type="checkbox"
                checked={!left.has(name)}
                data-entry-choose={name}
                onChange={() => toggle(name)}
              />
              <code>{name}</code>
            </label>
          </li>
        ))}
      </ul>
      <SecretField
        ref={first}
        label="Password"
        value={password}
        onType={setPassword}
        onEnter={save}
        data-entry-password
      />
      {/* only this one empties the clipboard: a copied password is pasted twice */}
      <SecretField
        label="Repeat password"
        value={repeated}
        onType={setRepeated}
        onEnter={save}
        onPasted={() => void client.clearClipboard().catch(() => {})}
        data-entry-repeated
      />
      <p className="note">
        At least {EXPORT_PASSWORD_MIN_CHARS} characters. Writer cannot recover it.
      </p>
    </EntryFrame>
  );
}
