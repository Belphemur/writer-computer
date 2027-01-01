// Client for Settings > Secrets. Names only: no command returns a value to the UI, and the UI
// has no way to read one. Tests fake `SecretsClient`; the default uses Tauri's `invoke`.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import codes from "@shared/secret-errors.json";
import rules from "@shared/secret-rules.json";
import { errorMessage } from "@/lib/error-message";

/** The event the secret-entry window's opener hears when something was stored (`secret_entry.rs`
 *  `DONE_EVENT`): the name and a flag of a value, or the names of an import. Never a value. */
export const SECRET_ENTRY_DONE = "secret-entry:done";

/** What the secret-entry window does (Rust `Task`). */
export type SecretEntryTask = "save" | "export" | "import" | "send";

/** The event the opener hears when a save, an export, an import or a send the user had cancelled meanwhile
 *  failed: the window that would have shown it is closed. Never a value. */
export const SECRET_ENTRY_FAILED = "secret-entry:failed";
export interface SecretEntryFailed {
  task: SecretEntryTask;
  /** The secret of a save. */
  name: string | null;
  message: string;
}

const withoutClass = (e: unknown): string => errorMessage(e).replace(/^IO error:\s*/i, "");

/** Whether a server did not answer a value it was sent: it may have stored it. Rust puts the code in
 *  front (`shared/secret-errors.json`, read by both); only a write to a server ends so. */
const maybeSaved = (e: unknown): boolean => withoutClass(e).startsWith(`${codes.maybeStored}:`);

/** What to show of a secret or folder command's rejection: its words, without the error class or the
 *  code Rust puts in front ("EPERM: not confirmed in the dialog; …"). Every surface that shows one
 *  uses it, or `sentSecretErrorText` where a value went to a server. */
export const secretErrorText = (e: unknown): string => withoutClass(e).replace(/^E[A-Z]+:\s*/, "");

/** The same where a value was sent to a server. */
export const sentSecretErrorText = (e: unknown): string =>
  maybeSaved(e) ? "It may have been saved: check the server." : secretErrorText(e);

/** The same where many were sent. */
export const sentSecretsErrorText = (e: unknown): string =>
  maybeSaved(e) ? "The secrets may have been saved: check the server." : secretErrorText(e);

/** The same for a save that is over and whose window is gone: it names the secret. */
export const secretSaveFailedText = (name: string, e: unknown): string =>
  maybeSaved(e)
    ? `"${name}" may have been saved: check the server.`
    : `"${name}" was not saved: ${secretErrorText(e)}`;

const DONE_WORD = { export: "exported", import: "imported", send: "sent" } as const;

/** What to show of a `SECRET_ENTRY_FAILED`. */
export function secretEntryFailedText({ task, name, message }: SecretEntryFailed): string {
  if (task === "save") return secretSaveFailedText(name ?? "", message);
  const why = sentSecretsErrorText(message);
  return maybeSaved(message) ? why : `The secrets were not ${DONE_WORD[task]}: ${why}`;
}

/** The rules for a secret's name and value are one shared file, `shared/secret-rules.json`, read
 *  by Rust (`secret_consumers.rs`) and here; its cases pin both. */

/** Obsidian's rule for secret ids: lowercase letters, digits and dashes (the plugin host's
 *  `SecretStorage` imports this one definition). */
export const SECRET_ID_RE = new RegExp(rules.obsidianName);
export const isValidSecretId = (id: string): boolean =>
  id.length <= rules.idMaxLength && SECRET_ID_RE.test(id);

/** An environment-variable name (`JIRA_TOKEN`): what a secret an agent may use needs, and what a
 *  plugin may never create. */
export const ENV_SECRET_RE = new RegExp(rules.envName);
export const isEnvSecretName = (id: string): boolean =>
  id.length <= rules.envNameMaxLength && ENV_SECRET_RE.test(id);

