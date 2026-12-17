import { useState } from "react";
import { folderChoiceAllow, folderChoiceProblem } from "@/lib/folder-choices-client";
import {
  FOLDERS_KEYS,
  MODE_WORDS,
  VAULT_WRITES_ALLOWS,
  VAULT_WRITES_TITLE,
  SAVED_RESULTS_TEXT,
  CHAT_TEMP_TEXT,
  WHOLE_VAULT_TEXT,
  isSavedResultsRow,
  isChatTempRow,
  isInfoRow,
  isVaultRow,
  isWholeVaultRow,
  vaultPath,
  type FolderRow,
} from "@/lib/secret-copy";

type Mode = FolderRow["mode"];

/** What the user chose for the rows of a card: the Read-only / Read and write picker's state. */
export interface FolderModes {
  /** The mode a row is set to now (a row that asked read-only stays read-only). */
  modeOf(row: FolderRow): Mode;
  /** The real folders the user made read-only though the request asked to write: what the answer
   *  carries (`readOnly`), so the run gets a mode stricter than the request, never wider. */
  readOnly: string[];
  /** Sets a row's mode. Only a row that asked to write has a choice. */
  select(folder: string, mode: Mode): void;
  /** "Allow writing here": confirmed natively; on success the row can be Read and write. */
  allowWrite(folder: string): Promise<void>;
  /** "Allow sockets": confirmed natively; on success the row says so. */
  allowSockets(folder: string): Promise<void>;
  /** Is writing allowed for this row (it was, or the user just allowed it)? */
  writeAllowed(row: FolderRow): boolean;
  socketsAllowed(row: FolderRow): boolean;
  /** What the last native choice could not do, or null (a declined dialog says nothing). */
  problem: string | null;
}

/**
 * The picker's state for the folders of one card (`folders` may arrive after the first render: the
 * skill card loads its preview). Read and write is preselected only for a row that asked for it
 * and may write; every other row that asked to write starts Read-only, "Asked to write" (ADR
 * 2026-12-04, "The cards"). A row that asked read-only has nothing to choose. Keep it per card (a
 * new request is a new component).
 */
export function useFolderModes(folders: readonly FolderRow[]): FolderModes {
  const [chosen, setChosen] = useState<Readonly<Record<string, Mode>>>({});
  const [written, setWritten] = useState<ReadonlySet<string>>(new Set());
  const [socketed, setSocketed] = useState<ReadonlySet<string>>(new Set());
  const [problem, setProblem] = useState<string | null>(null);
  const writeAllowed = (row: FolderRow) => !row.writePending || written.has(row.folder);
  const modeOf = (row: FolderRow): Mode =>
    row.mode === "read" || !writeAllowed(row) ? "read" : (chosen[row.folder] ?? "readWrite");
  const readOnly = [
    ...new Set(
      folders.filter((r) => r.mode === "readWrite" && modeOf(r) === "read").map((r) => r.folder),
    ),
  ];
  const add = (set: ReadonlySet<string>, folder: string) => new Set(set).add(folder);
  async function choose(kind: "write" | "sockets", folder: string, done: () => void) {
    try {
      await folderChoiceAllow(kind, folder);
      setProblem(null);
      done();
    } catch (e) {
      // a declined dialog changes nothing and says nothing
      setProblem(folderChoiceProblem(e));
    }
  }
  return {
    modeOf,
    readOnly,
    select: (folder, mode) => setChosen((c) => ({ ...c, [folder]: mode })),
    allowWrite: (folder) =>
      choose("write", folder, () => {
        setWritten((w) => add(w, folder));
        setChosen((c) => ({ ...c, [folder]: "readWrite" }));
      }),
    allowSockets: (folder) => choose("sockets", folder, () => setSocketed((w) => add(w, folder))),
    writeAllowed,
    socketsAllowed: (row) => row.sockets || socketed.has(row.folder),
    problem,
  };
}

const MODE_LABEL: Record<Mode, string> = { read: "Read-only", readWrite: "Read and write" };
const MUTED = "text-[11.5px] text-[var(--text-muted)]";
const OPTION =
  "rounded-md border px-1.5 py-0.5 text-[11.5px] disabled:cursor-not-allowed disabled:opacity-50";
const LINK_BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-1.5 py-0.5 text-[11.5px] hover:bg-[var(--item-hover-bg)]";

/** Read-only / Read and write for one row that asked to write; Read and write waits for the
 *  user's own "Allow writing here" when the folder is not on the write list. */
function ModePicker({ row, modes }: { row: FolderRow; modes: FolderModes }) {
  const mode = modes.modeOf(row);
  const canWrite = modes.writeAllowed(row);
  const option = (value: Mode, disabled: boolean) => (
    <button
      type="button"
      role="radio"
      aria-checked={mode === value}
      disabled={disabled}
      data-folder-mode-option={value}
      onClick={() => modes.select(row.folder, value)}
      className={`${OPTION} ${
        mode === value
          ? "border-[var(--link-color)] text-[var(--text-primary)]"
          : "border-[var(--line-subtle)] text-[var(--text-muted)]"
      }`}
    >
      {MODE_LABEL[value]}
    </button>
  );
  return (
    <>
      <span role="radiogroup" aria-label={`Access to ${row.folder}`} className="inline-flex gap-1">
        {option("read", false)}
        {option("readWrite", !canWrite)}
      </span>
      {!canWrite && (
        <>
          <span data-folder-asked-to-write className={MUTED}>
            Asked to write
          </span>
          <button
            type="button"
            data-folder-allow-write
            className={LINK_BUTTON}
            onClick={() => void modes.allowWrite(row.folder)}
          >
            Allow writing here
          </button>
        </>
      )}
    </>
  );
}

