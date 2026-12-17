// What every surface that names a secret to the user says, once: the request card, the run
// approval card and the secret-entry window. The Rust side says the same to the model
// (`never_sees!`), and a test pins the two together.

/** The promise, in these words wherever a value is asked for or a secret is used. */
export const NEVER_SEES = "The agent never sees this value. Only Writer stores it.";

/** Under "Allow for this chat" on the shell route only: what the allowance reaches there (ADR
 *  2026-12-02, addendum D7). A skill's card says it with `shared/skill-allow-notes.json`. */
export const SHELL_CHAT_NOTE =
  "Programs the agent's shell starts in this chat can use these secrets too.";

/** Under the rows of the folders a run is granted (ADR 2026-12-04): what a grant gives the script. */
export const FOLDERS_KEYS =
  "The script can read every file in these folders, keys included; Writer can't hide them from its output.";

import vaultWrite from "@shared/vault-write-copy.json";

/** The row of a run that reads the whole vault and can send data out, and its words (ADR
 *  2026-12-11, 6; `shared/vault-write-copy.json`, read by `grants.rs` and `secret_confirm.rs`). */
export const WHOLE_VAULT_TEXT: string = vaultWrite.wholeVaultText;
const WHOLE_VAULT_ROW: string = vaultWrite.wholeVaultRow;
export const isWholeVaultRow = (row: { folder: string }): boolean => row.folder === WHOLE_VAULT_ROW;

/** The row of an online run that also reads the chat's saved tool results (decided 2026-12-17):
 *  information only, never part of what is approved (`grants::saved_results_folder`). */
export const SAVED_RESULTS_TEXT: string = vaultWrite.savedResultsText;
const SAVED_RESULTS_ROW: string = vaultWrite.savedResultsRow;
export const isSavedResultsRow = (row: { folder: string }): boolean =>
  row.folder === SAVED_RESULTS_ROW;

/** The row of an online run that is also given the chat's temp folder (decided 2026-12-17, as the
 *  saved results row): information only, never part of what is approved (`grants::chat_temp_folder`),
 *  and never a card by itself. */
export const CHAT_TEMP_TEXT: string = vaultWrite.chatTempText;
const CHAT_TEMP_ROW: string = vaultWrite.chatTempRow;
export const isChatTempRow = (row: { folder: string }): boolean => row.folder === CHAT_TEMP_ROW;

/** A row a card shows and no approval holds (`grants::InfoRows`). */
export const isInfoRow = (row: { folder: string }): boolean =>
  isSavedResultsRow(row) || isChatTempRow(row);

/** The rows of a card that are part of what is approved: every row but the information ones,
 *  which are shown only (what decides the card's buttons, as Rust decides the allowance). */
export const approvedRows = <T extends { folder: string }>(rows: readonly T[]): T[] =>
  rows.filter((r) => !isInfoRow(r));

/** The vault-write section of every approval (ADR 2026-12-10): the same words the native dialogs
 *  say (`shared/vault-write-copy.json`, read by `secret_confirm.rs` too). */
export const VAULT_WRITES_TITLE: string = vaultWrite.title;
export const VAULT_WRITES_ALLOWS: string = vaultWrite.allows;
export const VAULT_WRITES_CARD_TITLE: string = vaultWrite.cardTitle;
export const VAULT_WRITES_DIALOG_CLAUSE: string = vaultWrite.dialogClause;

/** How a vault row is spelled in a folder row (the Rust `grants::VAULT_PREFIX`, pinned to this file
 *  by a test). */
const VAULT_PREFIX: string = vaultWrite.rowPrefix;

/** Is this row a path of the vault (a vault write grant), not a folder of the home folder? */
export const isVaultRow = (row: { folder: string }): boolean => row.folder.startsWith(VAULT_PREFIX);

/** The vault-relative path of a vault row, as the person wrote it. */
export const vaultPath = (row: { folder: string }): string =>
  row.folder.startsWith(VAULT_PREFIX) ? row.folder.slice(VAULT_PREFIX.length) : row.folder;

/** A folder row as a list line says it (Settings > Skills "Allowed to run", the chat allowance
 *  line): a vault path says it writes ("writes vault: Reports/"), a home folder its mode only when
 *  it is read and write. */
export function folderLabel(row: { folder: string; mode: "read" | "readWrite" }): string {
  if (isWholeVaultRow(row)) return WHOLE_VAULT_TEXT.toLowerCase();
  if (isSavedResultsRow(row)) return SAVED_RESULTS_TEXT.toLowerCase();
  if (isChatTempRow(row)) return CHAT_TEMP_TEXT.toLowerCase();
  if (isVaultRow(row)) {
    return row.mode === "readWrite"
      ? `writes vault: ${vaultPath(row)}`
      : `vault: ${vaultPath(row)}`;
  }
  return row.mode === "readWrite" ? `${row.folder} (${MODE_WORDS.readWrite})` : row.folder;
}

/** One folder of a run as the app sends it (`Folder` of the generated bindings, the Rust
 *  `pysandbox::grants::Folder`): the real folder, the name it was asked for when that was a link,
 *  and the mode. The rules about which folders may be granted are Rust's; this only renders. */
export interface FolderRow {
  folder: string;
  declared?: string | null;
  mode: "read" | "readWrite";
  /** Read and write was asked for and is not allowed for this folder yet. */
  writePending: boolean;
  /** The user allowed unix sockets for this folder. */
  sockets: boolean;
  /** A unix socket file is inside it: the card offers "Allow sockets". */
  hasSocket: boolean;
  /** Credential files inside it the run does not see (names only). */
  hidden: string[];
  /** Login-token folders inside it the run does not see (granted by their own path only). */
  loginTokens: string[];
}

/** The words of a mode (the same as `Mode::label` in Rust, which the native dialogs use; a test
 *  ties the two). */
export const MODE_WORDS: Record<FolderRow["mode"], string> = {
  read: "read-only",
  readWrite: "read and write",
};
