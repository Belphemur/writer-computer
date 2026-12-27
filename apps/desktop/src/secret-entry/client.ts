// The secret-entry window's three commands (`plugin:secret-entry|*`, granted to this window only by
// `capabilities/secret-entry.json`). Nothing here takes a value out of the window except `submit`,
// which hands it to Rust, and nothing returns one: `info` says what is asked, never a value.
import { invoke } from "@tauri-apps/api/core";

export interface EntryInfo {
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
}

export interface EntryClient {
  info(): Promise<EntryInfo>;
  /** Stores the value (the typed one, else the one that came with the request). Rejects with a
   *  message that never carries the value. The window closes itself on success. */
  submit(name: string | null, value: string | null): Promise<void>;
  cancel(): Promise<void>;
  /** Empties the clipboard after a paste into the value field took what it held, so a secret
   *  copied from a password manager does not stay there for the main window (and a plugin in
   *  it) to read. The window's only clipboard permission (`clipboard-manager:allow-clear`). */
  clearClipboard(): Promise<void>;
}

export const tauriEntryClient: EntryClient = {
  info: () => invoke("plugin:secret-entry|info"),
  submit: (name, value) => invoke("plugin:secret-entry|submit", { name, value }),
  cancel: () => invoke("plugin:secret-entry|cancel"),
  clearClipboard: () => invoke("plugin:clipboard-manager|clear"),
};
