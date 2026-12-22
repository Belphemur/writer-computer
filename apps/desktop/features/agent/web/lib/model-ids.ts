/**
 * The model names the agent pane stores and passes as `--model`. The models themselves are never
 * listed here: each backend says its own (Claude's come from the CLI, `live-models.ts`), so a new
 * model shows up without an edit. Only the one name that is not a model stays: `default`, "no
 * flag, the CLI chooses".
 */

/** What is stored and shown for "the backend's own default"; the setting holds "" for it. */
export const DEFAULT_MODEL_ID = "default";

/** Same rule as the Rust `--model` validation (spec section 7). */
const MODEL_ID_RE = /^[A-Za-z0-9._:[\]/-]+$/;

export function isValidModelId(id: string): boolean {
  return MODEL_ID_RE.test(id) && !id.startsWith("-");
}

/** `agent.model` "" means the CLI default, same as `default`. */
export const modelSettingToId = (value: unknown): string =>
  typeof value === "string" && value.trim() ? value.trim() : DEFAULT_MODEL_ID;

export const modelIdToSetting = (id: string): string => (id === DEFAULT_MODEL_ID ? "" : id);

export type ModelChoice = {
  id: string;
  label: string;
  /** A live backend's provider and the model's bare name (the menu groups by provider and then
   *  drops the suffix `label` carries). */
  provider?: string;
  name?: string;
  /** What to put in `AgentSettings.model` / `--model`: null for the CLI default. */
  value: string | null;
  supportsEffort: boolean;
  /** The effort levels the model offers; absent: all of them (a model the list does not describe). */
  efforts?: readonly string[];
  /** Switched off in Settings but kept because the chat runs it: the chip says so. */
  off?: boolean;
};
