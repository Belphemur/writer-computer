import { useEffect, useState, type ComponentType } from "react";
import type { SecretEntryTask } from "@/lib/secrets-client";
import type { EntryClient, EntryFormProps, EntryInfo } from "./client";
import { ExportForm } from "./export-form";
import { ImportForm } from "./import-form";
import { ValueForm } from "./value-form";

/** What each task of the window shows. */
const FORMS: Record<SecretEntryTask, ComponentType<EntryFormProps>> = {
  save: ValueForm,
  export: ExportForm,
  import: ImportForm,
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
  const cancel = () => void client.cancel().catch(() => {});

  if (gone) {
    return (
      <main className="entry">
        <p className="problem" role="alert">
          This window is no longer asking for a value.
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
