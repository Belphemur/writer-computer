// Client for the user's two standing choices about folders of the home folder (ADR 2026-12-04):
// where a script may write beyond Writer's own list, and where it may open unix sockets. Hand-typed
// like `secrets-client.ts` (the commands are core's, `commands/plugins.rs`). "Allow" is confirmed
// in a native dialog (a rejection means it was declined or could not be saved); "forget" never asks.
import { invoke } from "@tauri-apps/api/core";

export type FolderChoice = "write" | "sockets";

/** `folder_choices`: the real folders (`~/a/b`, each with everything under it). */
export interface FolderChoices {
  /** Writer's own write list (`shared/sandbox-folders.json`): not the user's to remove. */
  builtin: string[];
  writable: string[];
  sockets: string[];
}

export const folderChoices = (): Promise<FolderChoices> => invoke("secrets_folder_choices");

export const folderChoiceAllow = (choice: FolderChoice, folder: string): Promise<void> =>
  invoke("secrets_folder_choice_allow", { choice, folder });

export const folderChoiceForget = (choice: FolderChoice, folder: string): Promise<void> =>
  invoke("secrets_folder_choice_forget", { choice, folder });

/** What a rejected `folderChoiceAllow` says, or null for the user's own decline (nothing changed
 *  and nothing to report). */
export function folderChoiceProblem(e: unknown): string | null {
  const m =
    typeof e === "string"
      ? e
      : e && typeof e === "object" && "message" in e
        ? String((e as { message: unknown }).message)
        : String(e);
  return m.startsWith("EPERM") ? null : m;
}
