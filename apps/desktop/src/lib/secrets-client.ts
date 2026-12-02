// Client for Settings > Secrets. Names only: no command returns a value to the UI, and the UI
// has no way to read one. Tests fake `SecretsClient`; the default uses Tauri's `invoke`.
import { invoke } from "@tauri-apps/api/core";

import rules from "@shared/secret-rules.json";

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

/** The agent's rule for a secret it may use (Rust `check_agent_secret`): the reason it cannot be
 *  granted, or null. Never quotes the value. */
export function agentSecretProblem(id: string, value: string): string | null {
  if (!isEnvSecretName(id)) return "The name must look like JIRA_TOKEN.";
  if (isReservedSecretName(id)) return "The sandbox sets this variable itself.";
  if (new TextEncoder().encode(value).length < rules.agentMinValueBytes)
    return `The value needs at least ${rules.agentMinValueBytes} characters.`;
  return null;
}

export interface SecretEntry {
  id: string;
  /** The ids of the consumers this secret is granted to. */
  consumers: string[];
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
  set(id: string, value: string): Promise<void>;
  delete(id: string): Promise<void>;
}

export const tauriSecretsClient: SecretsClient = {
  listIds: () => invoke("secrets_list_ids"),
  listEntries: () => invoke("secrets_list_entries"),
  setAccess: (id, consumer, on) => invoke("secrets_set_access", { id, consumer, on }),
  approvals: () => invoke("secrets_approvals"),
  revokeApproval: (secret, project) => invoke("secrets_revoke_approval", { secret, project }),
  set: (id, secret) => invoke("secrets_set", { id, secret }),
  delete: (id) => invoke("secrets_delete", { id }),
};
