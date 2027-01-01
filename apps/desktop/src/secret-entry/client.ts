// The secret-entry window's commands (`plugin:secret-entry|*`, granted to this window only by
// `capabilities/secret-entry.json`). A value goes out of the window by `submit` and a password by
// `export` and `preview`, each to Rust, and nothing returns one: `info` says what is asked, and an
// import or a send what it would do, by name.
import { invoke } from "@tauri-apps/api/core";
import type { SecretEntryTask } from "@/lib/secrets-client";

export interface EntryInfo {
  /** What this window does: which form it shows. */
  task: SecretEntryTask;
  /** The names an export or a send can choose from. */
  names: string[];
  /** Those ticked at first. */
  ticked: string[];
  /** The fixed name, or null when this window asks for it (a token found in the composer). */
  name: string | null;
  suggested: string | null;
  /** A value came with the request and is held by Writer: it is never sent back to this page. */
  hasPrefill: boolean;
  /** The value is for the agent, in one project (`folder`) or in every one; else a secret of
   *  Settings or of a feature. */
  agent: boolean;
  folder: string | null;
  /** The value is a built-in feature's own secret: the feature's id. */
  feature: string | null;
  /** The value goes to this server (its name) and is stored there, for the server's agent. */
  server: string | null;
  /** Where that server is: the value goes to this address and nowhere else. */
  serverAddress: string | null;
  /** A secret of this name is stored: saving replaces it. */
  replaces: boolean;
  /** Writer keeps the value in memory until the person sends it to that server. */
  held: boolean;
  /** What to know of the value's form, or of the one Writer holds. Never a part of a value. */
  note: string | null;
}

/** What an import does, by name (Rust `ImportPlan`). */
export interface ImportPlan {
  added: string[];
  replaced: string[];
  /** What the server's agent could not use: left out. */
  skipped: string[];
}

export interface EntryClient {
  info(): Promise<EntryInfo>;
  /** Stores the value (the typed one, else the one that came with the request). Rejects with a
   *  message that never carries the value. The window closes itself on success. */
  submit(name: string | null, value: string | null): Promise<void>;
  cancel(): Promise<void>;
  /** Asks where to save, then writes the encrypted file; the window closes itself. False: the
   *  person cancelled that dialog. */
  export(names: string[], password: string, repeated: string): Promise<boolean>;
  /** Asks for the file of an import: its name (Rust keeps the path), or null when cancelled. */
  chooseFile(): Promise<string | null>;
  /** Opens the chosen file and says what importing it would do. Writes nothing. */
  preview(password: string): Promise<ImportPlan>;
  /** Asks the window's server what sending these would do. Writes nothing. */
  previewSend(names: string[]): Promise<ImportPlan>;
  /** Imports or sends what the preview showed; the window closes itself. A plan: the secrets changed since,
   *  nothing was written, and this is what an import would do now. */
  import(): Promise<ImportPlan | null>;
  /** Empties the clipboard after a paste into the value field took what it held, so a secret
   *  copied from a password manager does not stay there for the main window (and a plugin in
   *  it) to read. The window's only clipboard permission (`clipboard-manager:allow-clear`). */
  clearClipboard(): Promise<void>;
}

/** For a field's `onPasted`: what was pasted does not stay in the clipboard. */
export const emptyClipboard = (client: EntryClient) => () =>
  void client.clearClipboard().catch(() => {});

/** What each form of the window gets. */
export interface EntryFormProps {
  client: EntryClient;
  info: EntryInfo;
  onCancel: () => void;
}

export const tauriEntryClient: EntryClient = {
  info: () => invoke("plugin:secret-entry|info"),
  submit: (name, value) => invoke("plugin:secret-entry|submit", { name, value }),
  cancel: () => invoke("plugin:secret-entry|cancel"),
  export: (names, password, repeated) =>
    invoke("plugin:secret-entry|export", { names, password, repeated }),
  chooseFile: () => invoke("plugin:secret-entry|choose_file"),
  preview: (password) => invoke("plugin:secret-entry|preview", { password }),
  previewSend: (names) => invoke("plugin:secret-entry|preview_send", { names }),
  import: () => invoke("plugin:secret-entry|import"),
  clearClipboard: () => invoke("plugin:clipboard-manager|clear"),
};