/** What Settings > Secrets accepts as a name (Rust `is_valid_secret_name`). */
export const isValidSettingsSecretName = (id: string): boolean =>
  isValidSecretId(id) || isEnvSecretName(id);

/** A name the sandbox sets in a run's environment itself: never handed to a run. */
export const isReservedSecretName = (id: string): boolean =>
  rules.reservedNames.includes(id) || rules.reservedPrefixes.some((p) => id.startsWith(p));

/** The least characters of an export's password (Rust checks it; this is for the hint). */
export const EXPORT_PASSWORD_MIN_CHARS: number = rules.exportPasswordMinChars;

/** The agent's rule for a secret it may use (Rust `check_agent_secret`): the reason it cannot be
 *  granted, or null. Never quotes the value. */
export function agentSecretProblem(id: string, value: string): string | null {
  return agentSecretNameProblem(id) ?? agentSecretValueProblem(value);
}

/** The name half of the agent's rule. */
export function agentSecretNameProblem(id: string): string | null {
  if (!isEnvSecretName(id)) return "The name must look like JIRA_TOKEN.";
  if (isReservedSecretName(id)) return "The sandbox sets this variable itself.";
  return null;
}

/** The value half of the agent's rule. */
export function agentSecretValueProblem(value: string): string | null {
  if (new TextEncoder().encode(value).length < rules.agentMinValueBytes)
    return `The value needs at least ${rules.agentMinValueBytes} characters.`;
  return null;
}

export interface SecretEntry {
  id: string;
  /** The ids of the consumers this secret is granted to. */
  consumers: string[];
  /** The projects (canonical folder paths) the agent may use it in; null or absent: every
   *  project. A secret a chat's card saved or granted starts limited to that chat's project. */
  agentProjects?: string[] | null;
}

/** A reader of secrets whose feature is on: one toggle each. */
export interface SecretConsumer {
  id: string;
  label: string;
}

export interface SecretApproval {
  /** The secret's name; `*` is the approval of online runs that use no secret. */
  secret: string;
  /** The project's folder. */
  project: string;
}

export interface SecretsClient {
  listIds(): Promise<string[]>;
  listEntries(): Promise<{ entries: SecretEntry[]; consumers: SecretConsumer[] }>;
  setAccess(id: string, consumer: string, on: boolean): Promise<void>;
  approvals(): Promise<SecretApproval[]>;
  revokeApproval(secret: string, project: string): Promise<void>;
  /** Opens the secret-entry window for `id` (a new secret or a replaced value): the value is
   *  typed there, in a window that loads no plugin code, and this client never sees one. */
  openEntry(id: string): Promise<void>;
  /** Opens the same window to export secrets to an encrypted file: the names, the password and the
   *  file are chosen there. */
  openExport(): Promise<void>;
  /** Opens it to import such a file; `SECRET_ENTRY_DONE` says when the secrets are stored. */
  openImport(): Promise<void>;
  /** Makes the agent's use of `id` cover every project (asks in a native dialog). */
  widenAgent(id: string): Promise<void>;
  /** Hears that the window stored something (names, never a value); returns the
   *  unsubscribe. */
  onEntryDone(cb: () => void): Promise<() => void>;
  delete(id: string): Promise<void>;
}

export const tauriSecretsClient: SecretsClient = {
  listIds: () => invoke("secrets_list_ids"),
  listEntries: () => invoke("secrets_list_entries"),
  setAccess: (id, consumer, on) => invoke("secrets_set_access", { id, consumer, on }),
  approvals: () => invoke("secrets_approvals"),
  revokeApproval: (secret, project) => invoke("secrets_revoke_approval", { secret, project }),
  openEntry: (id) => invoke("secrets_entry_open", { id }),
  openExport: () => invoke("secrets_export_open"),
  openImport: () => invoke("secrets_import_open"),
  widenAgent: (id) => invoke("secrets_widen_agent", { id }),
  onEntryDone: (cb) => listen(SECRET_ENTRY_DONE, () => cb()),
  delete: (id) => invoke("secrets_delete", { id }),
};
