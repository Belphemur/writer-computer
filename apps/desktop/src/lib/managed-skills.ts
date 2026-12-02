import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";

/** Absolute paths of the Writer-managed skill folders of the open workspace (marker in SKILL.md). */
export function listManagedSkillDirs(): Promise<string[]> {
  return invoke("list_managed_skill_dirs");
}

/** The managed skill folder that holds `path`, given the folders `listManagedSkillDirs` returned. */
export function managedSkillDirFor(path: string, managedDirs: readonly string[]): string | null {
  const normalized = path.replace(/\\/g, "/");
  for (const dir of managedDirs) {
    const d = dir.replace(/\\/g, "/").replace(/\/$/, "");
    if (normalized === d || normalized.startsWith(d + "/")) return dir;
  }
  return null;
}

/** Rust's nudge that the migration of this window's vault took copies out (`{ removed }`, nothing else). */
export const SKILLS_MIGRATED_EVENT = "skills:migrated";

/** How many copies the migration took out of this window's vault; `null` while it has not run. */
export function skillsMigration(): Promise<number | null> {
  return invoke("skills_migration");
}

/** The sentence both the notice and the Settings > Agent line say (only for `removed > 0`). */
export function migrationText(removed: number): string {
  return `Writer's skills now load in every chat; removed ${removed} ${
    removed === 1 ? "copy" : "copies"
  } from the vault`;
}

/** The pending notice of this window's vault, once: Rust keeps it until asked for, so it is not
 *  lost when the migration ends before the page has mounted (and never shown for another vault). */
export function takeSkillsNotice(): Promise<number | null> {
  return invoke("take_skills_notice");
}

/** Shows the pending notice now and whenever Rust says one is ready; returns the stop. Asking is
 *  the only way to get it, so a nudge and a mount never show it twice. */
export function followSkillsMigration(): () => void {
  const show = () => {
    void takeSkillsNotice()
      .then((removed) => {
        if (removed) showEditorNotice(migrationText(removed));
      })
      .catch(() => {});
  };
  const unlisten = listen(SKILLS_MIGRATED_EVENT, show);
  show();
  return () => void unlisten.then((fn) => fn());
}
