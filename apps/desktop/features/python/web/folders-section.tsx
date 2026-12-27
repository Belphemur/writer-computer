import { useCallback, useEffect, useState } from "react";
import { RuleList } from "@/components/rule-list";
import {
  folderChoiceForget,
  folderChoices,
  type FolderChoice,
  type FolderChoices,
} from "@/lib/folder-choices-client";
import { secretErrorText } from "@/lib/secrets-client";

/** One list of real folders (`~/a/b`): Remove on each, never asking. Writer's own list has none. */
function FolderList({
  title,
  folders,
  choice,
  onRemove,
}: {
  title: string;
  folders: string[];
  choice: FolderChoice | "builtin";
  onRemove?: (folder: string) => void;
}) {
  return (
    <div data-folder-list={choice}>
      <h4 className="mb-1 mt-3 text-[12.5px] font-medium text-[var(--text-muted)]">{title}</h4>
      <RuleList
        rows={folders.map((f) => ({ key: f, marker: f, text: f }))}
        error={null}
        empty="None."
        readOnly={!onRemove}
        onRemove={(f) => onRemove?.(f)}
        rowAttribute="data-folder-choice"
      />
    </div>
  );
}

/** Folders of the home folder a run may write or open sockets in beyond Writer's own list (ADR
 *  2026-12-04). They are added from a card (a native dialog confirms); here they are removed. */
export function Folders() {
  const [choices, setChoices] = useState<FolderChoices | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async () => {
    try {
      setChoices(await folderChoices());
      setError(null);
    } catch (e) {
      setError(secretErrorText(e));
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);

  async function remove(choice: FolderChoice, folder: string) {
    try {
      await folderChoiceForget(choice, folder);
    } catch (e) {
      setError(secretErrorText(e));
    }
    await load();
  }

  return (
    <div data-python-folders>
      <h3 className="mb-0 mt-4 text-[13px] font-medium text-[var(--text-muted)]">Folders</h3>
      {error && (
        <div role="alert" className="mb-2 text-[13px] text-red-500">
          {error}
        </div>
      )}
      {choices && (
        <>
          <FolderList title="Writer's write list" folders={choices.builtin} choice="builtin" />
          <FolderList
            title="Your write list"
            folders={choices.writable}
            choice="write"
            onRemove={(f) => void remove("write", f)}
          />
          <FolderList
            title="Unix sockets allowed"
            folders={choices.sockets}
            choice="sockets"
            onRemove={(f) => void remove("sockets", f)}
          />
        </>
      )}
    </div>
  );
}
