import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { isEligibleNote, NOTE_TIMESTAMPS_SETTING } from "@/lib/note-timestamps";
import { relativeInVault } from "@/lib/paths";
import { SETTINGS_SCHEMA, type SettingKey } from "@/lib/settings-schema";
import { useBooleanSetting } from "./use-settings";

/** The switch's default, from the schema (the one place the flip is made). */
const SWITCH_DEFAULT =
  SETTINGS_SCHEMA.find((d) => d.key === NOTE_TIMESTAMPS_SETTING)?.default === true;

/** Does Writer keep `created_at` and `updated_at` in the note at `filePath`: the vault's switch
 *  (`workspace.note-timestamps`) is on AND the note is one that carries them (Rust's
 *  `note_stamp::eligible`)? The one reader on the web side: the panel's read-only rows follow it,
 *  as Rust's refusal does, so a note Rust leaves alone (a project's `.claude/agents/a.md`, a
 *  drawing) keeps ordinary editable rows. */
export function useNoteTimestampsKept(filePath: string): boolean {
  const kept = useBooleanSetting(NOTE_TIMESTAMPS_SETTING as SettingKey, SWITCH_DEFAULT);
  const root = useWorkspaceRoot();
  const rel = root ? relativeInVault(filePath, root) : null;
  return kept && rel !== null && isEligibleNote(rel);
}
