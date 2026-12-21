import { NOTE_TIMESTAMPS_SETTING } from "@/lib/note-timestamps";
import type { SettingKey } from "@/lib/settings-schema";
import { useBooleanSetting } from "./use-settings";

/** Does this vault keep `created_at` and `updated_at` (its switch, `workspace.note-timestamps`)?
 *  The one reader on the web side: the panel's read-only rows follow it, as Rust's refusal does. */
export function useNoteTimestampsKept(): boolean {
  return useBooleanSetting(NOTE_TIMESTAMPS_SETTING as SettingKey, false);
}
