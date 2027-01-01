import { useCallback, useEffect, useState, type ComponentType } from "react";
import type { SecretEntryTask } from "@/lib/secrets-client";
import type { EntryClient, EntryFormProps, EntryInfo } from "./client";
import { ExportForm } from "./export-form";
import { ImportForm } from "./import-form";
import { SendForm } from "./send-form";
import { ValueForm } from "./value-form";

/** What each task of the window shows. */
const FORMS: Record<SecretEntryTask, ComponentType<EntryFormProps>> = {
  save: ValueForm,
  export: ExportForm,
  import: ImportForm,
  send: SendForm,
};

/**
 * The window where a secret's value, or the password of an export, is typed: outside the main
 * window, which also runs community plugins. It asks Rust what it was opened for and shows that form.
 */
export function SecretEntry({ client }: { client: EntryClient }) {
  const [info, setInfo] = useState<EntryInfo | null>(null);
  const [gone, setGone] = useState(false);

  useEffect(() => {
    let live = true;
    client.info().then(
      (i) => live && setInfo(i),
      () => live && setGone(true),
    );
    return () => {
      live = false;
    };
  }, [client]);

  // Never waits for work under way: the window closes at once, and the window that opened it hears
  // from Writer how it ended.
  const cancel = useCallback(() => void client.cancel().catch(() => {}), [client]);

  // Heard on the document, in every step: a button that is disabled while it works, or goes away with
  // its step, leaves the focus on nothing.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") cancel();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [cancel]);

  if (gone) {
    return (
      <main className="entry">
        <p className="problem" role="alert">
          This window is no longer in use.
        </p>
        <div className="actions">
          <button type="button" onClick={cancel}>
            Close
          </button>
        </div>
      </main>
    );
  }
  if (!info) return <main className="entry" aria-busy="true" />;
  const Form = FORMS[info.task];
  return <Form client={client} info={info} onCancel={cancel} />;
}
