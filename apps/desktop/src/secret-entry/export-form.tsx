import { useEffect, useRef, useState } from "react";
import { EXPORT_PASSWORD_MIN_CHARS, secretErrorText } from "@/lib/secrets-client";
import { emptyClipboard, type EntryFormProps } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { NameChoice, useNameChoice } from "./name-choice";
import { SecretField } from "./secret-field";

/** Chosen secrets to an encrypted file (ADR 2026-12-31). Rust judges the password, asks where to
 *  save and encrypts: what is typed here goes to it and nowhere else. */
export function ExportForm({ client, info, onCancel }: EntryFormProps) {
  const choice = useNameChoice(info);
  const [password, setPassword] = useState("");
  const [repeated, setRepeated] = useState("");
  const work = useWork();
  const first = useRef<HTMLInputElement>(null);
  useEffect(() => first.current?.focus(), []);

  // a cancelled save dialog leaves everything as it was
  const save = () =>
    void work.run(
      "Exporting…",
      () => client.export(choice.chosen, password, repeated),
      messageOf("Writer could not export the secrets.", secretErrorText),
    );

  return (
    <EntryFrame
      title="Export secrets"
      work={work}
      action="Export"
      ready={choice.chosen.length > 0}
      onAction={save}
      onCancel={onCancel}
    >
      <NameChoice {...choice} />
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
        onPasted={emptyClipboard(client)}
        data-entry-repeated
      />
      <p className="note">
        At least {EXPORT_PASSWORD_MIN_CHARS} characters. Writer cannot recover it.
      </p>
    </EntryFrame>
  );
}
