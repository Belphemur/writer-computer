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

/** One folder of a run as the app sends it (`Folder` of the generated bindings, the Rust
 *  `pysandbox::grants::Folder`): the real folder, the name it was asked for when that was a link,
 *  and the mode. The rules about which folders may be granted are Rust's; this only renders. */
export interface FolderRow {
  folder: string;
  declared: string | null;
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