/** A fixed row of a card with no choice (the whole vault, the chat's saved tool results). */
const FIXED_ROW = "mb-2 rounded-md border border-[var(--link-color)] p-2 text-[13px] font-semibold";

/**
 * The folders of the home folder a run is granted (ADR 2026-12-04), one row each with its mode
 * ("declared → real" when the name asked for was a link to another folder), and the sentence that
 * says what that gives the script. The one rendering for the run card and the skill card; renders
 * nothing for no folders. With `modes` (`useFolderModes`) a row that asked to write has the
 * Read-only / Read and write picker and a folder that holds a socket offers "Allow sockets";
 * without it the rows only show what was asked.
 */
export function FolderGrants({
  folders,
  modes,
}: {
  folders: readonly FolderRow[];
  modes?: FolderModes;
}) {
  const whole = folders.some(isWholeVaultRow);
  const results = folders.some(isSavedResultsRow);
  const temp = folders.some(isChatTempRow);
  const vault = folders.filter(isVaultRow);
  const home = folders.filter((r) => !isVaultRow(r) && !isWholeVaultRow(r) && !isInfoRow(r));
  return (
    <>
      {whole && (
        <p data-whole-vault className={FIXED_ROW}>
          {WHOLE_VAULT_TEXT}
        </p>
      )}
      {results && (
        <p data-saved-results className={FIXED_ROW}>
          {SAVED_RESULTS_TEXT}
        </p>
      )}
      {temp && (
        <p data-chat-temp className={FIXED_ROW}>
          {CHAT_TEMP_TEXT}
        </p>
      )}
      <VaultWrites rows={vault} modes={modes} />
      <HomeFolders folders={home} modes={modes} />
    </>
  );
}

/**
 * "Writes to the vault" (ADR 2026-12-10): the vault paths a run may create, change and delete, each
 * with its Read-only / Read and write picker (the user can only make a row stricter). Loud on
 * purpose: a bordered block with its own title, never a quiet line; renders nothing without rows.
 */
function VaultWrites({ rows, modes }: { rows: readonly FolderRow[]; modes?: FolderModes }) {
  if (rows.length === 0) return null;
  const writes = rows.some((r) => (modes ? modes.modeOf(r) : r.mode) === "readWrite");
  return (
    <div
      data-vault-writes
      className="mb-2 rounded-md border border-[var(--link-color)] p-2 text-[12.5px]"
    >
      <p data-vault-writes-title className="mb-1 text-[13px] font-semibold">
        {VAULT_WRITES_TITLE}
      </p>
      <ul className="space-y-0.5">
        {rows.map((row) => (
          <li
            key={`${row.folder}\u0000${row.mode}`}
            data-vault-write
            className="flex flex-wrap items-baseline gap-x-2"
          >
            <code className="break-all font-medium">{vaultPath(row)}</code>
            {modes && row.mode === "readWrite" ? (
              <ModePicker row={row} modes={modes} />
            ) : (
              <span data-vault-write-mode className={MUTED}>
                {MODE_WORDS[row.mode]}
              </span>
            )}
          </li>
        ))}
      </ul>
      {writes && (
        <p data-vault-writes-allows className="mt-1 text-[12px] font-medium">
          {VAULT_WRITES_ALLOWS}
        </p>
      )}
    </div>
  );
}

function HomeFolders({ folders, modes }: { folders: readonly FolderRow[]; modes?: FolderModes }) {
  if (folders.length === 0) return null;
  return (
    <div data-folder-grants>
      <ul className="space-y-0.5">
        {folders.map((row) => (
          <li
            key={`${row.folder}\u0000${row.mode}`}
            data-folder-grant
            className="flex flex-wrap items-baseline gap-x-2 text-[12.5px]"
          >
            {row.declared != null && (
              <>
                <code data-folder-declared className="break-all">
                  {row.declared}
                </code>
                <span aria-hidden>→</span>
              </>
            )}
            <code className="break-all">{row.folder}</code>
            {modes && row.mode === "readWrite" ? (
              <ModePicker row={row} modes={modes} />
            ) : (
              <span data-folder-grant-mode className={MUTED}>
                {MODE_WORDS[row.mode]}
              </span>
            )}
            {!modes && row.writePending && (
              <span data-folder-write-pending className={MUTED}>
                not allowed to write yet
              </span>
            )}
            {(modes ? modes.socketsAllowed(row) : row.sockets) && (
              <span data-folder-sockets className={MUTED}>
                unix sockets allowed
              </span>
            )}
            {modes && row.hasSocket && !modes.socketsAllowed(row) && (
              <button
                type="button"
                data-folder-allow-sockets
                className={LINK_BUTTON}
                onClick={() => void modes.allowSockets(row.folder)}
              >
                Allow sockets
              </button>
            )}
            {row.hidden.map((name) => (
              <span
                key={`h:${name}`}
                data-folder-hidden
                className="basis-full text-[11.5px] text-[var(--text-muted)]"
              >
                <code>{name}</code> hidden: use a Writer secret
              </span>
            ))}
            {row.loginTokens.map((name) => (
              <span
                key={`t:${name}`}
                data-folder-login-tokens
                className="basis-full text-[11.5px] text-[var(--text-muted)]"
              >
                <code>{name}</code> hidden (login tokens): grant it by its own path
              </span>
            ))}
          </li>
        ))}
      </ul>
      {modes?.problem && (
        <p role="alert" data-folder-problem className="mt-1 text-[12px] text-red-500">
          {modes.problem}
        </p>
      )}
      <p data-folder-grants-keys className="mt-1 text-[12px] font-medium">
        {FOLDERS_KEYS}
      </p>
    </div>
  );
}
